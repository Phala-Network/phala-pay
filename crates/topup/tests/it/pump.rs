//! PostgreSQL integration tests for concurrent deposit pumps.

use crate::support::routes;
use crate::support::server::{Server, rpc_block, rpc_result};
use crate::support::sql;
use std::ops::Range;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration as StdDuration;

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use sqlx::{PgPool, Row};
use tokio::sync::{Barrier, Semaphore};
use tokio_util::sync::CancellationToken;
use topup::db::{self, EventObject, NewDeposit, OutboxEvent, StoredValuation, TransitionEffects};
use topup::finality::FinalityWatch;
use topup::jitter::JitterSource;
use topup::pump::{
    AgeAlertConfig, AgeAlerter, Pump, PumpConfig, RunOnceResult, Step, StepResult, StepSet,
};
use topup::routes::RouteSet;
use topup::steps::confirm::ConfirmStep;
use topup_adapters::chain::evm::{
    ChainError, ChainReader, FinalizedHead, ReceiptLookup, TransferLog,
};
use topup_adapters::pricing::{Observation, PriceError, PriceSource};
use topup_core::deposit::{DepositState, RetryError, StepOutcome, WaitReason};
use topup_core::money::{MinorAmount, PRICE_SCALE, ScaledPrice};
use topup_core::route::{ChainHeads, Confirmations, RouteFile};
use topup_core::valuation::{SourceId, UnixSeconds};
use uuid::Uuid;

use crate::support::seed::{self, NewAccount, NewAddress};
use crate::support::with_database;

/// Counts actual JSON-RPC methods on two HTTP endpoints, including the confirm head reads.
#[derive(Clone, Default)]
struct AbsentRpc {
    methods: Arc<[AtomicU64; 2]>,
    receipts: Arc<[AtomicU64; 2]>,
    head: Arc<AtomicU64>,
    first_receipts: Arc<StepControl>,
}

async fn absent_rpc(
    axum::extract::State(state): axum::extract::State<AbsentRpc>,
    axum::extract::Path(endpoint): axum::extract::Path<usize>,
    axum::Json(request): axum::Json<serde_json::Value>,
) -> axum::Json<serde_json::Value> {
    state.methods[endpoint].fetch_add(1, Ordering::SeqCst);
    let result = match request["method"].as_str().expect("RPC method") {
        "eth_getTransactionReceipt" => {
            if state.receipts[endpoint].fetch_add(1, Ordering::SeqCst) == 0 {
                state.first_receipts.started.add_permits(1);
                state
                    .first_receipts
                    .release
                    .acquire()
                    .await
                    .expect("release")
                    .forget();
            }
            serde_json::Value::Null
        }
        "eth_getBlockByNumber" => {
            let number = state.head.load(Ordering::SeqCst);
            rpc_block(number, 0)
        }
        method => panic!("unexpected RPC method: {method}"),
    };
    rpc_result(&request, result)
}

