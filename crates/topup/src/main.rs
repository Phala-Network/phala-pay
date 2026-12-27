//! Command-line entry point for the Phala Pay service.

mod guest_info;
mod route;
mod service;

use std::num::NonZeroUsize;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, bail};
use chrono::{DateTime, Utc};
use clap::{Args, Parser, Subcommand};
use serde_json::json;
use sqlx::PgPool;
use topup_adapters::attestation::AttestedWebhookKey;
use topup_adapters::attestation::DstackAttestor;
#[cfg(feature = "dev-signer")]
use topup_adapters::attestation::report_data;
#[cfg(feature = "dev-signer")]
use topup_adapters::signer::DevSigner;
use topup_adapters::signer::actor::SignerHandle;
use topup_adapters::signer::dstack::DstackSigner;
#[cfg(feature = "dev-signer")]
use topup_core::SecretKey32;
use topup_core::{DB_APP_KEY_DOMAIN, DB_OWNER_KEY_DOMAIN};
#[cfg(feature = "dev-signer")]
use topup_core::{Signer as _, WebhookKeyId};
use tracing_subscriber::util::SubscriberInitExt as _;

#[derive(Parser)]
#[command(name = "topup", version, about = "Phala Pay service")]
struct Cli {
    #[command(subcommand)]
    command: TopupCommand,
}

