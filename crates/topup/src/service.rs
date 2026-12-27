//! The running service: start-up, its tasks, and their shutdown.
use std::collections::HashMap;
use std::future::{Future, IntoFuture as _};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use sqlx::PgPool;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use topup::pump::{AgeAlertConfig, AgeAlerter, Pump, PumpConfig, StepSet};
use topup::steps::confirm::ConfirmStep;
use topup::steps::screen::ScreenStep;
use topup_adapters::attestation::DstackAttestor;
use topup_adapters::signer::dstack::DstackSigner;
use topup_core::CLIENT_SECRET_KEY_DOMAIN;

use super::{
    RunArgs, check_payment_settings_cutover, connect, database_url, load_config, spawn_signer,
    wait_for_shutdown_signal,
};

/// Concurrent deposit pumps in one service process.
const PUMPS: usize = 1;

/// Interval between deposit state-age scans.
const AGE_ALERT_INTERVAL: Duration = Duration::from_secs(60);

/// Interval between prunings of the idempotency keys older than 24 hours.
const IDEMPOTENCY_PRUNE_INTERVAL: Duration = Duration::from_secs(600);

pub(super) async fn run(args: &RunArgs) -> anyhow::Result<ExitCode> {
    let config = load_config(&args.config)?;
    let routes = config
        .route_set()
        .map_err(anyhow::Error::msg)
        .context("failed to load the route configuration")?;
    let age_config =
        AgeAlertConfig::from_routes(routes.routes()).context("invalid age alert configuration")?;
    let pump_config = PumpConfig {
        step_timeout: topup::pump::STEP_TIMEOUT,
        wait_interval: Duration::from_secs(args.wait_interval_s),
        ..PumpConfig::default()
    };
    // Checked before the on-chain contract check; `connect` reads it again below.
    database_url("run").context("missing runtime configuration")?;
    let environment = |name: &str| std::env::var(name).ok();
    let admin_key = config
        .runtime_admin_key(args.admin_public_key_env.as_deref(), environment)
        .map_err(anyhow::Error::msg)
        .context("invalid admin key")?;
    let public_origin = match &args.public_origin {
        Some(origin) => {
            topup::api::PublicOrigin::parse(origin).context("invalid --public-origin")?
        }
        None => config
            .runtime_public_origin(args.public_origin_host_env.as_deref(), environment)
            .map_err(anyhow::Error::msg)
            .context("invalid public origin")?,
    };
    if args.read_only {
        return serve_read_only(args, &config, routes, admin_key, public_origin).await;
    }
    let routes = Arc::new(routes);
    let scanner_count = routes.chain_ids().count();
    let connection_count = u32::try_from(PUMPS)
        .ok()
        .zip(u32::try_from(scanner_count).ok())
        .and_then(|(pumps, scanners)| pumps.checked_add(scanners))
        // The API, and each mode's outbox worker, whose concurrent deliveries each hold a
        // connection only for a statement at a time, never during a request.
        .and_then(|count| count.checked_add(10))
        .context("route count is too large")?;
    let pool = connect("run", connection_count)
        .await
        .context("failed to connect to database")?;
    check_payment_settings_cutover(&pool).await?;
    // Flushes use a separate bounded pool so monitoring cannot exhaust worker DB slots.
    // Lazy connection and server-side deadlines also keep accounting outages off startup.
    let accounting_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(1))
        .connect_lazy_with(
            pool.connect_options()
                .as_ref()
                .clone()
                .options([("statement_timeout", "1s"), ("lock_timeout", "1s")]),
        );
    let recorder = Arc::new(topup::db::rpc_usage::Recorder::default());
    for pair in routes.rpc().values() {
        for client in [&pair.read, &pair.verify] {
            client.record_calls_with(recorder.clone())?;
        }
    }
    let pricing_runtimes = topup::locks::pricing::PricingRuntime::build_all(&routes, pool.clone())
        .map_err(anyhow::Error::msg)
        .context("invalid rate-lock pricing configuration")?;
    let price_provider = Arc::new(topup::locks::ConfiguredQuoteProvider::from_runtimes(
        Arc::clone(&pricing_runtimes),
    ));
    let rate_lock_quotes: Arc<dyn topup::locks::QuoteProvider> = price_provider.clone();
    // A restore from backup freezes the service until the operator reconciles it; one that booted
    // straight into this compose is found by its new PostgreSQL timeline.
    let restore = topup::restore_mode::detect(&pool)
        .await
        .context("failed to check for a restore from backup")?;
    if let Some(restore) = &restore {
        tracing::error!(
            restore_id = %restore.id,
            "frozen after a restore from backup: merchant requests with an API key answer 503 \
             service_restoring, and crediting, settlement, quote expiry, treasury changes, refund \
             verification, and event delivery wait for POST /v1/admin/restore/unfreeze \
             (deploy/RESTORE.md)"
        );
    }
    let Some(lease_owner) = wait_for_lease_owner_lock(&pool).await? else {
        return Ok(ExitCode::SUCCESS);
    };
    let alert_recorder = topup::alerts::AlertRecorder::initialize(pool.clone())
        .await
        .context("failed to load durable alert silences")?;
    topup::payment_config::report_invalid(&pool, &routes)
        .await
        .context("failed to check the accounts' payment settings")?;
    topup::db::rpc::check_start(&pool, &routes.chain_ids().collect::<Vec<_>>()).await?;
    if let Err(error) = topup::rpc_runtime::preflight(&routes).await {
        tracing::warn!(%error,"RPC self-test failed; affected endpoints remain not-ready while the API starts");
    }
    topup::scanner::initialize_cursors(&pool, &routes)
        .await
        .context("failed to initialize chain coverage")?;
    let signer = Arc::new(spawn_signer().context("failed to start signer actor")?);
    let delivery_config = topup::outbox::DeliveryConfig {
        proxy: webhook_proxy(args.webhook_proxy.as_ref(), &public_origin)?,
        ..topup::outbox::DeliveryConfig::default()
    };
    // Test and live events have separate workers, so test traffic cannot delay live deliveries.
    let delivery_workers = [false, true].map(|livemode| {
        topup::outbox::DeliveryWorker::new(
            pool.clone(),
            Arc::clone(&signer),
            livemode,
            delivery_config.clone(),
        )
    });
    let [test_delivery, live_delivery] = delivery_workers;
    let test_delivery = test_delivery.context("failed to configure webhook delivery")?;
    let live_delivery = live_delivery.context("failed to configure webhook delivery")?;
    let frozen = topup::reconciler::frozen_chains(&pool, &routes)
        .await
        .context("failed to load reconciliation blocks")?;
    for chain_id in frozen {
        tracing::error!(
            chain_id,
            "reconciliation froze configured chain; its scanner, pumps, finality watch, and \
             quote creation stay paused until the block is lifted"
        );
    }
    let reconciler = Arc::new(
        topup::reconciler::Reconciler::from_routes(pool.clone(), Arc::clone(&routes))
            .context("failed to configure reconciler")?
            .with_custody_interval(Duration::from_secs(args.custody_interval_s))
            .context("invalid custody interval")?
            .with_custody_unsettled_alert_after(Duration::from_secs(u64::from(
                args.custody_unsettled_alert_after_s,
            )))
            .context("invalid custody unsettled alert age")?,
    );
    let listener = tokio::net::TcpListener::bind(args.bind)
        .await
        .with_context(|| format!("failed to bind API listener on {}", args.bind))?;
    let proxy_listener = bind_proxy_listener(args.proxy_protocol_bind).await?;
    let confirm_step =
        ConfirmStep::from_routes(pool.clone(), &routes, Arc::clone(&pricing_runtimes))
            .context("invalid confirm-step configuration")?;
    let screening = Arc::new(topup::sanctions::ListScreener::new(
        pool.clone(),
        config.sanctions.duration().map_err(anyhow::Error::msg)?,
    ));
    let sanctions_rescreen = Arc::new(tokio::sync::Notify::new());
    let sanctions_refresh = topup::sanctions::Refresher::new(pool.clone())?;
    let screen_step = ScreenStep::from_source(
        pool.clone(),
        &routes,
        Arc::clone(&screening) as Arc<dyn topup_adapters::risk::SanctionsSource>,
    )
    .context("failed to configure screening step")?;
    let steps = Arc::new(StepSet::new(Box::new(confirm_step), Box::new(screen_step)));
    let pump = Arc::new(
        Pump::new(
            pool.clone(),
            Arc::clone(&routes),
            Arc::<StepSet>::clone(&steps),
            pump_config,
        )
        .context("invalid pump configuration")?,
    );
    let refund_reader = |index| {
        topup::refunds::EvmRefundChainReader::from_routes(&routes, index)
            .context("failed to configure refund verification chain reader")
    };
    let finalized_heads = topup::scanner::FinalizedHeads::default();
    let refund_worker = topup::refunds::RefundVerificationWorker::new(
        pool.clone(),
        Arc::clone(&routes),
        refund_reader(0)?,
        refund_reader(1)?,
        topup::refunds::RefundVerificationConfig::default(),
        finalized_heads.clone(),
    );
    let finality_watch =
        topup::finality::FinalityWatch::from_routes(pool.clone(), Arc::clone(&routes))
            .map_err(anyhow::Error::msg)
            .context("failed to configure the finality watch")?
            .with_pump(Arc::clone(&pump));
    let mut tasks = ServiceTasks::new();
    tasks.spawn("alert persistence", |cancellation| {
        alert_recorder.run(cancellation)
    });
    let state = topup::api::AppState {
        pool: pool.clone(),
        max_attached_pending_refunds_per_account: config.max_attached_pending_refunds_per_account,
        max_attached_pending_refunds: config.max_attached_pending_refunds,
        max_refund_attachments_per_day: config.max_refund_attachments_per_day,
        routes: Arc::clone(&routes),
        admin_key,
        maintenance_keys: config.maintenance_keys.clone(),
        public_origin,
        attestor: Arc::new(DstackAttestor::new()),
        rate_lock_quotes,
        client_reads: Arc::new(topup::api::ClientReadLimiter::new(
            client_secret_key().await?,
            connection_count,
        )),
        rate_limits: Arc::default(),
        hint_limits: Arc::default(),
        transaction_hints: Arc::default(),
        screening: Arc::clone(&screening) as Arc<dyn topup::refunds::DestinationScreener>,
        sanctions_rescreen: sanctions_rescreen.clone(),
        contract_signatures: Arc::new(
            topup::treasuries::EvmContractSignatures::from_routes(pool.clone(), &routes)
                .map_err(anyhow::Error::msg)
                .context("failed to configure treasury proof checks")?,
        ),
    };
    let checks = state.transaction_hints.checks.clone();
    let check_pool = pool.clone();
    let check_routes = routes.clone();
    tasks.spawn("quote checks", |cancellation| {
        checks.run(check_pool, check_routes, cancellation)
    });
    let hint_queue = state.transaction_hints.clone();
    let hint_pool = pool.clone();
    let hint_routes = routes.clone();
    tasks.spawn("transaction hints", |cancellation| {
        hint_queue.run(hint_pool, hint_routes, cancellation)
    });
    let monitored_origin = state.public_origin.to_string();
    let (application, _) = topup::api::booting_router(state);
    tasks.spawn("API server", |cancellation| {
        serve_api(listener, proxy_listener, application, cancellation)
    });
    tracing::info!(bind = %args.bind, "API listening");

    let price_routes = Arc::clone(&routes);
    let sanctions_routes = Arc::clone(&routes);
    let sanctions_screening = Arc::clone(&screening);
    tasks.spawn("sanctions list refresh", |cancellation| async move {
        sanctions_refresh
            .run(
                sanctions_routes,
                sanctions_screening,
                sanctions_rescreen,
                cancellation,
            )
            .await;
    });
    tasks.spawn("TWAP price sampler", |cancellation| async move {
        price_provider
            .sample_twaps(&price_routes, cancellation)
            .await;
    });
    let scanner_pool = pool.clone();
    let scanner_routes = Arc::clone(&routes);
    let scan_config = config.discovery;
    let scanner_heads = finalized_heads.clone();
    tasks.spawn("scanner", |cancellation| async move {
        topup::scanner::run(
            scanner_pool,
            &scanner_routes,
            scan_config,
            scanner_heads,
            cancellation,
        )
        .await
    });
    let watch_heads = finalized_heads.clone();
    // The scanner and the reconciler run while frozen after a restore: they rescan the chain from
    // the restored cursor. Every task that credits, settles, or announces waits for the unfreeze.
    tasks.spawn_after_unfreeze("finality watch", &pool, |cancellation| async move {
        finality_watch.run(watch_heads, cancellation).await;
    });
    tasks.spawn_after_unfreeze(
        "refund verification worker",
        &pool,
        |cancellation| async move {
            refund_worker.run(cancellation).await;
        },
    );
    for worker in 0..PUMPS {
        let worker_pump = pump.clone();
        tasks.spawn_after_unfreeze(
            format!("deposit pump {worker}"),
            &pool,
            move |cancellation| async move {
                tracing::info!(worker, "deposit pump started");
                worker_pump
                    .run_with_instance(worker.to_string(), cancellation)
                    .await;
            },
        );
    }
    let age_alerter = AgeAlerter::new(pool.clone(), age_config, AGE_ALERT_INTERVAL);
    tasks.spawn_after_unfreeze("age alerter", &pool, |cancellation| async move {
        age_alerter.run(cancellation).await;
    });
    tasks.spawn("backup monitor", topup::observability::monitor_backup);
    let business_pool = pool.clone();
    let business_routes = routes.clone();
    tasks.spawn_after_unfreeze("RPC usage recorder", &pool, |cancellation| async move {
        recorder.run(accounting_pool, cancellation).await;
    });
    tasks.spawn_after_unfreeze(
        "business health monitor",
        &pool,
        |cancellation| async move {
            topup::observability::monitor_business(
                business_pool,
                business_routes,
                monitored_origin,
                cancellation,
            )
            .await;
        },
    );
    // The freeze keeps the restored state as it is; pruning waits, and a claim replaces an
    // expired key itself meanwhile.
    let idempotency_pruner =
        topup::api::IdempotencyKeyPruner::new(pool.clone(), IDEMPOTENCY_PRUNE_INTERVAL);
    tasks.spawn_after_unfreeze("idempotency key pruner", &pool, |cancellation| async move {
        idempotency_pruner.run(cancellation).await;
    });
    let expiry_worker =
        topup::locks::ExpiryWorker::new(pool.clone(), Arc::clone(&routes), Duration::from_secs(5));
    tasks.spawn_after_unfreeze(
        "rate-lock expiry worker",
        &pool,
        |cancellation| async move {
            expiry_worker.run(cancellation).await;
        },
    );
    let treasury_worker = topup::treasuries::TreasuryWorker::new(
        pool.clone(),
        Arc::clone(&routes),
        Arc::clone(&screening) as Arc<dyn topup::refunds::DestinationScreener>,
        Duration::from_secs(30),
    );
    tasks.spawn_after_unfreeze(
        "treasury time-lock worker",
        &pool,
        |cancellation| async move {
            treasury_worker.run(cancellation).await;
        },
    );
    tasks.spawn_after_unfreeze(
        "test webhook delivery worker",
        &pool,
        |cancellation| async move {
            test_delivery.run(cancellation).await;
        },
    );
    tasks.spawn_after_unfreeze(
        "live webhook delivery worker",
        &pool,
        |cancellation| async move {
            live_delivery.run(cancellation).await;
        },
    );
    let opening_reconciler = Arc::clone(&reconciler);
    tasks.spawn("custody opening capture", |cancellation| async move {
        opening_reconciler.run_opening_loop(cancellation).await;
    });
    let reconcile_interval = Duration::from_secs(args.reconcile_interval_s);
    tasks.spawn("reconciler", |cancellation| async move {
        reconciler
            .run_loop(reconcile_interval, finalized_heads, cancellation)
            .await;
    });

    tracing::info!(
        pumps = PUMPS,
        scanners = scanner_count,
        "topup service started"
    );
    run_until_shutdown(tasks, lease_owner, &pool).await
}