#[tokio::test]
async fn absent_confirm_and_watcher_share_one_schedule_for_twenty_four_hours() -> Result<()> {
    for (watcher_due_at_first, previously_final) in [(false, false), (true, false), (true, true)] {
        with_database(async |context| {
            let pool = &context.app_pool;
            let seed = seed_account(pool, 30).await?;
            let id = insert_deposit(pool, seed, 30).await?;
            sqlx::query("UPDATE deposits SET final_at=CASE WHEN $2 THEN now() END WHERE id=$1")
                .bind(id)
                .bind(previously_final)
                .execute(pool)
                .await?;
            let due = DateTime::from_timestamp(2_000_000_000, 0).context("clock")?;
            let rpc = AbsentRpc::default();
            rpc.head.store(500, Ordering::SeqCst);
            let api = axum::Router::new().route("/{endpoint}", axum::routing::post(absent_rpc));
            let node = Server::start(api.with_state(rpc.clone())).await?;
            let pricing = Arc::new(FixedPrice(Observation {
                source: SourceId::new("unused"),
                price: ScaledPrice::new(100_000_000, PRICE_SCALE)?,
                observed_at: UnixSeconds::new(0),
            }));
            let confirm = ConfirmStep::single(
                pool.clone(),
                confirmation_route(),
                node.reader("/0")?,
                node.reader("/1")?,
                pricing,
                None,
                None,
            );
            let pump = default_pump(pool, static_steps(PAUSED).with_detected(Box::new(confirm)))?;
            let watch = Arc::new(FinalityWatch::single(
                pool.clone(),
                Arc::default(),
                1,
                node.reader("/0")?,
                node.reader("/1")?,
            ));
            if watcher_due_at_first {
                seed::checkpoint(pool, 1, 500, due).await?;
            }
            if previously_final {
                // Old final markers belong to the watcher even before S is persisted.
                let first_watch = Arc::clone(&watch);
                let first = tokio::spawn(async move { first_watch.watch_once_at(1, due).await });
                rpc.first_receipts.wait_started().await?;
                ensure!(pump.run_once_at(due).await? == RunOnceResult::Idle);
                ensure!(
                    watch.watch_once_at(1, due).await?.watched == 0,
                    "duplicate watcher during lease"
                );
                rpc.first_receipts.release();
                rpc.first_receipts.release();
                ensure!(first.await??.watched == 1);
            } else {
                // A pump's active lease excludes the watcher before initial S entry.
                let first_pump = pump.clone();
                let first = tokio::spawn(async move { first_pump.run_once_at(due).await });
                rpc.first_receipts.wait_started().await?;
                let during = watch.watch_once_at(1, due).await?;
                rpc.first_receipts.release();
                rpc.first_receipts.release();
                ensure!(first.await?? == applied(id));
                ensure!(during.watched == 0, "watcher read during the pump lease");
                let timeline: serde_json::Value = sql::value_for(
                    pool,
                    "SELECT evidence FROM transitions WHERE deposit_id=$1 ORDER \
                        BY created_at DESC LIMIT 1",
                    id,
                )
                .await?;
                ensure!(
                    timeline["error"] == "log_absent_at_finality",
                    "finality evidence lost: {timeline}"
                );
            }
            let gauges = topup::observability::metrics::render_chain_reads_at(
                pool,
                &topup::routes::RouteSet::default(),
                due,
            )
            .await?;
            for name in [
                "topup_finality_unresolved",
                "topup_finality_unresolved_entries_24h",
            ] {
                let count = 1;
                ensure!(
                    gauges
                        .lines()
                        .any(|line| line == format!("{name}{{chain_id=\"1\"}} {count}")),
                    "confirm absence missing from {name}"
                );
            }
            let mut elapsed = 60;
            while elapsed < 86_400 {
                for probe in [elapsed - 1, elapsed, elapsed + 1] {
                    if probe == 600 && !watcher_due_at_first {
                        rpc.head.store(500, Ordering::SeqCst);
                        seed::checkpoint(pool, 1, 500, due).await?;
                    }
                    let now = due + Duration::seconds(probe);
                    let before = rpc
                        .receipts
                        .each_ref()
                        .map(|count| count.load(Ordering::SeqCst));
                    let (pumped, watched) =
                        tokio::join!(pump.run_once_at(now), watch.watch_once_at(1, now));
                    pumped?;
                    watched?;
                    for (endpoint, previous) in before.into_iter().enumerate() {
                        let expected = u64::from(probe == elapsed);
                        ensure!(
                            rpc.receipts[endpoint].load(Ordering::SeqCst) - previous == expected,
                            "duplicate or unscheduled check at {probe} on endpoint \
                                {endpoint}"
                        );
                    }
                    let (entry, next_confirm, next_watch): (
                        DateTime<Utc>,
                        DateTime<Utc>,
                        DateTime<Utc>,
                    ) = sql::row_for(
                        pool,
                        "SELECT first_unresolved_at,next_attempt_at,\
                            finality_check_at FROM deposits WHERE id=$1",
                        id,
                    )
                    .await?;
                    ensure!(entry == due, "entry timestamp overwritten");
                    if probe == elapsed {
                        let interval = if elapsed < 600 {
                            60
                        } else if elapsed < 21_600 {
                            600
                        } else {
                            3600
                        };
                        ensure!(
                            next_confirm == now + Duration::seconds(interval)
                                && next_watch == next_confirm,
                            "schedules differ at {elapsed}: confirm={next_confirm}, \
                                watch={next_watch}, now={now}"
                        );
                    }
                }
                elapsed += if elapsed < 600 {
                    60
                } else if elapsed < 21_600 {
                    600
                } else {
                    3600
                };
            }
            for endpoint in 0..2 {
                let checks = rpc.receipts[endpoint].load(Ordering::SeqCst);
                let methods = rpc.methods[endpoint].load(Ordering::SeqCst);
                ensure!(checks <= 63, "{checks} checks on endpoint {endpoint}");
                ensure!(
                    methods <= 252,
                    "{methods} actual RPC methods on endpoint {endpoint}"
                );
                println!(
                    "24h endpoint {endpoint}: {checks} checks, {methods} actual \
                        RPC methods (limit 252); \
                        watcher_due_at_first={watcher_due_at_first}, \
                        previously_final={previously_final}"
                );
            }
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn positive_reincluded_provisional_transfer_returns_to_confirm_without_extra_watcher_reads()
-> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 32).await?;
        let id = insert_deposit(pool, seed, 32).await?;
        let now = DateTime::from_timestamp_micros(Utc::now().timestamp_micros())
            .context("PostgreSQL precision clock")?;
        sqlx::query(
            "UPDATE deposits SET final_at=NULL,first_unresolved_at=$2 - interval '7 hours',\
            finality_due_at=$2 - interval '7 hours',finality_check_at=$2,\
            next_attempt_at=$2 WHERE id=$1",
        )
        .bind(id)
        .bind(now)
        .execute(pool)
        .await?;
        seed::checkpoint(pool, 1, 500, now).await?;
        let deposit = seed::deposit(pool, id).await?;
        let mut corrected = transfer_log(&deposit, evm_address(32));
        corrected.block_number += 1;
        corrected.block_hash = b256(99);
        corrected.log_index += 1;
        let pump = confirming_pump(pool, vec![corrected.clone()])?;
        let watch = finality_watch(pool, vec![corrected], pump.clone());
        ensure!(pump.run_once_at(now).await? == RunOnceResult::Idle);
        ensure!(watch.watch_once_at(1, now).await?.watched == 1);
        ensure!(
            watch.watch_once_at(1, now).await?.watched == 0,
            "positive handoff cannot restart the watcher at the same due time"
        );
        ensure!(
            seed::deposit(pool, id).await?.state == DepositState::Confirmed,
            "watcher did not confirm within its claim"
        );
        let (entry, scheduled): (DateTime<Utc>, Option<DateTime<Utc>>) = sql::row_for(
            pool,
            "SELECT first_unresolved_at,finality_check_at FROM deposits WHERE id=$1",
            id,
        )
        .await?;
        ensure!(entry == now - Duration::hours(7) && scheduled == Some(now + Duration::hours(1)));
        ensure!(
            watch
                .watch_once_at(1, now + Duration::seconds(2))
                .await?
                .watched
                == 0
        );

        let stored = seed::deposit(pool, id).await?;
        ensure!(
            stored.state == DepositState::Confirmed
                && stored.amount_atomic == deposit.amount_atomic
                && stored.block_hash == b256(99)
                && stored.final_at.is_some()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn watcher_resolution_wakes_confirm_immediately_without_clearing_entry_history() -> Result<()>
{
    for was_unresolved in [false, true] {
        with_database(async |context| {
            let pool = &context.app_pool;
            let seed = seed_account(pool, 31).await?;
            let id = insert_deposit(pool, seed, 31).await?;
            let now = DateTime::from_timestamp_micros(Utc::now().timestamp_micros())
                .context("PostgreSQL precision clock")?;
            sqlx::query(
                "UPDATE deposits SET final_at=NULL,first_unresolved_at=CASE WHEN $2 THEN $3 - \
                interval '7 hours' END,next_attempt_at=$3 WHERE id=$1",
            )
            .bind(id)
            .bind(was_unresolved)
            .bind(now)
            .execute(pool)
            .await?;
            seed::checkpoint(pool, 1, 500, now).await?;
            let deposit = seed::deposit(pool, id).await?;
            let logs = vec![transfer_log(&deposit, evm_address(31))];
            let pump = confirming_pump(pool, logs.clone())?;
            let watch = finality_watch(pool, logs, pump.clone());
            ensure!(watch.watch_once_at(1, now).await?.finalized == u64::from(was_unresolved));
            if !was_unresolved {
                ensure!(
                    pump.run_once_at(now).await? == applied(id),
                    "normal confirmation delayed"
                );
            }
            let stored = seed::deposit(pool, id).await?;
            ensure!(stored.state == DepositState::Confirmed && stored.final_at.is_some());
            let entry: Option<DateTime<Utc>> = sql::value_for(
                pool,
                "SELECT first_unresolved_at FROM deposits WHERE id=$1",
                id,
            )
            .await?;
            ensure!(entry == was_unresolved.then_some(now - Duration::hours(7)));
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn two_pumps_racing_on_one_deposit_apply_exactly_one_transition() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 1).await?;
        let id = insert_deposit(pool, seed, 1).await?;
        let control = Arc::new(StepControl::default());
        let steps = blocking_steps(Arc::clone(&control), StepOutcome::Advance);
        let pump = default_pump(pool, steps)?;

        let first_pump = pump.clone();
        let first = tokio::spawn(async move { first_pump.run_once().await });
        control.wait_started().await?;
        let second = pump.run_once().await?;
        ensure!(second == RunOnceResult::Idle);
        control.release();
        ensure!(first.await.context("first pump task")?? == applied(id));
        ensure!(transition_count(pool, id).await? == 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn late_step_result_is_stale_after_the_lease_is_reclaimed() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 2).await?;
        let id = insert_deposit(pool, seed, 2).await?;
        let control = Arc::new(StepControl::default());
        let slow = default_pump(
            pool,
            blocking_steps(Arc::clone(&control), StepOutcome::Advance),
        )?;
        let slow_task = tokio::spawn(async move { slow.run_once().await });
        control.wait_started().await?;

        sql::execute_for(
            pool,
            "UPDATE deposits SET lease_until = now() - interval '1 second' WHERE id = $1",
            id,
        )
        .await?;
        let fast = default_pump(pool, static_steps(StepOutcome::Advance))?;
        ensure!(fast.run_once().await? == applied(id));
        control.release();
        ensure!(
            slow_task.await.context("slow pump task")?? == RunOnceResult::Stale { deposit_id: id }
        );
        ensure!(transition_count(pool, id).await? == 1);
        let stored = seed::deposit(pool, id).await?;
        ensure!(stored.state == DepositState::Confirmed);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_dead_workers_lease_expires_and_the_deposit_is_reclaimed() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 3).await?;
        let id = insert_deposit(pool, seed, 3).await?;
        let dead_worker_lease = Uuid::new_v4();
        let claimed = db::claim_deposit(pool, dead_worker_lease)
            .await?
            .context("dead worker should claim the deposit")?;
        ensure!(claimed.id == id);

        let second = test_pump(
            pool,
            static_steps(PAUSED),
            PumpConfig {
                wait_interval: StdDuration::from_secs(5),
                ..PumpConfig::default()
            },
            0,
        )?;
        ensure!(second.run_once().await? == RunOnceResult::Idle);

        sql::execute_for(
            pool,
            "UPDATE deposits SET lease_until = now() - interval '1 second' WHERE id = $1",
            id,
        )
        .await?;
        ensure!(second.run_once().await? == applied(id));
        ensure!(transition_count(pool, id).await? == 1);
        ensure!(seed::deposit(pool, id).await?.attempt == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn step_evidence_and_events_commit_with_the_transition() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 9).await?;
        let id = insert_deposit(pool, seed, 13).await?;
        let event_id = Uuid::new_v4();
        let result = StepResult {
            outcome: StepOutcome::Advance,
            evidence: json!({"provider": "test", "confirmed": true}),
            events: vec![OutboxEvent {
                id: event_id,
                event_type: "deposit.credited".to_owned(),
                account_id: seed.account_id,
                livemode: true,
                object: EventObject::Deposit(id),
                next_attempt_at: Utc::now(),
                actor: topup::db::SYSTEM_ACTOR.to_owned(),
                request: None,
                signing_key_version: None,
            }],
            effects: TransitionEffects {
                mark_final: false,
                first_unresolved: false,
                confirmation_evidence: None,
                dual_verified: false,
                sanctions_hit: false,
                canonical_evidence: None,
                valuation: Some(StoredValuation {
                    valuation_at: Utc::now(),
                    price_scaled: 12_345_678,
                    price_source: "spot".to_owned(),
                    credit_minor: MinorAmount::new(1_234),
                    quote: json!({"primary": {"source": "test"}}),
                }),
                lock_consumption: None,
            },
        };
        let pump = default_pump(pool, result_steps(result))?;

        ensure!(pump.run_once().await? == applied(id));
        let evidence: serde_json::Value =
            sqlx::query("SELECT evidence FROM transitions WHERE deposit_id = $1")
                .bind(id)
                .fetch_one(pool)
                .await?
                .try_get(0)?;
        ensure!(evidence == json!({"provider": "test", "confirmed": true}));
        let event_count: i64 = sqlx::query("SELECT count(*) FROM events WHERE id = $1")
            .bind(event_id)
            .fetch_one(pool)
            .await?
            .try_get(0)?;
        ensure!(event_count == 1);
        let stored = seed::deposit(pool, id).await?;
        ensure!(stored.state == DepositState::Confirmed);
        ensure!(stored.price_scaled == Some(12_345_678));
        ensure!(stored.price_source.as_deref() == Some("spot"));
        ensure!(stored.credit_minor == Some(MinorAmount::new(1_234)));
        ensure!(stored.quote == Some(json!({"primary": {"source": "test"}})));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn two_pumps_consume_one_rate_lock_only_once() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 14).await?;
        let first_id = insert_deposit(pool, seed, 14).await?;
        let second_id = insert_deposit(pool, seed, 15).await?;
        let now = Utc::now();
        let window = now - Duration::minutes(1)..now + Duration::minutes(15);
        open_quote(pool, seed, window).await?;
        let first = seed::deposit(pool, first_id).await?;
        let second = seed::deposit(pool, second_id).await?;
        let logs = vec![
            transfer_log(&first, evm_address(14)),
            transfer_log(&second, evm_address(14)),
        ];
        let pump = default_pump(
            pool,
            static_steps(PAUSED).with_detected(Box::new(RacingConfirm {
                confirm: confirm_step(pool, logs.clone()),
                ready: Barrier::new(2),
            })),
        )?;
        let (first, second) = tokio::join!(pump.run_once(), pump.run_once());
        let results = [first?, second?];
        let (winner, loser) = match results {
            [
                RunOnceResult::Applied { deposit_id: winner },
                RunOnceResult::Contended { deposit_id: loser },
            ]
            | [
                RunOnceResult::Contended { deposit_id: loser },
                RunOnceResult::Applied { deposit_id: winner },
            ] => (winner, loser),
            _ => anyhow::bail!("expected one consumption and one contention: {results:?}"),
        };
        let consumed_by: Uuid = sql::value_for(
            pool,
            "SELECT consumed_by FROM quotes WHERE id = (SELECT quote_id FROM addresses \
                    WHERE id = $1)",
            seed.address_id,
        )
        .await?;
        ensure!(consumed_by == winner);
        let losing = seed::deposit(pool, loser).await?;
        ensure!(losing.state == DepositState::Detected && losing.price_source.is_none());
        ensure!(losing.lease_token.is_none());
        ensure!(transition_count(pool, loser).await? == 0);
        let (due, receipts, watcher_owned): (DateTime<Utc>, i32, bool) = sql::row_for(
            pool,
            "SELECT finality_check_at,confirm_receipt_checks,\
                    deposit_finality_pending(deposits) FROM deposits WHERE id=$1",
            loser,
        )
        .await?;
        ensure!(receipts == 1 && watcher_owned);
        // Receipt admission survives the rollback. The watcher owns recovery at the
        // reserved due time; another normal pump claim cannot spend that receipt again.
        seed::checkpoint(pool, 1, 500, due).await?;
        let recovery = confirming_pump(pool, logs.clone())?;
        let watch = finality_watch(pool, logs, recovery);
        let watched = watch.watch_once_at(1, due).await?;
        ensure!(watched.watched == 1 && watched.failed == 0);
        let confirmed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM deposits WHERE id IN ($1, $2) AND state = 'confirmed'",
        )
        .bind(first_id)
        .bind(second_id)
        .fetch_one(pool)
        .await?;
        ensure!(confirmed == 2);
        let recovered = seed::deposit(pool, loser).await?;
        ensure!(recovered.price_source.as_deref() == Some("spot"));
        ensure!(recovered.credit_minor == Some(MinorAmount::new(100)));
        for id in [first_id, second_id] {
            ensure!(transition_count(pool, id).await? == 1);
            let receipts: i32 = sql::value_for(
                pool,
                "SELECT confirm_receipt_checks FROM deposits WHERE id=$1",
                id,
            )
            .await?;
            ensure!(receipts == 1, "normal receipt quota was reset");
        }
        let locked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM deposits WHERE id IN ($1, $2) AND price_source = 'lock' \
                    AND credit_minor = 777",
        )
        .bind(first_id)
        .bind(second_id)
        .fetch_one(pool)
        .await?;
        ensure!(locked == 1);
        let (lock_status, reserved) = quote_state(pool, seed).await?;
        ensure!(lock_status == "consumed" && !reserved);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn confirm_uses_lock_only_within_amount_and_time_tolerance() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let cases = [
            (
                "within", 19_u8, 1_010_u64, 900_i64, -10_i64, "lock", 777_u64, true,
            ),
            ("under", 20, 989, 900, -10, "spot", 98, false),
            ("over", 21, 1_011, 900, -10, "spot", 101, false),
            ("late", 22, 1_000, -1, -10, "spot", 100, false),
            ("exclusive_start", 23, 1_000, 900, 0, "spot", 100, false),
            ("before_start", 24, 1_000, 900, 1, "spot", 100, false),
            ("inclusive_end", 25, 1_000, 0, -10, "lock", 777, true),
        ];

        for (name, number, amount, expiry_seconds, start_seconds, source, credit, consumed) in cases
        {
            let seed = seed_account(pool, number).await?;
            let deposit_id = insert_deposit(pool, seed, number).await?;
            sqlx::query("UPDATE deposits SET amount_atomic = $2::text::numeric WHERE id = $1")
                .bind(deposit_id)
                .bind(amount.to_string())
                .execute(pool)
                .await?;
            // Chain block times are whole seconds; pin one and derive the expiry from
            // it so the window check does not depend on when the second ticks over.
            let block_time = DateTime::from_timestamp(Utc::now().timestamp(), 0)
                .context("whole-second block time")?;
            sqlx::query("UPDATE deposits SET block_time = $2 WHERE id = $1")
                .bind(deposit_id)
                .bind(block_time)
                .execute(pool)
                .await?;
            let expires_at = block_time + Duration::seconds(expiry_seconds);
            open_quote(
                pool,
                seed,
                block_time + Duration::seconds(start_seconds)..expires_at,
            )
            .await?;

            let deposit = seed::deposit(pool, deposit_id).await?;
            let pump = confirming_pump(pool, vec![transfer_log(&deposit, evm_address(number))])?;
            ensure!(pump.run_once().await? == applied(deposit_id));

            let stored = seed::deposit(pool, deposit_id).await?;
            ensure!(stored.price_source.as_deref() == Some(source), "{name}");
            ensure!(
                stored.credit_minor == Some(MinorAmount::new(credit)),
                "{name}"
            );
            let (lock_status, reserved) = quote_state(pool, seed).await?;
            ensure!(
                lock_status == if consumed { "consumed" } else { "open" },
                "{name}"
            );
            ensure!(reserved != consumed, "{name}");

            // The confirmed deposit stays claimable; move it out of the queue so the next
            // case's pump cannot claim it ahead of that case's deposit on a slow setup.
            sql::execute_for(
                pool,
                "UPDATE deposits SET next_attempt_at = now() + interval '1 day' WHERE id = $1",
                deposit_id,
            )
            .await?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn in_window_payment_finalized_after_the_window_never_emits_expired() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 23).await?;
        let deposit_id = insert_deposit(pool, seed, 23).await?;
        let expires_at = Utc::now() - Duration::seconds(1);
        sqlx::query("UPDATE deposits SET block_time = $2 WHERE id = $1")
            .bind(deposit_id)
            .bind(expires_at - Duration::seconds(1))
            .execute(pool)
            .await?;
        open_quote(pool, seed, expires_at - Duration::seconds(10)..expires_at).await?;

        // The scanner has committed through a finalized block past the window, and with it
        // the in-window payment, which still awaits the confirm step.
        sql::execute_for(
            pool,
            "INSERT INTO cursors (chain_id, scanned_block, scanned_block_time) VALUES (1, \
                    0, $1)",
            Utc::now(),
        )
        .await?;
        ensure!(topup::locks::expire_once(pool, &RouteSet::default()).await? == 0);
        let deposit = seed::deposit(pool, deposit_id).await?;
        let pump = confirming_pump(pool, vec![transfer_log(&deposit, evm_address(23))])?;
        ensure!(pump.run_once().await? == applied(deposit_id));

        let stored = seed::deposit(pool, deposit_id).await?;
        ensure!(stored.price_source.as_deref() == Some("lock"));
        ensure!(stored.credit_minor == Some(MinorAmount::new(777)));
        let (lock_status, reserved) = quote_state(pool, seed).await?;
        ensure!(lock_status == "consumed" && !reserved);
        ensure!(topup::locks::expire_once(pool, &RouteSet::default()).await? == 0);
        let expired_events: i64 = sql::value(
            pool,
            "SELECT count(*) FROM events WHERE type = 'quote.expired'",
        )
        .await?;
        ensure!(expired_events == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cancelled_lock_payment_is_credited_at_spot() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 18).await?;
        let now = Utc::now();
        let window = now - Duration::minutes(1)..now + Duration::minutes(15);
        open_quote(pool, seed, window).await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET status = 'cancelled', exposure_reserved = false, closed_at = now() \
             WHERE address_id = $1",
            seed.address_id,
        )
        .await?;
        let deposit_id = insert_deposit(pool, seed, 18).await?;
        let deposit = seed::deposit(pool, deposit_id).await?;
        let pump = confirming_pump(pool, vec![transfer_log(&deposit, evm_address(18))])?;
        ensure!(pump.run_once().await? == applied(deposit_id));
        let stored = seed::deposit(pool, deposit_id).await?;
        ensure!(stored.price_source.as_deref() == Some("spot"));
        ensure!(stored.credit_minor == Some(MinorAmount::new(100)));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn step_timeout_is_persisted_as_a_retry() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 7).await?;
        let id = insert_deposit(pool, seed, 10).await?;
        let steps = StepSet::new(
            Box::new(SlowStep),
            Box::new(StaticStep(step_result(StepOutcome::Advance))),
        );
        let pump = test_pump(
            pool,
            steps,
            PumpConfig {
                step_timeout: StdDuration::from_millis(10),
                ..PumpConfig::default()
            },
            u64::MAX,
        )?;
        ensure!(pump.run_once().await? == applied(id));
        let stored = seed::deposit(pool, id).await?;
        ensure!(stored.state == DepositState::Detected && stored.attempt == 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn retry_wait_and_advance_maintain_attempt_and_schedule_contracts() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 4).await?;

        let retry_id = insert_deposit(pool, seed, 4).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET attempt = 2 WHERE id = $1",
            retry_id,
        )
        .await?;
        let before_retry = Utc::now();
        let retry_pump = default_pump(
            pool,
            static_steps(StepOutcome::Retry {
                error: RetryError::Transient,
            }),
        )?;
        retry_pump.run_once().await?;
        let retry = seed::deposit(pool, retry_id).await?;
        ensure!(retry.attempt == 3 && retry.state == DepositState::Detected);
        ensure!(retry.next_attempt_at >= before_retry + Duration::seconds(120));
        ensure!(retry.next_attempt_at <= Utc::now() + Duration::seconds(121));

        let wait_id = insert_deposit(pool, seed, 5).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET attempt = 2 WHERE id = $1",
            wait_id,
        )
        .await?;
        let before_wait = Utc::now();
        let wait_pump = test_pump(
            pool,
            static_steps(PAUSED),
            PumpConfig {
                wait_interval: StdDuration::from_secs(5),
                ..PumpConfig::default()
            },
            0,
        )?;
        wait_pump.run_once().await?;
        let wait = seed::deposit(pool, wait_id).await?;
        ensure!(wait.attempt == 2 && wait.state == DepositState::Detected);
        ensure!(wait.next_attempt_at >= before_wait + Duration::seconds(5));
        ensure!(wait.next_attempt_at <= Utc::now() + Duration::seconds(6));

        let advance_id = insert_deposit(pool, seed, 6).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET attempt = 2 WHERE id = $1",
            advance_id,
        )
        .await?;
        let advance_pump = default_pump(pool, static_steps(StepOutcome::Advance))?;
        advance_pump.run_once().await?;
        let advance = seed::deposit(pool, advance_id).await?;
        ensure!(advance.attempt == 0 && advance.state == DepositState::Confirmed);
        ensure!(advance.next_attempt_at <= Utc::now());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn graceful_shutdown_finishes_in_flight_work_and_claims_nothing_else() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 5).await?;
        let first_id = insert_deposit(pool, seed, 7).await?;
        let second_id = insert_deposit(pool, seed, 8).await?;
        let control = Arc::new(StepControl::default());
        let pump = test_pump(
            pool,
            blocking_steps(Arc::clone(&control), PAUSED),
            PumpConfig {
                wait_interval: StdDuration::from_secs(5),
                idle_poll_interval: StdDuration::from_millis(10),
                ..PumpConfig::default()
            },
            0,
        )?;
        let cancellation = CancellationToken::new();
        let worker_cancellation = cancellation.clone();
        let worker = tokio::spawn(async move {
            pump.run(worker_cancellation).await;
        });
        control.wait_started().await?;
        cancellation.cancel();
        control.release();
        tokio::time::timeout(StdDuration::from_secs(2), worker)
            .await
            .context("pump did not stop")?
            .context("pump task failed")?;

        ensure!(total_transition_count(pool).await? == 1);
        let claimed = control.claimed_ids();
        ensure!(claimed.len() == 1);
        let claimed_id = claimed[0];
        ensure!(claimed_id == first_id || claimed_id == second_id);
        let untouched_id = if claimed_id == first_id {
            second_id
        } else {
            first_id
        };
        let untouched = seed::deposit(pool, untouched_id).await?;
        ensure!(untouched.lease_token.is_none());
        ensure!(transition_count(pool, untouched_id).await? == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn age_alert_uses_the_route_threshold_of_the_current_state() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool, 6).await?;
        let id = insert_deposit(pool, seed, 9).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET created_at = now() - interval '2 hours' WHERE id = $1",
            id,
        )
        .await?;
        let yaml = include_str!("../fixtures/phala-cloud-pha.yaml");
        let mut route: RouteFile = serde_saphyr::from_str(yaml)?;
        route.alerts.stuck_after_s.detected = 1;
        route.alerts.stuck_after_s.confirmed = 3 * 60 * 60;
        let config = AgeAlertConfig::from_routes(&[route])?;
        let alerter = AgeAlerter::new(pool.clone(), config, StdDuration::from_secs(60));
        ensure!(alerter.scan_once().await? == 1);

        sql::execute_for(
            pool,
            "UPDATE deposits SET state = 'confirmed' WHERE id = $1",
            id,
        )
        .await?;
        ensure!(alerter.scan_once().await? == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn frozen_chain_allows_pump_waits_and_retries_but_refuses_advances() -> Result<()> {
    for outcome in [
        PAUSED,
        StepOutcome::Retry {
            error: RetryError::InvariantViolation,
        },
        StepOutcome::Advance,
    ] {
        with_database(async |d| {
            let pool = &d.app_pool;
            let seed = seed_account(pool, 79).await?;
            let id = insert_deposit(pool, seed, 79).await?;
            let control = Arc::new(StepControl::default());
            let pump = Pump::new(
                pool.clone(),
                Arc::new(RouteSet::default()),
                Arc::new(blocking_steps(control.clone(), outcome)),
                PumpConfig::default(),
            )?;
            let freeze = async {
                control.wait_started().await?;
                db::chain_reads::freeze(pool, 1, "lock-order-test").await?;
                control.release();
                Ok::<_, anyhow::Error>(())
            };
            let (result, frozen) = tokio::join!(pump.run_once(), freeze);
            frozen?;
            if outcome == StepOutcome::Advance {
                ensure!(result.is_err(), "frozen chain admitted an advance");
                ensure!(transition_count(pool, id).await? == 0);
            } else {
                ensure!(result? == applied(id));
                let leased: bool = sql::value_for(
                    pool,
                    "SELECT lease_token IS NOT NULL FROM deposits WHERE id=$1",
                    id,
                )
                .await?;
                ensure!(!leased, "frozen wait/retry retained the lease");
            }
            ensure!(seed::deposit(pool, id).await?.state == DepositState::Detected);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

// The only contending connections are the pump and coverage transactions. Coverage also
// observes pg_locks on its own connection, so the interleaving needs no timing sleeps.
#[tokio::test]
async fn pump_and_coverage_take_chain_lock_before_deposit_rows() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let seed = seed_account(pool, 80).await?;
        let id = insert_deposit(pool, seed, 80).await?;
        let pump_pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&d.app_url)
            .await?;
        let pump_pid: i32 = sql::value(&pump_pool, "SELECT pg_backend_pid()").await?;
        let control = Arc::new(StepControl::default());
        let pump = Pump::new(
            pump_pool.clone(),
            Arc::new(RouteSet::default()),
            Arc::new(StepSet::new(
                Box::new(BlockingStep {
                    control: control.clone(),
                    outcome: PAUSED,
                }),
                Box::new(StaticStep(step_result(StepOutcome::Advance))),
            )),
            PumpConfig::default(),
        )?;
        let result = tokio::time::timeout(StdDuration::from_secs(30), async {
            let pumped = async {
                pump.run_once()
                    .await
                    .map_err(|error| anyhow::anyhow!("pump persistence failed: {error:?}"))
            };
            let coverage = async {
                control.wait_started().await?;
                let mut tx = pool.begin().await?;
                db::rpc::guard_in(&mut tx, 1).await?;
                control.release();
                loop {
                    let waiting: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE pid=$1 AND \
                            locktype='advisory' AND NOT granted)",
                    )
                    .bind(pump_pid)
                    .fetch_one(&mut *tx)
                    .await?;
                    if waiting {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                // Old pump order already holds this row while waiting for our chain lock:
                // this query closes the cycle and PostgreSQL reports SQLSTATE 40P01.
                sqlx::query("SELECT id FROM deposits WHERE id=$1 FOR UPDATE")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| anyhow::anyhow!("coverage deposit lock failed: {error:?}"))?;
                tx.commit().await?;
                Ok::<_, anyhow::Error>(())
            };
            let (pumped, covered) = tokio::join!(pumped, coverage);
            covered.context("coverage lock order (old order deadlocks with 40P01)")?;
            ensure!(pumped? == applied(id));
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("pump/coverage lock order timed out")?;
        pump_pool.close().await;
        result
    })
    .await
}

#[derive(Clone)]
struct StaticStep(StepResult);

#[async_trait]
impl Step for StaticStep {
    async fn run(&self, _deposit: &db::Deposit) -> StepResult {
        self.0.clone()
    }
}

struct SlowStep;

#[async_trait]
impl Step for SlowStep {
    async fn run(&self, _deposit: &db::Deposit) -> StepResult {
        tokio::time::sleep(StdDuration::from_secs(5)).await;
        step_result(StepOutcome::Advance)
    }
}

struct StepControl {
    started: Semaphore,
    release: Semaphore,
    claimed: Mutex<Vec<Uuid>>,
}

impl Default for StepControl {
    fn default() -> Self {
        Self {
            started: Semaphore::new(0),
            release: Semaphore::new(0),
            claimed: Mutex::new(Vec::new()),
        }
    }
}

impl StepControl {
    async fn wait_started(&self) -> Result<()> {
        self.started
            .acquire()
            .await
            .context("started semaphore closed")?
            .forget();
        Ok(())
    }

    fn release(&self) {
        self.release.add_permits(1);
    }

    fn claimed_ids(&self) -> Vec<Uuid> {
        self.claimed.lock().expect("claimed lock poisoned").clone()
    }
}

struct BlockingStep {
    control: Arc<StepControl>,
    outcome: StepOutcome,
}

#[async_trait]
impl Step for BlockingStep {
    async fn run(&self, deposit: &db::Deposit) -> StepResult {
        self.control
            .claimed
            .lock()
            .expect("claimed lock poisoned")
            .push(deposit.id);
        self.control.started.add_permits(1);
        if let Ok(permit) = self.control.release.acquire().await {
            permit.forget();
        }
        step_result(self.outcome)
    }
}

struct FixedJitter(u64);

impl JitterSource for FixedJitter {
    fn next_u64(&self) -> u64 {
        self.0
    }
}

fn static_steps(outcome: StepOutcome) -> StepSet {
    result_steps(step_result(outcome))
}

fn result_steps(result: StepResult) -> StepSet {
    StepSet::new(
        Box::new(StaticStep(result.clone())),
        Box::new(StaticStep(result)),
    )
}

fn step_result(outcome: StepOutcome) -> StepResult {
    StepResult::new(outcome, json!({"source": "test"}))
}

fn blocking_steps(control: Arc<StepControl>, outcome: StepOutcome) -> StepSet {
    StepSet::new(
        Box::new(BlockingStep { control, outcome }),
        Box::new(StaticStep(step_result(outcome))),
    )
}

fn test_pump(pool: &PgPool, steps: StepSet, config: PumpConfig, jitter: u64) -> Result<Pump> {
    Pump::with_jitter(
        pool.clone(),
        Arc::default(),
        Arc::new(steps),
        config,
        Arc::new(FixedJitter(jitter)),
    )
    .map_err(Into::into)
}

#[derive(Clone)]
struct ConfirmChain {
    logs: Arc<Vec<TransferLog>>,
}

impl ChainReader for ConfirmChain {
    async fn header(&self, _number: u64) -> Result<(B256, DateTime<Utc>), ChainError> {
        Ok((B256::ZERO, DateTime::UNIX_EPOCH))
    }

    async fn factory_logs(
        &self,
        _factory: Address,
        _forwarders: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<topup_adapters::chain::evm::FactoryLog>, ChainError> {
        panic!("the confirm step never reads factory events")
    }

    async fn finalized_head(&self) -> Result<FinalizedHead, ChainError> {
        Ok(FinalizedHead {
            number: u64::MAX,
            time: DateTime::UNIX_EPOCH,
        })
    }

    async fn transfer_logs_to(
        &self,
        _addresses: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<TransferLog>, ChainError> {
        panic!("confirm must locate transfers by receipt identity")
    }

    async fn confirmation_heads(
        &self,
        _confirmations: Confirmations,
    ) -> Result<ChainHeads, ChainError> {
        let finalized = self.finalized_head().await?.number;
        Ok(ChainHeads {
            latest: Some(finalized),
            safe: Some(finalized),
            finalized,
        })
    }

    async fn receipt_transfer(
        &self,
        tx_hash: B256,
        receipt_log_index: u64,
    ) -> Result<ReceiptLookup, ChainError> {
        Ok(self
            .logs
            .iter()
            .find(|log| log.tx_hash == tx_hash && log.receipt_log_index == receipt_log_index)
            .cloned()
            .map_or(ReceiptLookup::Missing, |log| ReceiptLookup::Included {
                block_number: log.block_number,
                block_hash: log.block_hash,
                block_time: log.block_time,
                status: true,
                tx_from: log.tx_from,
                tx_nonce: log.tx_nonce,
                transfer: Some(Box::new(log)),
            }))
    }

    async fn nonce_at(&self, _account: Address, _block: u64) -> Result<u64, ChainError> {
        panic!("the confirm step never reads nonces")
    }
}

struct FixedPrice(Observation);

struct RacingConfirm {
    confirm: ConfirmStep,
    ready: Barrier,
}

#[async_trait]
impl Step for RacingConfirm {
    async fn run(&self, deposit: &db::Deposit) -> StepResult {
        let result = self.confirm.run(deposit).await;
        // Both candidates must finish valuation before either pump can persist consumption.
        self.ready.wait().await;
        result
    }
}

#[async_trait]
impl PriceSource for FixedPrice {
    async fn observe(&self) -> Result<Observation, PriceError> {
        Ok(self.0.clone())
    }
}

/// The outcome of a step that leaves the deposit where it is.
const PAUSED: StepOutcome = StepOutcome::Wait {
    reason: WaitReason::Paused,
};

fn applied(deposit_id: Uuid) -> RunOnceResult {
    RunOnceResult::Applied { deposit_id }
}

fn default_pump(pool: &PgPool, steps: StepSet) -> Result<Pump> {
    test_pump(pool, steps, PumpConfig::default(), 0)
}

/// A pump whose confirm step finds `logs` on the chain and prices them at $0.10 a token.
fn confirming_pump(pool: &PgPool, logs: Vec<TransferLog>) -> Result<Pump> {
    default_pump(pool, confirm_steps(pool, logs))
}

/// The watcher of a chain that holds `logs`, which hands final deposits to `pump`.
fn finality_watch(pool: &PgPool, logs: Vec<TransferLog>, pump: Pump) -> FinalityWatch {
    let chain = ConfirmChain {
        logs: Arc::new(logs),
    };
    FinalityWatch::single(pool.clone(), Arc::default(), 1, chain.clone(), chain)
        .with_pump(Arc::new(pump))
}

fn confirm_steps(pool: &PgPool, logs: Vec<TransferLog>) -> StepSet {
    static_steps(PAUSED).with_detected(Box::new(confirm_step(pool, logs)))
}

fn confirm_step(pool: &PgPool, logs: Vec<TransferLog>) -> ConfirmStep {
    let chain = ConfirmChain {
        logs: Arc::new(logs),
    };
    let observed_at = UnixSeconds::new(
        u64::try_from(Utc::now().timestamp()).expect("current timestamp must be non-negative"),
    );
    let price = |source: &str, value| {
        Arc::new(FixedPrice(Observation {
            source: SourceId::new(source),
            price: ScaledPrice::new(value, PRICE_SCALE).expect("test price"),
            observed_at,
        })) as Arc<dyn PriceSource>
    };
    ConfirmStep::single(
        pool.clone(),
        confirmation_route(),
        chain.clone(),
        chain,
        price("primary", 10_000_000),
        Some(price("check", 10_000_000)),
        Some(price("fx", 100_000_000)),
    )
}

fn confirmation_route() -> RouteFile {
    let mut route = routes::pha();
    route.asset.contract = evm_address(200);
    route.asset.decimals = 2;
    route.asset.quote_amount_decimals = 2;
    route.merchant.min_amount = topup_core::route::Bounded::at(1);
    route
}

fn transfer_log(deposit: &db::Deposit, recipient: Address) -> TransferLog {
    TransferLog {
        tx_hash: deposit.tx_hash,
        log_index: deposit.log_index,
        receipt_log_index: deposit.log_index,
        tx_from: alloy_primitives::Address::ZERO,
        tx_nonce: 0,
        block_number: deposit.block_number,
        block_hash: deposit.block_hash,
        block_time: deposit.block_time,
        token: deposit.asset_contract,
        from: deposit.from_address,
        to: recipient,
        amount: deposit.amount_atomic,
    }
}

#[derive(Clone, Copy)]
struct Seed {
    account_id: Uuid,
    address_id: Uuid,
}

async fn seed_account(pool: &PgPool, number: u8) -> Result<Seed> {
    let (account, customer) = seed::create_account_and_customer(
        pool,
        &NewAccount::named(&format!("product-{number}"))
            .with_webhook(&format!("https://product-{number}.test/webhooks")),
        &format!("workspace-{number}"),
    )
    .await?;
    seed::accept_assets(pool, account.id, true, 1, &["pha"]).await?;
    let address = NewAddress {
        salt: b256(number),
        address: evm_address(number),
        ..NewAddress::of(customer.id, 0)
    };
    seed::insert_address(pool, &address).await?;
    Ok(Seed {
        account_id: account.id,
        address_id: address.id,
    })
}

/// Opens the address's quote: 1,000 units at $0.09 for $7.77, payable during `window`.
async fn open_quote(pool: &PgPool, seed: Seed, window: Range<DateTime<Utc>>) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE quotes
        SET route = 'phala-cloud-ethereum-pha-usd', amount_atomic = 1000,
            price_scaled = 9000000, credit_minor = 777, window_start = $2, expires_at = $3,
            status = 'open', exposure_reserved = true, closed_at = NULL
        WHERE id = (SELECT quote_id FROM addresses WHERE id = $1)
        "#,
    )
    .bind(seed.address_id)
    .bind(window.start)
    .bind(window.end)
    .execute(pool)
    .await?;
    Ok(())
}

/// The status of the address's quote and whether it still reserves exposure.
#[track_caller]
fn quote_state(
    pool: &PgPool,
    seed: Seed,
) -> impl Future<Output = Result<(String, bool)>> + use<'_> {
    sql::row_for(
        pool,
        "SELECT status, exposure_reserved FROM quotes \
         WHERE id = (SELECT quote_id FROM addresses WHERE id = $1)",
        seed.address_id,
    )
}

async fn insert_deposit(pool: &PgPool, seed: Seed, number: u8) -> Result<Uuid> {
    let deposit = NewDeposit {
        tx_hash: b256(number),
        is_final: false,
        block_number: 100 + u64::from(number),
        block_hash: b256(number.wrapping_add(1)),
        asset_contract: evm_address(200),
        from_address: evm_address(number.wrapping_add(100)),
        tx_from: Address::ZERO,
        next_attempt_at: Utc::now() - Duration::seconds(1),
        ..seed::new_deposit(seed.address_id, 1)
    };
    let id = seed::insert_deposit(pool, &deposit).await?;
    Ok(id)
}

async fn transition_count(pool: &PgPool, deposit_id: Uuid) -> Result<i64> {
    Ok(
        sqlx::query("SELECT count(*) FROM transitions WHERE deposit_id = $1")
            .bind(deposit_id)
            .fetch_one(pool)
            .await?
            .try_get(0)?,
    )
}

async fn total_transition_count(pool: &PgPool) -> Result<i64> {
    Ok(sqlx::query("SELECT count(*) FROM transitions")
        .fetch_one(pool)
        .await?
        .try_get(0)?)
}

fn evm_address(byte: u8) -> Address {
    Address::from([byte; 20])
}

fn b256(byte: u8) -> B256 {
    B256::from([byte; 32])
}

#[tokio::test]
async fn canonical_time_selects_the_quote_and_overlap_refuses_credit() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        for (number, canonical_inside) in [(70, true), (71, false)] {
            let seed = seed_account(pool, number).await?;
            let id = insert_deposit(pool, seed, number).await?;
            let start =
                DateTime::from_timestamp(Utc::now().timestamp() - 10, 0).context("start")?;
            open_quote(pool, seed, start..start + Duration::hours(1)).await?;
            let provisional = start + Duration::seconds(if canonical_inside { -1 } else { 1 });
            sqlx::query("UPDATE deposits SET block_time=$2 WHERE id=$1")
                .bind(id)
                .bind(provisional)
                .execute(pool)
                .await?;
            let deposit = seed::deposit(pool, id).await?;
            let mut canonical = transfer_log(&deposit, evm_address(number));
            canonical.block_time = start + Duration::seconds(if canonical_inside { 1 } else { -1 });
            // The watcher establishes corrected canonical evidence before confirmation,
            // as it does for a transfer re-included at a different timestamp.
            let now =
                DateTime::from_timestamp_micros(Utc::now().timestamp_micros()).context("clock")?;
            sqlx::query(
                "UPDATE deposits SET first_unresolved_at=$2-interval '7 hours',\
                 finality_due_at=$2-interval '7 hours',finality_check_at=$2,next_attempt_at=$2 \
                 WHERE id=$1",
            )
            .bind(id)
            .bind(now)
            .execute(pool)
            .await?;
            seed::checkpoint(pool, 1, 500, now).await?;
            let pump = confirming_pump(pool, vec![canonical.clone()])?;
            let watch = finality_watch(pool, vec![canonical], pump);
            ensure!(watch.watch_once_at(1, now).await?.watched == 1);
            let stored = seed::deposit(pool, id).await?;
            let source = if canonical_inside { "lock" } else { "spot" };
            ensure!(stored.price_source.as_deref() == Some(source));
        }
        let seed = seed_account(pool, 72).await?;
        let id = insert_deposit(pool, seed, 72).await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET status='open',closed_at=NULL,expires_at=now()+interval '1 hour' \
             WHERE address_id=$1",
            seed.address_id,
        )
        .await?;
        sqlx::query(
            "INSERT INTO quotes(id,account_id,livemode,customer_id,route,route_version,\
             amount_atomic,price_scaled,credit_minor,window_start,expires_at,address_id,\
             settings_revision_id,terms) \
             SELECT $2,account_id,livemode,customer_id,route,route_version,amount_atomic,\
             price_scaled,credit_minor,window_start,expires_at,address_id,settings_revision_id,\
             terms FROM quotes WHERE address_id=$1",
        )
        .bind(seed.address_id)
        .bind(Uuid::new_v4())
        .execute(&database.owner_pool)
        .await?;
        let deposit = seed::deposit(pool, id).await?;
        let pump = confirming_pump(pool, vec![transfer_log(&deposit, evm_address(72))])?;
        pump.run_once().await?;
        let stored = seed::deposit(pool, id).await?;
        ensure!(stored.state == DepositState::Detected && stored.price_source.is_none());
        let evidence: serde_json::Value = sql::value_for(
            pool,
            "SELECT evidence FROM transitions WHERE deposit_id=$1 ORDER BY created_at DESC LIMIT 1",
            id,
        )
        .await?;
        ensure!(evidence["error"] == "overlapping_quote_windows");
        Ok(())
    })
    .await
}