#[derive(Subcommand)]
enum TopupCommand {
    /// Send one synthetic business alert to staging Sentry; requires SENTRY_DSN.
    AlertTest {
        #[arg(long, value_enum)]
        alert: SyntheticAlert,
        #[arg(long, default_value = "warning", value_parser = ["warning", "critical"])]
        severity: String,
    },
    Run(Box<RunArgs>),
    /// Apply the database migrations as the database owner.
    Migrate {
        #[command(subcommand)]
        command: Option<MigrationCommand>,
    },
    Route {
        #[command(subcommand)]
        command: RouteCommand,
    },
    /// Typed read/verify endpoint preflight.
    Rpc {
        #[command(subcommand)]
        command: RpcCommand,
    },
    /// Run one reconciliation pass and exit.
    Reconcile(ReconcileArgs),
    /// Print attestation evidence binding a nonce to an account's webhook keys in one mode, as
    /// `GET /v1/attestation` returns it to that account.
    Attest(AttestArgs),
    /// Print public guest Info from the local dstack socket (no database or secrets required).
    GuestInfo {
        #[command(subcommand)]
        command: Option<GuestInfoCommand>,
    },
    /// Derive the backup key and database credentials from dstack into a shared tmpfs.
    Keys(KeysArgs),
    Heartbeat(HeartbeatArgs),
    /// Exit zero only when the local API answers `GET /healthz` with 200, for container health.
    Healthcheck(HealthcheckArgs),
    /// Validate a restored database and run post-restore reconciliation.
    ///
    /// Run only while the service, heartbeat, and backup processes are stopped: the post-restore
    /// round holds the lease-owner lock and may repair the restored ledger; it asks the product
    /// nothing. It writes its report to --report when that is given.
    RestoreCheck(RestoreCheckArgs),
    /// Validate or print a service configuration file.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Subcommand)]
enum GuestInfoCommand {
    /// Serve only GET /Info on a private network; no other guest RPC can be forwarded.
    Serve {
        #[arg(long, default_value = "0.0.0.0:8082")]
        bind: std::net::SocketAddr,
    },
}

#[derive(Subcommand)]
enum MigrationCommand {
    /// Encrypt and upload the fenced source archive from the private CVM tmpfs.
    Export {
        #[command(flatten)]
        args: MigrationArgs,
        /// Hold an exported database snapshot for pg_dump and manifest metadata.
        #[arg(long, conflicts_with = "snapshot_check")]
        snapshot: bool,
        /// Health check for the snapshot holder, without database access.
        #[arg(long)]
        snapshot_check: bool,
    },
    /// Verify and decrypt a migration, or verify the restored database with --verify.
    Import {
        #[command(flatten)]
        args: MigrationArgs,
        #[arg(long)]
        verify: bool,
        /// Maximum time to wait for the source manifest (seconds).
        #[arg(long, default_value_t = 172800, value_parser = clap::value_parser!(u64).range(1..))]
        wait_s: u64,
    },
}

#[derive(Args)]
struct MigrationArgs {
    /// Immutable, attested migration configuration.
    #[arg(long)]
    config: PathBuf,
    /// Private tmpfs shared with the PostgreSQL dump/restore job only.
    #[arg(long, default_value = "/run/migration")]
    directory: PathBuf,
}

#[derive(Subcommand)]
enum RpcCommand {
    /// Probe every endpoint with its sealed credential; print only validated endpoint ids.
    Check {
        #[arg(long)]
        config: PathBuf,
    },
}

#[derive(Clone, clap::ValueEnum)]
#[value(rename_all = "verbatim")]
enum SyntheticAlert {
    #[value(name = "TopupOutboxBacklog")]
    OutboxBacklog,
    #[value(name = "TopupOutboxStalled")]
    OutboxStalled,
    #[value(name = "TopupOutboxInternalFailure")]
    OutboxInternalFailure,
    #[value(name = "TopupHeartbeatStale")]
    HeartbeatStale,
    #[value(name = "TopupTreasuryProgressAge")]
    TreasuryProgressAge,
    #[value(name = "TopupRefundProgressAge")]
    RefundProgressAge,
    #[value(name = "TopupCertificateExpiry")]
    CertificateExpiry,
    #[value(name = "TopupCertificateProbeFailed")]
    CertificateProbeFailed,
    #[value(name = "TopupBusinessProbeFailed")]
    BusinessProbeFailed,
    #[value(name = "TopupAddressCapacity")]
    AddressCapacity,
    #[value(name = "TopupRpcEndpointUnavailable")]
    RpcEndpointUnavailable,
    #[value(name = "TopupRpcAddressBackfillLag")]
    RpcAddressBackfillLag,
    #[value(name = "TopupRpcCoverageLag")]
    RpcCoverageLag,
    #[value(name = "TopupRpcUnresolvedDepositStock")]
    RpcUnresolvedDepositStock,
    #[value(name = "TopupRpcUnresolvedDepositEntries")]
    RpcUnresolvedDepositEntries,
    #[value(name = "TopupRpcConfirmationSlowStock")]
    RpcConfirmationSlowStock,
    #[value(name = "TopupRpcConfirmationSlowEntries")]
    RpcConfirmationSlowEntries,
    #[value(name = "TopupRpcConfirmationProviderLag")]
    RpcConfirmationProviderLag,
    #[value(name = "TopupRpcFreshQuoteBudgetExhausted")]
    RpcFreshQuoteBudgetExhausted,
    #[value(name = "TopupRpcQuoteCheckBudgetExhausted")]
    RpcQuoteCheckBudgetExhausted,
    #[value(name = "TopupRpcHintBudgetExhausted")]
    RpcHintBudgetExhausted,
    #[value(name = "TopupRpcPriceSnapshotBudgetExhausted")]
    RpcPriceSnapshotBudgetExhausted,
    #[value(name = "TopupRpcQuotaPressure")]
    RpcQuotaPressure,
    #[value(name = "TopupRpcAccountingFailed")]
    RpcAccountingFailed,
    #[value(name = "TopupDepositDailyLimit")]
    DepositDailyLimit,
    #[value(name = "TopupBackupUnhealthy")]
    BackupUnhealthy,
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Validate the file without any secret; with --secrets, also check each provider's sealed
    /// key (`TOPUP_RPC_<ID>_KEY`) against its URL. Nothing secret is printed.
    Check {
        #[arg(long)]
        secrets: bool,
        /// Require a present, valid SENTRY_DSN for production preflight.
        #[arg(long)]
        require_sentry: bool,
        file: PathBuf,
    },
    /// Print the resolved configuration as JSON (also a valid configuration file): every route
    /// default written out, and each keyed provider URL with its `{key}`.
    Show { file: PathBuf },
}

#[derive(Args)]
struct RunArgs {
    /// The service configuration file (docs/configuration.md).
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// API socket address; defaults to the deployment port on all interfaces.
    #[arg(long, default_value = "0.0.0.0:8080")]
    bind: std::net::SocketAddr,
    /// Optional private listener requiring PROXY v2; trust only the ingress hop.
    #[arg(long, value_name = "ADDR")]
    proxy_protocol_bind: Option<std::net::SocketAddr>,
    /// The egress proxy every webhook delivery goes through (the smokescreen sidecar); required
    /// unless the public origin is `http` (local stacks).
    #[arg(long, value_name = "URL")]
    webhook_proxy: Option<reqwest::Url>,
    /// Serve only the read API of a database restored from backup (deploy/RESTORE.md): no loop,
    /// no lease-owner lock, and every write refused.
    #[arg(long)]
    read_only: bool,
    /// An origin replacing the configured one: the restore instance's own (deploy/RESTORE.md), or a
    /// local stack's. deploy/compose-policy.jq keeps it out of the service's attested compose.
    #[arg(long, value_name = "URL", conflicts_with = "public_origin_host_env")]
    public_origin: Option<String>,
    /// The environment variable that holds the public origin's host, served as `https://HOST`,
    /// when the configuration leaves `public_origin` out: the Phala Cloud template's
    /// `DSTACK_APP_DOMAIN` (deploy/compose.template.yaml). The host must be a lowercase DNS name.
    #[arg(long, value_name = "NAME")]
    public_origin_host_env: Option<String>,
    /// The environment variable that holds the admin public key (standard base64 ed25519) when the
    /// configuration leaves `admin_key.public_key` out: the Phala Cloud template's
    /// `TOPUP_ADMIN_PUBLIC_KEY`.
    #[arg(long, value_name = "NAME")]
    admin_public_key_env: Option<String>,
    /// The restore-check report served on /healthz.
    #[arg(long, value_name = "FILE", requires = "read_only")]
    restore_report: Option<PathBuf>,
    /// Delay before retrying an expected wait outcome.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    wait_interval_s: u64,
    /// Least delay between reconciliation rounds; a round runs only after `finalized` advanced.
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    reconcile_interval_s: u64,
    /// Delay between full dual custody sweeps, even when the checkpoint has not advanced.
    #[arg(long, default_value_t = 21_600, value_parser = clap::value_parser!(u64).range(1..))]
    custody_interval_s: u64,
    /// Alert when an unsettled deposit older than this excludes a caught-up forwarder from custody.
    #[arg(long, default_value_t = 86_400, value_parser = clap::value_parser!(u32).range(1..))]
    custody_unsettled_alert_after_s: u32,
}

#[derive(Args)]
struct ReconcileArgs {
    /// The service configuration file.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
}

#[derive(Args)]
struct AttestArgs {
    #[arg(long, value_name = "HEX")]
    nonce: String,
    /// The account, `acct_…`.
    #[arg(long, value_name = "ACCOUNT")]
    account: String,
    /// Attest the live-mode keys instead of the test-mode keys.
    #[arg(long)]
    live: bool,
    /// Key versions to attest, current first; repeat during a rotation.
    #[arg(long = "version", value_name = "N", default_value = "1")]
    versions: Vec<u32>,
    #[cfg(feature = "dev-signer")]
    #[arg(long, help = "Use development keys without a hardware quote")]
    dev: bool,
}

#[derive(Args)]
struct KeysArgs {
    /// Directory (tmpfs) for backup.key, which WAL-G reads.
    #[arg(long, value_name = "DIR")]
    backup_dir: PathBuf,
    /// Directory (tmpfs) for the owner login's postgres.password and postgres.pgpass.
    #[arg(long, value_name = "DIR")]
    owner_dir: PathBuf,
    /// Directory (tmpfs) for the application login's topup_service.pgpass.
    #[arg(long, value_name = "DIR")]
    app_dir: PathBuf,
    /// Keep the process alive so the shared tmpfs remains mounted.
    #[arg(long, conflicts_with = "check")]
    hold: bool,
    /// Check only that the files were atomically published with safe metadata.
    #[arg(long, conflicts_with = "hold")]
    check: bool,
}

#[derive(Args)]
struct RestoreCheckArgs {
    /// Externally recorded failure instant used to measure RPO. Omitted at boot after a
    /// restore from backup: the report is then `unanchored` and the operator compares its
    /// `restored_heartbeat_at` with their own external anchor.
    #[arg(long, value_name = "RFC3339")]
    failure_at: Option<DateTime<Utc>>,
    /// Source WAL location from the same heartbeat log line. Omit only as a declared incident
    /// exception; RPO is then proven by the heartbeat timestamp alone and flagged in the report.
    #[arg(long, value_name = "PG_LSN", requires = "failure_at")]
    expected_lsn: Option<String>,
    /// The service configuration file.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// Where to publish the report, for the read-only service's /healthz.
    #[arg(long, value_name = "FILE")]
    report: Option<PathBuf>,
}

#[derive(Args)]
struct HeartbeatArgs {
    /// Seconds between persisted RPO heartbeats.
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
    interval_s: u64,
}

#[derive(Args)]
struct HealthcheckArgs {
    /// Health endpoint of the API listener in this container.
    #[arg(long, default_value = "http://127.0.0.1:8080/healthz")]
    url: reqwest::Url,
}

#[derive(Subcommand)]
enum RouteCommand {
    Validate {
        /// Permit zero factory and implementation placeholders in deployment templates.
        #[arg(long)]
        template: bool,
        file: PathBuf,
    },
    /// Print the resolved route as JSON (also a valid route file): every code default written out.
    Show {
        /// Permit zero factory and implementation placeholders in deployment templates.
        #[arg(long)]
        template: bool,
        file: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    // `run` reports under its configuration's environment; the file is read again below, where a
    // failure is logged.
    let environment = match &cli.command {
        TopupCommand::Run(args) => topup::config::Config::load(&args.config)
            .ok()
            .map(|config| (config.environment, args.read_only)),
        TopupCommand::AlertTest { .. } => Some(("staging".to_owned(), false)),
        _ => None,
    };
    // Before the subscriber, which adds the Sentry layer only when reporting is enabled. The
    // guard flushes queued events when `main` returns.
    let reporting = match topup::observability::init_reporting(
        environment
            .as_ref()
            .map(|(environment, read_only)| (environment.as_str(), *read_only)),
    ) {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let logging = if matches!(
        &cli.command,
        TopupCommand::Rpc {
            command: RpcCommand::Check { .. }
        }
    ) {
        // Machine-readable RPC results and diagnostics must use separate streams.
        topup::observability::log_subscriber(std::io::stderr).try_init()
    } else {
        topup::observability::log_subscriber(std::io::stdout).try_init()
    };
    if let Err(error) = logging {
        eprintln!("failed to initialize tracing: {error}");
        return ExitCode::FAILURE;
    }

    let result = match cli.command {
        TopupCommand::AlertTest { alert, severity } => {
            if reporting.is_none() {
                eprintln!("alert-test requires the staging SENTRY_DSN");
                return ExitCode::FAILURE;
            }
            let name = clap::ValueEnum::to_possible_value(&alert).expect("alert has a CLI value");
            topup::observability::emit_alert(name.get_name(), "synthetic", &severity, 1, 0);
            Ok(ExitCode::SUCCESS)
        }
        TopupCommand::Run(args) => {
            // Only `run` reports the configured reporting mode at startup.
            tracing::info!(
                sentry_enabled = reporting.is_some(),
                "error reporting configured"
            );
            service::run(&args).await
        }
        TopupCommand::Config {
            command:
                ConfigCommand::Check {
                    secrets,
                    require_sentry,
                    file,
                },
        } => return check_config(&file, secrets, require_sentry),
        TopupCommand::Config {
            command: ConfigCommand::Show { file },
        } => return show_config(&file),
        TopupCommand::Migrate { command: None } => migrate().await,
        TopupCommand::Migrate {
            command: Some(command),
        } => migration_command(command).await,
        TopupCommand::Route {
            command: RouteCommand::Validate { template, file },
        } => return validate_route(&file, template),
        TopupCommand::Route {
            command: RouteCommand::Show { template, file },
        } => return show_route(&file, template),
        TopupCommand::Reconcile(args) => reconcile(&args).await,
        TopupCommand::Rpc { command } => rpc_command(command).await,
        TopupCommand::GuestInfo {
            command: Some(GuestInfoCommand::Serve { bind }),
        } => guest_info::serve(bind).await,
        TopupCommand::GuestInfo { command: None } => {
            async {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&DstackAttestor::new().guest_info().await?)?
                );
                Ok::<_, anyhow::Error>(ExitCode::SUCCESS)
            }
            .await
        }
        TopupCommand::Attest(args) => {
            return match attest(&args).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    eprintln!("{message}");
                    ExitCode::FAILURE
                }
            };
        }
        TopupCommand::Keys(args) => keys(&args).await,
        TopupCommand::Heartbeat(args) => heartbeat(&args).await,
        TopupCommand::Healthcheck(args) => return healthcheck(&args).await,
        TopupCommand::RestoreCheck(args) => restore_check(&args).await,
    };

    result.unwrap_or_else(|error| {
        // The outermost context is the message; the error it wraps, if any, the `error` field.
        match error.source() {
            Some(cause) => tracing::error!(error = %cause, "{error}"),
            None => tracing::error!("{error}"),
        }
        ExitCode::FAILURE
    })
}