/// Serves only the read API of a database restored from backup (`deploy/RESTORE.md`), so the
/// operator can verify it through the product-signed lookups: no lease-owner lock, scanner, pump,
/// webhook delivery, reconciler, or signer runs. `read_only_router` refuses every write except the
/// operator's restore requests (`/v1/admin/restore/…`), and answers payment hints without acting on
/// them.
async fn serve_read_only(
    args: &RunArgs,
    config: &topup::config::Config,
    routes: topup::routes::RouteSet,
    admin_key: topup::api::VerificationKey,
    public_origin: topup::api::PublicOrigin,
) -> anyhow::Result<ExitCode> {
    const READ_ONLY_CONNECTIONS: u32 = 4;
    let pool = connect("run", READ_ONLY_CONNECTIONS)
        .await
        .context("failed to connect to database")?;
    check_payment_settings_cutover(&pool).await?;
    // Admin restore reissues require healthy chain evidence in this serving process too.
    if let Err(error) = topup::rpc_runtime::preflight(&routes).await {
        tracing::warn!(%error, "read-only RPC self-test failed; affected chains remain unavailable for restore operations");
    }
    let state = topup::api::AppState {
        pool: pool.clone(),
        max_attached_pending_refunds_per_account: config.max_attached_pending_refunds_per_account,
        max_attached_pending_refunds: config.max_attached_pending_refunds,
        max_refund_attachments_per_day: config.max_refund_attachments_per_day,
        routes: Arc::new(routes),
        admin_key,
        maintenance_keys: config.maintenance_keys.clone(),
        public_origin,
        attestor: Arc::new(DstackAttestor::new()),
        rate_lock_quotes: Arc::new(topup::locks::UnavailableQuoteProvider),
        client_reads: Arc::new(topup::api::ClientReadLimiter::new(
            client_secret_key().await?,
            READ_ONLY_CONNECTIONS,
        )),
        rate_limits: Arc::default(),
        hint_limits: Arc::default(),
        transaction_hints: Arc::default(),
        screening: Arc::new(topup::refunds::UnavailableDestinationScreener),
        sanctions_rescreen: Arc::default(),
        contract_signatures: Arc::new(topup::treasuries::UnavailableContractSignatures),
    };
    let bind = args.bind;
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("failed to bind API listener on {bind}"))?;
    let proxy_listener = bind_proxy_listener(args.proxy_protocol_bind).await?;
    let application = topup::api::read_only_router(state, args.restore_report.clone());
    tracing::warn!(%bind, "API listening read-only (--read-only)");
    serve_read_only_until(
        listener,
        proxy_listener,
        application,
        pool,
        wait_for_shutdown_signal(),
        Duration::from_secs(300),
        Duration::from_secs(15),
    )
    .await
}