async fn keys(args: &KeysArgs) -> anyhow::Result<ExitCode> {
    if args.check {
        let checked = topup::keys::check(&args.backup_dir, &args.owner_dir, &args.app_dir);
        return Ok(if checked.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }

    let signer = DstackSigner::new();
    let (Ok(backup), Ok(owner), Ok(app)) = tokio::join!(
        signer.derive_backup_key(),
        signer.derive_secret(DB_OWNER_KEY_DOMAIN),
        signer.derive_secret(DB_APP_KEY_DOMAIN),
    ) else {
        bail!("failed to derive the backup key and database credentials");
    };
    let backup_key = args.backup_dir.join(topup::keys::BACKUP_KEY_FILE);
    topup::keys::write_backup_key(&backup_key, &backup)
        .with_context(|| format!("failed to write backup key file {}", backup_key.display()))?;
    topup::keys::write_database_credentials(&args.owner_dir, &args.app_dir, &owner, &app)
        .context("failed to write database credential files")?;
    tracing::info!("key files are ready");
    if args.hold {
        wait_for_shutdown_signal()
            .await
            .context("failed to listen for key holder shutdown signal")?;
        tracing::info!("key holder stopped");
    }
    Ok(ExitCode::SUCCESS)
}

async fn heartbeat(args: &HeartbeatArgs) -> anyhow::Result<ExitCode> {
    let pool = connect("heartbeat", 1)
        .await
        .context("failed to connect to database")?;
    let mut interval = tokio::time::interval(Duration::from_secs(args.interval_s));
    let shutdown = wait_for_shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let record = topup::heartbeat::record(&pool)
                    .await
                    .context("failed to record restore heartbeat")?;
                tracing::info!(
                    heartbeat_id = record.id,
                    // RFC 3339, so the operator can compare it with the failure instant.
                    recorded_at = %record
                        .recorded_at
                        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
                    rpo_seconds = record.rpo_seconds,
                    wal_lsn = %record.wal_lsn,
                    "restore heartbeat recorded"
                );
            }
            signal = &mut shutdown => {
                signal.context("failed to listen for heartbeat shutdown signal")?;
                tracing::info!("heartbeat stopped");
                return Ok(ExitCode::SUCCESS);
            }
        }
    }
}