/// Runs `tasks` until a shutdown signal, the first task to exit, or the loss of the lease-owner
/// lock, then stops them and releases the lock.
async fn run_until_shutdown(
    mut tasks: ServiceTasks,
    lease_owner: topup::reconciler::LeaseOwnerLock,
    pool: &PgPool,
) -> anyhow::Result<ExitCode> {
    // The watch cancels every task when the lock connection fails; it is reported below.
    let mut lease_owner_task = tokio::spawn(lease_owner.watch(LEASE_OWNER_PING, tasks.token()));
    let mut clean_shutdown = true;
    let mut lease_owner_finished = None;
    tokio::select! {
        signal = wait_for_shutdown_signal() => {
            if let Err(error) = signal {
                tracing::error!(%error, "failed to listen for shutdown signal");
                clean_shutdown = false;
            }
        }
        () = tasks.first_exit() => clean_shutdown = false,
        result = &mut lease_owner_task => {
            lease_owner_finished = Some(result);
        }
    }
    tracing::info!("shutdown requested; finishing in-flight service work");
    match tasks.shutdown().await {
        Ok(true) => {}
        Ok(false) => clean_shutdown = false,
        Err(_tasks) => {
            // Keep the lease-owner lock alive: returning would drop it while task futures may
            // still hold money-path resources. Process termination stops all threads first.
            tracing::error!(
                "service tasks did not stop after abort; terminating without unlocking"
            );
            std::process::exit(1);
        }
    }
    if !cleanup_service(
        lease_owner_task,
        lease_owner_finished,
        pool,
        Duration::from_secs(15),
    )
    .await
    {
        clean_shutdown = false;
    }
    tracing::info!("topup service stopped");

    Ok(if clean_shutdown {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Bounded cleanup after all lease-holding tasks have stopped.
async fn cleanup_service(
    mut lease_owner_task: tokio::task::JoinHandle<
        Result<topup::reconciler::LeaseOwnerLock, topup::reconciler::ReconciliationError>,
    >,
    lease_owner_finished: Option<
        Result<
            Result<topup::reconciler::LeaseOwnerLock, topup::reconciler::ReconciliationError>,
            tokio::task::JoinError,
        >,
    >,
    pool: &PgPool,
    timeout: Duration,
) -> bool {
    let mut clean_shutdown = true;
    // Release the lease-owner lock only after every lease-holding task has stopped.
    let lease_owner = match tokio::time::timeout(timeout, async {
        match lease_owner_finished {
            Some(result) => result,
            None => (&mut lease_owner_task).await,
        }
    })
    .await
    {
        Ok(result) => Some(result),
        Err(_) => {
            tracing::error!("lease-owner task drain deadline exceeded");
            lease_owner_task.abort();
            clean_shutdown = false;
            None
        }
    };
    match lease_owner {
        Some(Ok(Ok(lock))) => {
            if let Err(error) = tokio::time::timeout(timeout, lock.release())
                .await
                .unwrap_or_else(|_| {
                    Err(topup::reconciler::ReconciliationError::LeaseOwnerLock(
                        "lease unlock deadline exceeded",
                    ))
                })
            {
                tracing::error!(%error, "failed to release the lease-owner lock");
                clean_shutdown = false;
            }
        }
        Some(Ok(Err(error))) => {
            tracing::error!(
                %error,
                "lease-owner lock connection failed; deposit processing was stopped"
            );
            clean_shutdown = false;
        }
        Some(Err(error)) => {
            tracing::error!(%error, "lease-owner lock task failed");
            clean_shutdown = false;
        }
        None => {}
    }
    if tokio::time::timeout(timeout, pool.close()).await.is_err() {
        tracing::error!("database pool close deadline exceeded");
        clean_shutdown = false;
    }
    clean_shutdown
}

async fn bind_proxy_listener(
    bind: Option<std::net::SocketAddr>,
) -> anyhow::Result<Option<tokio::net::TcpListener>> {
    match bind {
        Some(bind) => Ok(Some(
            tokio::net::TcpListener::bind(bind)
                .await
                .context("failed to bind PROXY protocol listener")?,
        )),
        None => Ok(None),
    }
}

async fn serve_api(
    listener: tokio::net::TcpListener,
    proxy_listener: Option<tokio::net::TcpListener>,
    application: axum::Router,
    cancellation: CancellationToken,
) -> std::io::Result<()> {
    let plain = axum::serve(
        topup::api::DeadlineListener::new(listener).with_connect_info(),
        application
            .clone()
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(cancellation.clone().cancelled_owned())
    .into_future();
    if let Some(listener) = proxy_listener {
        let proxy = axum::serve(
            topup::api::ProxyProtocolListener::new(listener).with_connect_info(),
            application.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(cancellation.cancelled_owned())
        .into_future();
        tokio::try_join!(plain, proxy)?;
        Ok(())
    } else {
        plain.await
    }
}

async fn serve_read_only_until(
    listener: tokio::net::TcpListener,
    proxy_listener: Option<tokio::net::TcpListener>,
    application: axum::Router,
    pool: PgPool,
    shutdown: impl Future<Output = std::io::Result<()>>,
    drain_timeout: Duration,
    close_timeout: Duration,
) -> anyhow::Result<ExitCode> {
    let cancellation = CancellationToken::new();
    let served = serve_api(listener, proxy_listener, application, cancellation.clone());
    tokio::pin!(served);
    let mut signal_failed = false;
    let result = tokio::select! {
        result = &mut served => Some(result),
        signal = shutdown => {
            if let Err(error) = signal {
                signal_failed = true;
                tracing::error!(%error, "failed to listen for shutdown signal");
            }
            cancellation.cancel();
            match tokio::time::timeout(drain_timeout, &mut served).await {
                Ok(result) => Some(result),
                Err(_) => {
                    tracing::error!("read-only API drain deadline exceeded");
                    None
                }
            }
        }
    };
    let closed = tokio::time::timeout(close_timeout, pool.close()).await;
    if closed.is_err() {
        tracing::error!("read-only database pool close deadline exceeded");
    }
    match result {
        Some(result) => result.context("read-only API failed")?,
        None => return Ok(ExitCode::FAILURE),
    }
    if closed.is_err() || signal_failed {
        return Ok(ExitCode::FAILURE);
    }
    tracing::info!("read-only API stopped");
    Ok(ExitCode::SUCCESS)
}

/// Long-running service tasks sharing one cancellation token.
///
/// A task that exits before shutdown stops the service: `run` then cancels the rest.
struct ServiceTasks {
    set: JoinSet<Result<(), String>>,
    names: HashMap<tokio::task::Id, String>,
    cancellation: CancellationToken,
}

/// Result of a service task, normalized for reporting.
trait TaskOutcome {
    fn into_outcome(self) -> Result<(), String>;
}

impl TaskOutcome for () {
    fn into_outcome(self) -> Result<(), String> {
        Ok(())
    }
}

impl<E: std::fmt::Display> TaskOutcome for Result<(), E> {
    fn into_outcome(self) -> Result<(), String> {
        self.map_err(|error| error.to_string())
    }
}

impl ServiceTasks {
    fn new() -> Self {
        Self {
            set: JoinSet::new(),
            names: HashMap::new(),
            cancellation: CancellationToken::new(),
        }
    }

    fn token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    fn spawn<F>(&mut self, name: impl Into<String>, task: impl FnOnce(CancellationToken) -> F)
    where
        F: Future + Send + 'static,
        F::Output: TaskOutcome,
    {
        let task = task(self.cancellation.clone());
        let handle = self.set.spawn(async move { task.await.into_outcome() });
        self.names.insert(handle.id(), name.into());
    }

    /// Spawns `task` to run once the service is not frozen after a restore (`topup::restore_mode`);
    /// it does nothing when shutdown comes first.
    fn spawn_after_unfreeze<F>(
        &mut self,
        name: impl Into<String>,
        pool: &PgPool,
        task: impl FnOnce(CancellationToken) -> F + Send + 'static,
    ) where
        F: Future<Output = ()> + Send + 'static,
    {
        let pool = pool.clone();
        self.spawn(name, |cancellation| async move {
            if topup::restore_mode::wait_until_unfrozen(
                &pool,
                topup::restore_mode::UNFREEZE_POLL_INTERVAL,
                &cancellation,
            )
            .await
            {
                task(cancellation).await;
            }
        });
    }

    fn name(&self, id: tokio::task::Id) -> &str {
        self.names.get(&id).map_or("unknown", String::as_str)
    }

    /// Waits for the first task to exit and reports it.
    async fn first_exit(&mut self) {
        let Some(result) = self.set.join_next_with_id().await else {
            return std::future::pending().await;
        };
        match result {
            // After a cancellation (a failed lease-owner lock) exits are expected; the cause is
            // reported separately.
            Ok((_, Ok(()))) if self.cancellation.is_cancelled() => {}
            Ok((id, Ok(()))) => {
                tracing::error!(task = self.name(id), "service task stopped before shutdown");
            }
            Ok((id, Err(error))) => {
                tracing::error!(task = self.name(id), %error, "service task failed");
            }
            Err(error) => {
                tracing::error!(task = self.name(error.id()), %error, "service task failed to join");
            }
        }
    }

    /// Returns cleanliness only after every task future has dropped. On failure to join, the
    /// caller must terminate without releasing the lease-owner lock.
    async fn shutdown(self) -> Result<bool, Self> {
        // 285s graceful + 15s abort/join + 45s lock/pool cleanup fits the 360s Compose grace.
        self.shutdown_with_deadlines(Duration::from_secs(285), Duration::from_secs(15))
            .await
    }

    async fn shutdown_with_deadlines(
        mut self,
        drain_timeout: Duration,
        abort_timeout: Duration,
    ) -> Result<bool, Self> {
        self.cancellation.cancel();
        let mut clean = true;
        let drain = async {
            while let Some(result) = self.set.join_next_with_id().await {
                match result {
                    Ok((_, Ok(()))) => {}
                    Ok((id, Err(error))) => {
                        tracing::error!(
                            task = self.name(id),
                            %error,
                            "service task failed during shutdown"
                        );
                        clean = false;
                    }
                    Err(error) => {
                        tracing::error!(
                            task = self.name(error.id()),
                            %error,
                            "service task failed to join during shutdown"
                        );
                        clean = false;
                    }
                }
            }
        };
        if tokio::time::timeout(drain_timeout, drain).await.is_err() {
            tracing::error!("shutdown drain deadline exceeded; aborting service tasks");
            self.set.abort_all();
            // Abort is a request, not proof of completion. Joining proves that task futures and
            // their held resources have dropped before the advisory lock can be released.
            let join = async { while self.set.join_next().await.is_some() {} };
            if tokio::time::timeout(abort_timeout, join).await.is_err() {
                tracing::error!("service task abort/join deadline exceeded");
                return Err(self);
            }
            clean = false;
        }
        Ok(clean)
    }
}

/// Interval between liveness pings on the lease-owner lock connection.
const LEASE_OWNER_PING: Duration = Duration::from_secs(5);

/// Takes the lease-owner lock, retrying with backoff while the post-restore gate holds it;
/// `None` means shutdown was requested first.
///
/// Waiting instead of exiting keeps a restart policy from crash-looping during a restore.
async fn wait_for_lease_owner_lock(
    pool: &sqlx::PgPool,
) -> anyhow::Result<Option<topup::reconciler::LeaseOwnerLock>> {
    let mut delay = Duration::from_secs(1);
    let shutdown = wait_for_shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        match topup::reconciler::hold_lease_owner_lock(pool).await {
            Ok(lock) => return Ok(Some(lock)),
            Err(topup::reconciler::ReconciliationError::LeaseOwnerLock(reason)) => {
                tracing::warn!(
                    reason,
                    retry_in_s = delay.as_secs(),
                    "waiting for the lease-owner lock before processing deposits"
                );
            }
            Err(error) => return Err(error).context("failed to take the lease-owner lock"),
        }
        tokio::select! {
            signal = &mut shutdown => {
                signal.context("failed to listen for shutdown signal")?;
                return Ok(None);
            }
            () = tokio::time::sleep(delay) => {}
        }
        delay = delay.saturating_mul(2).min(Duration::from_secs(60));
    }
}

/// The egress proxy of webhook deliveries, `--webhook-proxy`: the smokescreen sidecar, the only
/// filter of the addresses a merchant's URL may reach (design §8). It is required unless the
/// service's own origin is `http`, which only local stacks use.
fn webhook_proxy(
    proxy: Option<&reqwest::Url>,
    public_origin: &topup::api::PublicOrigin,
) -> anyhow::Result<Option<reqwest::Url>> {
    match proxy {
        Some(proxy) => Ok(Some(proxy.clone())),
        None if public_origin.to_string().starts_with("http://") => Ok(None),
        None => bail!(
            "--webhook-proxy is required for run: webhooks reach merchants only through the \
             egress proxy"
        ),
    }
}

/// The key of quotes' and deposit addresses' client secrets, derived from dstack like the
/// service's other keys, so every release and CVM of the application checks the same secrets.
async fn client_secret_key() -> anyhow::Result<topup::client_secret::ClientSecretKey> {
    DstackSigner::new()
        .derive_secret(CLIENT_SECRET_KEY_DOMAIN)
        .await
        .map(topup::client_secret::ClientSecretKey::new)
        .map_err(|_| anyhow::anyhow!("failed to derive the client-secret key"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::ServiceTasks;

    #[tokio::test]
    async fn both_api_listeners_serve_the_same_router_and_stop_together() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let plain = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plain_address = plain.local_addr().unwrap();
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy.local_addr().unwrap();
        let app = axum::Router::new().route("/healthz", axum::routing::get(|| async { "healthy" }));
        let stop = tokio_util::sync::CancellationToken::new();
        let server = tokio::spawn(super::serve_api(plain, Some(proxy), app, stop.clone()));
        assert_eq!(
            reqwest::get(format!("http://{plain_address}/healthz"))
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "healthy"
        );
        let mut stream = tokio::net::TcpStream::connect(proxy_address).await.unwrap();
        stream.write_all(b"\r\n\r\n\0\r\nQUIT\n\x20\0\0\0GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        assert!(response.ends_with("healthy"));
        stop.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(tokio::net::TcpStream::connect(plain_address).await.is_err());
        assert!(tokio::net::TcpStream::connect(proxy_address).await.is_err());
    }

    #[tokio::test]
    async fn read_only_shutdown_bounds_a_stalled_request_and_closes_the_pool() {
        use std::time::Duration;
        use tokio_util::sync::CancellationToken;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let entered = CancellationToken::new();
        let handler_entered = entered.clone();
        let app = axum::Router::new().route(
            "/",
            axum::routing::get(move || {
                let entered = handler_entered.clone();
                async move {
                    entered.cancel();
                    std::future::pending::<&'static str>().await
                }
            }),
        );
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1/unused")
            .unwrap();
        let observed_pool = pool.clone();
        let server = tokio::spawn(super::serve_read_only_until(
            listener,
            None,
            app,
            pool,
            async move {
                entered.cancelled().await;
                Ok(())
            },
            Duration::from_millis(20),
            Duration::from_millis(20),
        ));
        let request = tokio::spawn(async move { reqwest::get(format!("http://{address}/")).await });
        let result = tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result, std::process::ExitCode::FAILURE);
        assert!(observed_pool.is_closed());
        request.abort();
    }

    #[tokio::test]
    async fn lease_owner_drain_timeout_still_closes_the_pool() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1/unused")
            .unwrap();
        let task = tokio::spawn(std::future::pending());
        let aborted = task.abort_handle();
        assert!(
            !super::cleanup_service(task, None, &pool, std::time::Duration::from_millis(20)).await
        );
        assert!(pool.is_closed());
        tokio::task::yield_now().await;
        assert!(aborted.is_finished());
    }

    #[tokio::test]
    async fn read_only_shutdown_bounds_pool_close_with_an_outstanding_connection() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is required in CI"
            );
            return;
        };
        let pool = topup::db::connect(&url, "run", 1).await.unwrap();
        let connection = pool.acquire().await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            super::serve_read_only_until(
                listener,
                None,
                axum::Router::new(),
                pool.clone(),
                async { Ok(()) },
                std::time::Duration::from_millis(20),
                std::time::Duration::from_millis(20),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result, std::process::ExitCode::FAILURE);
        assert!(pool.is_closed());
        drop(connection);
    }

    struct TaskCleanup {
        completed: Arc<AtomicBool>,
        delay: std::time::Duration,
    }

    impl Drop for TaskCleanup {
        fn drop(&mut self) {
            // Model a task whose resource cleanup continues after abort is requested.
            std::thread::sleep(self.delay);
            self.completed.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn timed_out_tasks_finish_cleanup_before_unlock_is_allowed() {
        use std::time::Duration;
        let lease_owner = if let Ok(url) = std::env::var("DATABASE_URL") {
            let pool = topup::db::connect(&url, "run", 2).await.unwrap();
            let lock = topup::reconciler::hold_lease_owner_lock(&pool)
                .await
                .unwrap();
            Some((pool, lock))
        } else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is required in CI"
            );
            None
        };
        let mut tasks = ServiceTasks::new();
        let completed = Arc::new(AtomicBool::new(false));
        let cleanup = TaskCleanup {
            completed: completed.clone(),
            delay: Duration::from_millis(50),
        };
        let entered = tokio_util::sync::CancellationToken::new();
        let started = entered.clone();
        tasks.spawn("ignores cancellation", |_| async move {
            let _cleanup = cleanup;
            started.cancel();
            std::future::pending::<()>().await;
        });
        entered.cancelled().await;
        let result = tasks
            .shutdown_with_deadlines(Duration::from_millis(20), Duration::from_secs(1))
            .await;
        // This is the same gate as run(): only a successful join authorizes lock cleanup.
        match result {
            Ok(clean) => {
                assert!(!clean, "forced abort is an unclean shutdown");
                assert!(
                    completed.load(Ordering::SeqCst),
                    "task resources must finish dropping before unlock"
                );
                if let Some((pool, lock)) = lease_owner {
                    // Exercise the same explicit advisory unlock and pool-close path as run(),
                    // with the lock held throughout the task's delayed resource cleanup.
                    let watch = tokio::spawn(async move { Ok(lock) });
                    assert!(
                        super::cleanup_service(watch, None, &pool, Duration::from_secs(1)).await
                    );
                    assert!(pool.is_closed());
                }
            }
            Err(_) => panic!("the aborted task should have finished cleanup"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unjoined_task_cannot_authorize_lock_cleanup() {
        use std::time::Duration;
        let mut tasks = ServiceTasks::new();
        let completed = Arc::new(AtomicBool::new(false));
        let cleanup = TaskCleanup {
            completed: completed.clone(),
            delay: Duration::from_millis(200),
        };
        let entered = tokio_util::sync::CancellationToken::new();
        let started = entered.clone();
        tasks.spawn("slow cleanup", |_| async move {
            let _cleanup = cleanup;
            started.cancel();
            std::future::pending::<()>().await;
        });
        entered.cancelled().await;
        let mut retained = match tasks
            .shutdown_with_deadlines(Duration::from_millis(20), Duration::from_millis(20))
            .await
        {
            Err(tasks) => tasks,
            Ok(_) => panic!("unjoined resources must not authorize lease unlock"),
        };
        assert!(!completed.load(Ordering::SeqCst));
        // Production terminates without dropping the lock here. The test joins its task to leave
        // no running work in the test runtime.
        tokio::time::timeout(Duration::from_secs(2), retained.set.join_next())
            .await
            .unwrap();
        assert!(completed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn read_only_signal_error_fails_after_bounded_cleanup() {
        use std::time::Duration;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused:unused@127.0.0.1/unused")
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            super::serve_read_only_until(
                listener,
                None,
                axum::Router::new(),
                pool.clone(),
                async { Err(std::io::Error::other("signal setup failed")) },
                Duration::from_millis(20),
                Duration::from_millis(20),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result, std::process::ExitCode::FAILURE);
        assert!(pool.is_closed());
    }

    #[tokio::test]
    async fn an_early_task_exit_is_reported_and_shutdown_stops_every_task() {
        let mut tasks = ServiceTasks::new();
        let stopped = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&stopped);
        tasks.spawn("long-running", |cancellation| async move {
            cancellation.cancelled().await;
            observed.store(true, Ordering::SeqCst);
        });
        tasks.spawn("failing", |_| async { Err::<(), _>("boom") });

        tokio::time::timeout(std::time::Duration::from_secs(5), tasks.first_exit())
            .await
            .expect("the failing task exits first");
        assert!(!stopped.load(Ordering::SeqCst));
        assert!(
            matches!(tasks.shutdown().await, Ok(true)),
            "the remaining task stops cleanly"
        );
        assert!(stopped.load(Ordering::SeqCst));

        let mut tasks = ServiceTasks::new();
        tasks.spawn("failing on shutdown", |cancellation| async move {
            cancellation.cancelled().await;
            Err::<(), _>("shutdown failure")
        });
        assert!(
            matches!(tasks.shutdown().await, Ok(false)),
            "a failure during shutdown is unclean"
        );
    }
}