// The exit status is the health signal; failures are logged below error level so a probe every
// 30 s during an outage does not duplicate the service's own error reports.
async fn healthcheck(args: &HealthcheckArgs) -> ExitCode {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(%error, "failed to build the health check client");
            return ExitCode::FAILURE;
        }
    };
    match client.get(args.url.clone()).send().await {
        Ok(response) if response.status() == reqwest::StatusCode::OK => ExitCode::SUCCESS,
        Ok(response) => {
            tracing::warn!(status = %response.status(), "health check failed");
            ExitCode::FAILURE
        }
        Err(error) => {
            tracing::warn!(%error, "health check request failed");
            ExitCode::FAILURE
        }
    }
}

async fn restore_check(args: &RestoreCheckArgs) -> anyhow::Result<ExitCode> {
    let result = run_restore_check(args).await;
    let encoded = match &result {
        Ok(report) => {
            serde_json::to_value(report).context("failed to encode restore check report")?
        }
        Err(error) => json!({ "status": "failed", "failures": [error.to_string()] }),
    };
    if let Some(path) = &args.report {
        write_restore_report(path, &encoded)
            .with_context(|| format!("failed to write restore check report {}", path.display()))?;
    }
    let report = result?;
    println!("{encoded}");
    Ok(if report.status == "ok" {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Runs the post-restore gate; each error's outermost context is the report's failure.
async fn run_restore_check(
    args: &RestoreCheckArgs,
) -> anyhow::Result<topup::restore::RestoreReport> {
    let config = load_config(&args.config)?;
    let routes = config
        .route_set()
        .map_err(anyhow::Error::msg)
        .context("failed to load the route configuration")?;
    // The post-restore gate reads and repairs with owner credentials, never the service login.
    let pool = connect_owner("restore-check", 4)
        .await
        .context("failed to connect to the restored database")?;
    topup::rpc_runtime::preflight(&routes)
        .await
        .map_err(anyhow::Error::msg)?;
    let reconciler = topup::reconciler::Reconciler::from_routes(pool.clone(), Arc::new(routes))
        .context("failed to configure the post-restore reconciler")?;
    let expectations = topup::restore::RestoreExpectations {
        failure_at: args.failure_at,
        expected_lsn: args.expected_lsn.clone(),
    };
    topup::restore::check(&pool, &expectations, &reconciler)
        .await
        .map_err(anyhow::Error::msg)
}

/// Publishes the report atomically, so a reader never sees a partial file.
fn write_restore_report(path: &Path, report: &serde_json::Value) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".tmp.{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, report.to_string())?;
    std::fs::rename(&temporary, path)
}

async fn attest(args: &AttestArgs) -> Result<(), &'static str> {
    let nonce = parse_nonce(&args.nonce)?;
    if args.versions.is_empty()
        || args.versions.iter().any(|&version| {
            topup_core::WebhookKeyId::new(&args.account, args.live, version).is_none()
        })
    {
        return Err("account must be an acct_ id and every version at least 1");
    }

    #[cfg(feature = "dev-signer")]
    if args.dev {
        let signer = DevSigner::derive(&SecretKey32::new([1; 32]));
        let mut keys = Vec::with_capacity(args.versions.len());
        for &version in &args.versions {
            let id = WebhookKeyId::new(&args.account, args.live, version)
                .ok_or("account must be an acct_ id")?;
            let public_key = signer
                .webhook_public_key(&id)
                .await
                .map_err(|_| "development webhook key is invalid")?;
            keys.push(AttestedWebhookKey {
                version,
                public_key,
            });
        }
        let report_data = report_data(&nonce, &args.account, args.live, &keys)
            .ok_or("nonce or account is too long")?;
        return print_attestation(args, &keys, &report_data, &[], &[], &[]);
    }

    let evidence = DstackAttestor::new()
        .attest(&nonce, &args.account, args.live, &args.versions)
        .await
        .map_err(|_| "failed to collect dstack attestation")?;
    print_attestation(
        args,
        &evidence.webhook_keys,
        &evidence.report_data,
        &evidence.quote,
        &evidence.info.app_id,
        &evidence.info.compose_hash,
    )
}

fn parse_nonce(value: &str) -> Result<Vec<u8>, &'static str> {
    if value.is_empty() {
        return Err("nonce must be non-empty hexadecimal");
    }
    if value.len() > 64 {
        return Err("nonce must be at most 32 bytes (64 hexadecimal characters)");
    }
    hex::decode(value).map_err(|_| "nonce must be valid hexadecimal")
}

fn print_attestation(
    args: &AttestArgs,
    keys: &[AttestedWebhookKey],
    report_data: &[u8; 32],
    quote: &[u8],
    app_id: &[u8],
    compose_hash: &[u8],
) -> Result<(), &'static str> {
    let webhook_keys: Vec<_> = keys
        .iter()
        .map(|key| {
            json!({
                "version": key.version,
                "public_key": topup::webhook_keys::standard_webhooks_public_key(&key.public_key),
            })
        })
        .collect();
    let output = json!({
        "object": "attestation",
        "account": args.account,
        "livemode": args.live,
        "webhook_keys": webhook_keys,
        "report_data": hex::encode(report_data),
        "tdx_quote": hex::encode(quote),
        "app_id": if app_id.is_empty() { String::new() } else { format!("0x{}", hex::encode(app_id)) },
        "compose_hash": if compose_hash.is_empty() { String::new() } else { format!("0x{}", hex::encode(compose_hash)) },
    });
    let encoded = serde_json::to_string(&output).map_err(|_| "failed to encode attestation")?;
    println!("{encoded}");
    Ok(())
}

async fn check_payment_settings_cutover(pool: &PgPool) -> anyhow::Result<()> {
    if topup::payment_config::cutover_incomplete(&mut *pool.acquire().await?)
        .await
        .context("failed to read the payment settings cutover")?
    {
        bail!("payment settings cutover is incomplete; upgrade through 0.9.x first");
    }
    Ok(())
}

async fn rpc_command(command: RpcCommand) -> anyhow::Result<ExitCode> {
    let RpcCommand::Check { config: file } = command;
    let config = load_config(&file)?;
    config
        .check_secrets(|name| std::env::var(name).ok())
        .map_err(anyhow::Error::msg)?;
    let routes = config.route_set().map_err(anyhow::Error::msg)?;
    let ids = topup::rpc_runtime::preflight(&routes)
        .await
        .map_err(anyhow::Error::msg)?;
    println!("{}", serde_json::to_string(&ids)?);
    Ok(ExitCode::SUCCESS)
}

async fn reconcile(args: &ReconcileArgs) -> anyhow::Result<ExitCode> {
    let config = load_config(&args.config)?;
    let routes = config
        .route_set()
        .map_err(anyhow::Error::msg)
        .context("failed to load the route configuration")?;
    let pool = connect("reconcile", 4)
        .await
        .context("failed to connect to database")?;
    check_payment_settings_cutover(&pool).await?;
    topup::rpc_runtime::preflight(&routes)
        .await
        .map_err(anyhow::Error::msg)?;
    let reconciler = topup::reconciler::Reconciler::from_routes(pool.clone(), Arc::new(routes))
        .context("failed to configure reconciler")?;
    let result = match topup::reconciler::hold_lease_owner_lock(&pool).await {
        Ok(lease_owner) => {
            let result = reconciler.run_once().await;
            if let Err(error) = lease_owner.release().await {
                tracing::warn!(%error, "failed to release the lease-owner lock");
            }
            result
        }
        Err(error) => Err(error),
    };
    pool.close().await;
    let report = result.context("reconciliation failed")?;
    if !report.succeeded() {
        tracing::error!(
            findings = report.findings.len(),
            failed_checks = report.failed_checks.len(),
            "reconciliation completed with failed checks"
        );
        return Ok(ExitCode::FAILURE);
    }
    tracing::info!(findings = report.findings.len(), "reconciliation completed");
    Ok(ExitCode::SUCCESS)
}

#[cfg(unix)]
async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};

    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        received = terminate.recv() => received
            .ok_or_else(|| Error::new(ErrorKind::BrokenPipe, "SIGTERM listener closed")),
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

fn load_config(path: &Path) -> anyhow::Result<topup::config::Config> {
    topup::config::Config::load(path)
        .map_err(anyhow::Error::msg)
        .context("failed to load the service configuration")
}

/// `DATABASE_URL`, the database login of this container (libpq reads its password from
/// `PGPASSFILE`).
fn database_url(command: &'static str) -> anyhow::Result<String> {
    std::env::var("DATABASE_URL")
        .ok()
        .filter(|value| !value.is_empty())
        .with_context(|| format!("DATABASE_URL is required for {command}"))
}

/// Connects a pool of at most `max_connections` to `DATABASE_URL`.
async fn connect(command: &'static str, max_connections: u32) -> anyhow::Result<PgPool> {
    let url = database_url(command)?;
    Ok(topup::db::connect(&url, command, max_connections).await?)
}

/// [`connect`] for the commands that create roles and repair the ledger (`migrate`,
/// `restore-check`): the login must own the database or be a superuser, so a container given the
/// application login fails here rather than part-way through.
async fn connect_owner(command: &'static str, max_connections: u32) -> anyhow::Result<PgPool> {
    let pool = connect(command, max_connections).await?;
    let (user, owner): (String, bool) = sqlx::query_as(
        "SELECT current_user::text, \
                pg_catalog.pg_get_userbyid(d.datdba) = current_user \
                    OR (SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user) \
         FROM pg_catalog.pg_database d WHERE d.datname = current_database()",
    )
    .fetch_one(&pool)
    .await
    .context("failed to read the database login's role")?;
    if !owner {
        pool.close().await;
        bail!("{command} requires the database owner; DATABASE_URL logs in as `{user}`");
    }
    Ok(pool)
}

/// Queue depth of every dstack signer actor.
const SIGNER_QUEUE: NonZeroUsize =
    NonZeroUsize::new(32).expect("constant signer queue is non-zero");
/// Maximum duration of one dstack signing request.
const SIGNER_TIMEOUT: Duration = Duration::from_secs(15);

fn spawn_signer() -> std::io::Result<SignerHandle> {
    SignerHandle::spawn(DstackSigner::new(), SIGNER_QUEUE, SIGNER_TIMEOUT)
}

/// Refuses old or unfinished cutovers before the migration runner can change the database.
async fn check_payment_settings_migration(pool: &PgPool) -> anyhow::Result<()> {
    let mut connection = pool.acquire().await?;
    let (has_migrations, has_cutover): (bool, bool) = sqlx::query_as(
        "SELECT to_regclass('public._sqlx_migrations') IS NOT NULL, \
                to_regclass('public.payment_settings_cutover') IS NOT NULL",
    )
    .fetch_one(&mut *connection)
    .await
    .context("failed to read the database migration tables")?;
    if has_migrations {
        let needs_cutover: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM _sqlx_migrations WHERE success) \
                    AND NOT EXISTS (SELECT 1 FROM _sqlx_migrations \
                                    WHERE version = 20261024000000 AND success)",
        )
        .fetch_one(&mut *connection)
        .await
        .context("failed to read the payment settings migration status")?;
        if needs_cutover {
            bail!("payment settings cutover is incomplete; upgrade through 0.9.x first");
        }
    }
    if has_cutover
        && topup::payment_config::cutover_incomplete(&mut connection)
            .await
            .context("failed to read the payment settings cutover")?
    {
        bail!("payment settings cutover is incomplete; upgrade through 0.9.x first");
    }
    Ok(())
}

async fn migration_command(command: MigrationCommand) -> anyhow::Result<ExitCode> {
    let (MigrationCommand::Export { args, .. } | MigrationCommand::Import { args, .. }) = &command;
    if matches!(
        command,
        MigrationCommand::Export {
            snapshot_check: true,
            ..
        }
    ) {
        anyhow::ensure!(
            args.directory.join("snapshot.id").try_exists()?,
            "migration snapshot is not ready"
        );
        return Ok(ExitCode::SUCCESS);
    }
    if matches!(command, MigrationCommand::Export { snapshot: true, .. }) {
        // Invalidate health readiness before any connection wait on a restarted snapshot job.
        topup::migration::reset_snapshot(&args.directory)?;
    }
    let config = topup::migration::Config::load(&args.config)?;
    let pool = connect_owner("migration", 2).await?;
    let signer = DstackSigner::new();
    match &command {
        MigrationCommand::Export { args, snapshot, .. } => {
            if *snapshot {
                topup::migration::snapshot(&pool, &args.directory).await?;
                return Ok(ExitCode::SUCCESS);
            }
            let config = config
                .migration_export
                .context("migration_export configuration is required")?;
            let transfer = topup::migration::Transfer::s3(&config.object)?;
            transfer
                .export(&config, &signer, &DstackAttestor::new(), &args.directory)
                .await?;
        }
        MigrationCommand::Import {
            args,
            verify,
            wait_s,
        } => {
            let config = config
                .migration_import
                .context("migration_import configuration is required")?;
            let identity = topup::migration::import_identity(&signer).await?;
            if *verify {
                topup::migration::verify_import(&config, &pool, &identity, &args.directory).await?;
            } else {
                let transfer = topup::migration::Transfer::s3(&config.object)?;
                transfer
                    .import(
                        &config,
                        &pool,
                        &identity,
                        &DstackAttestor::new(),
                        &args.directory,
                        Duration::from_secs(*wait_s),
                    )
                    .await?;
            }
        }
    }
    pool.close().await;
    tracing::info!("migration job completed");
    Ok(ExitCode::SUCCESS)
}

async fn migrate() -> anyhow::Result<ExitCode> {
    let pool = connect_owner("migrate", 1)
        .await
        .context("failed to connect to database")?;
    check_payment_settings_migration(&pool).await?;
    topup::db::migrate(&pool)
        .await
        .context("failed to apply database migrations")?;
    tracing::info!("database migrations applied");
    Ok(ExitCode::SUCCESS)
}

fn show_route(file: &Path, template: bool) -> ExitCode {
    let resolved = std::fs::read_to_string(file)
        .map_err(|error| format!("failed to read route file `{}`: {error}", file.display()))
        .and_then(|yaml| {
            route::parse_and_validate(&yaml, template)
                .map_err(|error| format!("route file `{}` is invalid: {error}", file.display()))
        })
        .and_then(|route| route::resolved_json(&route));
    match resolved {
        Ok(json) => {
            print!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn check_config(file: &Path, secrets: bool, require_sentry: bool) -> ExitCode {
    if require_sentry
        && topup::observability::require_sentry_dsn(std::env::var("SENTRY_DSN").ok().as_deref())
            .is_err()
    {
        eprintln!("production preflight requires a present, valid SENTRY_DSN");
        return ExitCode::FAILURE;
    }
    match topup::config::Config::load(file) {
        Ok(config) => {
            if secrets && let Err(error) = config.check_environment_secrets() {
                eprintln!("{error}");
                return ExitCode::FAILURE;
            }
            println!(
                "configuration `{}` is valid: {} routes, {} RPC providers{}{}",
                file.display(),
                config.routes.len(),
                config.rpc.len().saturating_mul(2),
                if secrets {
                    ", every provider key fits its URL"
                } else {
                    "; provider keys were not checked"
                },
                if config.public_origin.is_none() || config.admin_key.is_none() {
                    "; the origin or the admin key is left to `topup run`'s environment"
                } else {
                    ""
                }
            );
            for route in &config.routes {
                println!(
                    "route {} price {:?}; source opt-in: {}",
                    route.route, route.pricing.mode, route.pricing.allow_unclear_sources
                );
                if !route.livemode {
                    println!(
                        "  testnet valuation: mainnet feeds and exchange markets; test tokens have no market"
                    );
                }
                for (role, sources) in route.pricing.roles() {
                    for (order, source) in sources.iter().enumerate() {
                        println!(
                            "  {role}[{order}]: {}",
                            serde_json::to_string(source)
                                .unwrap_or_else(|_| "invalid source".into())
                        );
                        if let topup_core::price::Source::Chainlink {
                            feed,
                            chain_id,
                            observation_chain_id,
                            ..
                        } = source
                            && let Some(metadata) = topup_core::price::feed(feed, *chain_id)
                        {
                            println!(
                                "    address={} decimals={} heartbeat_s={} margin_s={} deviation_bps={} observation_chain_id={:?}",
                                metadata.address,
                                metadata.decimals,
                                metadata.heartbeat_s,
                                metadata.margin_s,
                                metadata.deviation_bps,
                                observation_chain_id
                            );
                        }
                        if let topup_core::price::Source::UniswapV2Twap { twap, .. } = source {
                            println!(
                                "    TWAP={twap:?}; sample_interval_s={}; ETH/USD={:?}",
                                config.twap_sample_interval_s,
                                topup_core::price::feed("ETH_USD", 1)
                            );
                        }
                        if let Some(provider) = topup_core::price::provider(source.company()) {
                            println!(
                                "    licensing={:?}; owner={}; rate_limit={}",
                                provider.verdict, provider.legal_owner, provider.rate_limit
                            );
                        }
                    }
                }
                if let Some(sequencer) = &route.pricing.sequencer_uptime {
                    println!(
                        "  sequencer: {:?}; {:?}",
                        sequencer,
                        topup_core::price::feed(&sequencer.feed, 8453)
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn show_config(file: &Path) -> ExitCode {
    match topup::config::Config::load(file).and_then(|config| config.resolved_json()) {
        Ok(json) => {
            print!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn validate_route(file: &Path, template: bool) -> ExitCode {
    let yaml = match std::fs::read_to_string(file) {
        Ok(yaml) => yaml,
        Err(error) => {
            eprintln!("failed to read route file `{}`: {error}", file.display());
            return ExitCode::FAILURE;
        }
    };
    match route::parse_and_validate(&yaml, template) {
        Ok(_) => {
            let kind = if template {
                "route template"
            } else {
                "route file"
            };
            println!(
                "{kind} `{}` is valid at schema level; on-chain deployment and Safe control were not checked",
                file.display()
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("route file `{}` is invalid: {error}", file.display());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_nonce;

    #[test]
    fn custody_schedule_defaults_to_six_hours_and_rejects_zero_intervals() {
        use clap::Parser;
        let cli = super::Cli::try_parse_from(["topup", "run", "--config", "topup.yaml"]).unwrap();
        let super::TopupCommand::Run(args) = cli.command else {
            panic!("expected run");
        };
        assert_eq!(
            std::time::Duration::from_secs(args.custody_interval_s),
            topup::reconciler::DEFAULT_CUSTODY_INTERVAL
        );
        assert_eq!(
            std::time::Duration::from_secs(u64::from(args.custody_unsettled_alert_after_s)),
            topup::reconciler::DEFAULT_CUSTODY_UNSETTLED_ALERT_AFTER
        );
        for flag in ["--custody-interval-s", "--custody-unsettled-alert-after-s"] {
            assert!(
                super::Cli::try_parse_from(["topup", "run", "--config", "topup.yaml", flag, "0"])
                    .is_err()
            );
            assert!(
                super::Cli::try_parse_from([
                    "topup",
                    "run",
                    "--config",
                    "topup.yaml",
                    flag,
                    "3600"
                ])
                .is_ok()
            );
        }
    }

    #[test]
    fn synthetic_alert_cli_accepts_every_business_alert_and_rejects_unknown_names() {
        use clap::Parser;
        for alert in <super::SyntheticAlert as clap::ValueEnum>::value_variants() {
            let value = clap::ValueEnum::to_possible_value(alert).unwrap();
            assert!(
                super::Cli::try_parse_from([
                    "topup",
                    "alert-test",
                    "--alert",
                    value.get_name(),
                    "--severity",
                    "critical"
                ])
                .is_ok()
            );
        }
        assert!(super::Cli::try_parse_from(["topup", "alert-test", "--alert", "unknown"]).is_err());
        assert!(
            super::Cli::try_parse_from([
                "topup",
                "config",
                "check",
                "--require-sentry",
                "topup.yaml"
            ])
            .is_ok()
        );
    }

    #[test]
    fn nonce_policy_accepts_one_through_thirty_two_bytes() {
        assert_eq!(parse_nonce("00"), Ok(vec![0]));
        assert_eq!(parse_nonce(&"ab".repeat(32)), Ok(vec![0xab; 32]));
    }

    #[test]
    fn nonce_policy_rejects_empty_oversized_and_invalid_values() {
        assert_eq!(parse_nonce(""), Err("nonce must be non-empty hexadecimal"));
        assert_eq!(
            parse_nonce(&"ab".repeat(33)),
            Err("nonce must be at most 32 bytes (64 hexadecimal characters)")
        );
        assert_eq!(parse_nonce("0"), Err("nonce must be valid hexadecimal"));
        assert_eq!(parse_nonce("zz"), Err("nonce must be valid hexadecimal"));
    }
}
