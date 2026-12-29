//! PostgreSQL integration coverage for the C5 screen step.

use crate::support::atomic;
use crate::support::routes;
use crate::support::sql;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use alloy_primitives::Address;
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use chrono::{Duration, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use topup::db::{self, NewDeposit};
use topup::pump::{Pump, PumpConfig, RunOnceResult, Step, StepResult, StepSet};
use topup::steps::screen::{ScreenRoute, ScreenStep};
use topup_adapters::risk::SanctionsSource;
use topup_core::deposit::{DepositState, RejectReason, StepOutcome, WaitReason};
use topup_core::identity::{credited_event_id, event_id};
use topup_core::route::{Bounded, RouteFile};
use topup_core::screening::{SanctionsResult, SanctionsVerdict};
use uuid::Uuid;

use crate::support::fakes::Sanctions;
use crate::support::seed::{self, NewAccount, NewAddress};
use crate::support::with_database;

/// A pump whose confirmed deposits go through `step` and whose other steps wait.
fn confirming_pump(pool: &PgPool, step: impl Step + 'static) -> Result<Pump> {
    Ok(Pump::new(
        pool.clone(),
        Arc::default(),
        Arc::new(wait_steps().with_confirmed(Box::new(step))),
        PumpConfig::default(),
    )?)
}

struct MockSanctionsSource {
    sanctioned: Address,
}

#[async_trait]
impl SanctionsSource for MockSanctionsSource {
    async fn sanctions(&self, address: Address, _block_number: u64) -> SanctionsResult {
        let answer = if address == self.sanctioned {
            SanctionsVerdict::Sanctioned
        } else {
            SanctionsVerdict::Clear
        };
        topup_core::screening::SanctionsResult::new(answer)
    }
}

#[tokio::test]
async fn postgres_pump_persists_screening_transitions_pauses_and_outbox() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool).await?;
        let block_number = 123;
        let sanctioned = Address::repeat_byte(0x22);
        let clear_id =
            insert_confirmed(pool, seed, 1, Address::repeat_byte(0x11), block_number).await?;
        let sanctioned_id = insert_confirmed(pool, seed, 2, sanctioned, block_number).await?;
        let step = mock_screen_step(pool, sanctioned)?;
        let clear = seed::deposit(pool, clear_id).await?;

        set_route_pauses(pool, &["settlement"]).await?;
        let route_wait = step.run(&clear).await;
        ensure!(
            route_wait.outcome
                == StepOutcome::Wait {
                    reason: WaitReason::Paused,
                }
        );
        ensure!(route_wait.evidence["pause_scopes"]["customer"] == serde_json::json!([]));
        ensure!(route_wait.evidence["pause_scopes"]["account"] == serde_json::json!([]));
        ensure!(route_wait.evidence["pause_scopes"]["route"] == serde_json::json!(["settlement"]));

        set_route_pauses(pool, &[]).await?;
        let resumed = step.run(&clear).await;
        ensure!(resumed.outcome == StepOutcome::Advance);

        set_route_pauses(pool, &["refunds"]).await?;
        let unrelated_pause = step.run(&clear).await;
        ensure!(unrelated_pause.outcome == StepOutcome::Advance);
        ensure!(
            unrelated_pause.evidence["pause_scopes"]["route"] == serde_json::json!(["refunds"])
        );
        set_route_pauses(pool, &[]).await?;

        let pump = confirming_pump(pool, step)?;
        let mut applied = Vec::new();
        for _ in 0..2 {
            let RunOnceResult::Applied { deposit_id } = pump.run_once().await? else {
                anyhow::bail!("screen pump did not apply a due deposit");
            };
            applied.push(deposit_id);
        }
        applied.sort_unstable();
        let mut expected = vec![clear_id, sanctioned_id];
        expected.sort_unstable();
        ensure!(applied == expected);

        let clear = seed::deposit(pool, clear_id).await?;
        ensure!(clear.state == DepositState::Credited);
        let rejected = seed::deposit(pool, sanctioned_id).await?;
        ensure!(rejected.state == DepositState::Rejected);
        ensure!(rejected.reason == Some(RejectReason::Sanctioned));

        let clear_evidence = transition_evidence(pool, clear_id).await?;
        ensure!(clear_evidence["sanctions"] == "clear");
        ensure!(clear_evidence.get("block_number").is_none());
        ensure!(clear_evidence["pause_scopes"]["route"] == serde_json::json!([]));
        let rejected_evidence = transition_evidence(pool, sanctioned_id).await?;
        ensure!(rejected_evidence["sanctions"] == "sanctioned");
        ensure!(rejected_evidence.get("oracle").is_none());

        // Each event names its account, mode, and deposit; its data, the deposit's API
        // representation, is rendered in the transaction that records the transition.
        for (deposit, event_type, id) in [
            (
                sanctioned_id,
                "deposit.rejected",
                event_id("deposit.rejected", sanctioned_id),
            ),
            (clear_id, "deposit.credited", credited_event_id(clear_id)),
        ] {
            let event = sqlx::query(
                "SELECT id, type AS event_type, account_id, livemode, object_type, \
                     data AS payload FROM events WHERE object_id = $1",
            )
            .bind(deposit)
            .fetch_one(pool)
            .await?;
            ensure!(event.try_get::<Uuid, _>("id")? == id);
            ensure!(event.try_get::<String, _>("event_type")? == event_type);
            ensure!(event.try_get::<Uuid, _>("account_id")? == seed.account_id);
            ensure!(event.try_get::<bool, _>("livemode")?);
            ensure!(
                event
                    .try_get::<Option<String>, _>("object_type")?
                    .as_deref()
                    == Some("deposit")
            );
            // The deposit as the transition left it, rendered with it.
            let payload = event.try_get::<Value, _>("payload")?;
            let status = if event_type == "deposit.rejected" {
                "rejected"
            } else {
                "credited"
            };
            ensure!(payload["object"]["status"] == status, "{payload}");
            ensure!(payload["object"]["object"] == "deposit", "{payload}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn credit_past_the_unfinalized_cap_waits_for_finality() -> Result<()> {
    with_database(async |context| {
        let pool = &context.app_pool;
        let seed = seed_account(pool).await?;
        // Each deposit credits 37 cents; the account takes 50 before finality.
        sql::execute_for(
            pool,
            "UPDATE accounts SET max_unfinalized_credit = 50 WHERE id = $1",
            seed.account_id,
        )
        .await?;
        let first = insert_confirmed(pool, seed, 1, Address::repeat_byte(0x11), 123).await?;
        let second = insert_confirmed(pool, seed, 2, Address::repeat_byte(0x12), 123).await?;
        sql::execute(pool, "UPDATE deposits SET final_at = NULL").await?;
        let step = mock_screen_step(pool, Address::repeat_byte(0x22))?;
        let state =
            |id| async move { Ok::<_, anyhow::Error>(seed::deposit(pool, id).await?.state) };

        let pump = confirming_pump(pool, step)?;

        // While crediting of the addresses' treasury is paused, deposits stay pending and
        // take none of the cap.
        let (livemode, treasury): (bool, String) = sql::row_for(
            pool,
            "SELECT livemode, treasury FROM addresses WHERE id = $1",
            seed.address_id,
        )
        .await?;
        seed::set_treasury(pool, seed.account_id, livemode, 31_337, treasury.parse()?).await?;
        let set_paused = |paused: &'static str| async move {
            sqlx::query(
                "UPDATE treasuries SET crediting_paused_by = $2::text[] \
                     WHERE account_id = $1 AND replaced_at IS NULL",
            )
            .bind(seed.account_id)
            .bind(paused)
            .execute(pool)
            .await?;
            sql::execute(
                pool,
                "UPDATE deposits SET next_attempt_at = now() - interval '1 hour'",
            )
            .await?;
            anyhow::Ok(())
        };
        set_paused("{merchant}").await?;
        for _ in 0..2 {
            ensure!(matches!(
                pump.run_once().await?,
                RunOnceResult::Applied { .. }
            ));
        }
        ensure!(state(first).await? == DepositState::Confirmed);
        ensure!(state(second).await? == DepositState::Confirmed);
        let exposure = db::unfinalized_credit(pool, seed.account_id, livemode, Uuid::nil()).await?;
        ensure!(exposure.credited == 0 && exposure.cap == 50, "{exposure:?}");
        set_paused("{}").await?;

        // Resumed, the first fits under the cap and is credited before finality.
        ensure!(pump.run_once().await? == RunOnceResult::Applied { deposit_id: first });
        ensure!(state(first).await? == DepositState::Credited);

        // The second would take the unfinalized credit to 74: it waits, still confirmed.
        let step = mock_screen_step(pool, Address::repeat_byte(0x22))?;
        let capped = step.run(&seed::deposit(pool, second).await?).await;
        ensure!(
            capped.outcome
                == StepOutcome::Wait {
                    reason: WaitReason::UnfinalizedCreditCap,
                }
        );
        ensure!(capped.evidence["unfinalized_credit_minor"] == 37);
        ensure!(capped.evidence["max_unfinalized_credit"] == 50);

        // A step that checked the cap before a concurrent credit still cannot pass it: the
        // commit re-checks under the account's lock and the deposit waits instead.
        let racing = confirming_pump(pool, AlwaysCredit)?;
        ensure!(racing.run_once().await? == RunOnceResult::Applied { deposit_id: second });
        ensure!(state(second).await? == DepositState::Confirmed);
        let evidence: Value = sql::value_for(
            pool,
            "SELECT evidence FROM transitions WHERE deposit_id = $1 ORDER BY created_at DESC \
                 LIMIT 1",
            second,
        )
        .await?;
        ensure!(evidence["reason"] == "unfinalized_credit_cap", "{evidence}");
        let due: bool = sql::value_for(
            pool,
            "SELECT next_attempt_at > now() + interval '30 seconds' FROM deposits \
                 WHERE id = $1",
            second,
        )
        .await?;
        ensure!(due, "a capped deposit is retried after the wait interval");
        ensure!(
            sql::value_for::<i64, _>(
                pool,
                "SELECT count(*) FROM events WHERE type = 'deposit.credited' \
                     AND object_id = $1",
                second
            )
            .await?
                == 0
        );

        // Once final it is credited whatever the unfinalized credit.
        sql::execute_for(
            pool,
            "UPDATE deposits SET final_at = now(), next_attempt_at = now() - interval '1 hour' \
                 WHERE id = $1",
            second,
        )
        .await?;
        ensure!(pump.run_once().await? == RunOnceResult::Applied { deposit_id: second });
        ensure!(state(second).await? == DepositState::Credited);
        Ok(())
    })
    .await
}

/// Credits every confirmed deposit without checking the cap, as a step that checked it before a
/// concurrent credit committed.
struct AlwaysCredit;

#[async_trait]
impl Step for AlwaysCredit {
    async fn run(&self, _deposit: &db::Deposit) -> StepResult {
        StepResult::new(
            StepOutcome::Advance,
            serde_json::json!({"outcome": "advance"}),
        )
    }
}

fn mock_screen_step(pool: &PgPool, sanctioned: Address) -> Result<ScreenStep> {
    Ok(ScreenStep::new(
        pool.clone(),
        [ScreenRoute::new(
            screen_route("screen", Address::repeat_byte(9)),
            Arc::new(MockSanctionsSource { sanctioned }),
        )],
    )?)
}

/// Version 1 of route `name` on the Anvil chain, whose deposits are bounded to 10 to 20 base units
/// on the operator's defaults, screened by `oracle`.
fn screen_route(name: &str, oracle: Address) -> RouteFile {
    let mut route = routes::pha();
    route.route = name.to_owned();
    route.version = 1;
    route.chain.chain_id = 31_337;
    route.asset.contract = Address::repeat_byte(0x55);
    route.screening.sanctions_oracle = Some(oracle);
    route.merchant.min_deposit_atomic = Bounded::at(atomic(10));
    route.merchant.max_deposit_atomic = Bounded::at(atomic(20));
    route.merchant.min_refund_atomic = Bounded::at(atomic(10));
    route
}

#[derive(Clone, Copy)]
struct Seed {
    account_id: Uuid,
    address_id: Uuid,
}

async fn seed_account(pool: &PgPool) -> Result<Seed> {
    let (account, customer) = seed::create_account_and_customer(
        pool,
        &NewAccount::named("product-c5").with_webhook("https://product.test/webhooks"),
        "workspace-c5",
    )
    .await?;
    let address = NewAddress {
        chain_id: 31_337,
        route: "screen".to_owned(),
        address: Address::repeat_byte(0x44),
        ..NewAddress::of(customer.id, 0x33)
    };
    seed::insert_address(pool, &address).await?;
    let oracle = Address::repeat_byte(9);
    seed::accept_routes(
        pool,
        account.id,
        true,
        &[
            &screen_route("screen", oracle),
            &screen_route("down", oracle),
        ],
    )
    .await?;
    Ok(Seed {
        account_id: account.id,
        address_id: address.id,
    })
}

async fn insert_confirmed(
    pool: &PgPool,
    seed: Seed,
    number: u8,
    from_address: Address,
    block_number: u64,
) -> Result<Uuid> {
    let deposit = NewDeposit {
        chain_id: 31_337,
        block_number,
        route: Some("screen".to_owned()),
        asset_contract: Address::repeat_byte(0x55),
        from_address,
        amount_atomic: atomic(15),
        state: DepositState::Confirmed,
        next_attempt_at: Utc::now() - Duration::seconds(1),
        ..seed::new_deposit(seed.address_id, number)
    };
    let id = seed::insert_deposit(pool, &deposit).await?;
    // The confirm step stores the valuation the credit carries.
    sql::execute_for(
        pool,
        r#"
        UPDATE deposits
        SET valuation_at = '2026-09-28T00:00:00Z', price_scaled = 250000000,
            price_source = 'spot', credit_minor = 37
        WHERE id = $1
        "#,
        id,
    )
    .await?;
    Ok(id)
}

async fn set_route_pauses(pool: &PgPool, scopes: &[&str]) -> Result<()> {
    let scopes = scopes.iter().map(ToString::to_string).collect::<Vec<_>>();
    sql::execute_for(
        pool,
        r#"
        INSERT INTO route_pauses (route, paused_scopes)
        VALUES ('screen', $1)
        ON CONFLICT (route) DO UPDATE SET paused_scopes = EXCLUDED.paused_scopes
        "#,
        scopes,
    )
    .await?;
    Ok(())
}

async fn transition_evidence(pool: &PgPool, deposit_id: Uuid) -> Result<Value> {
    Ok(sqlx::query(
        "SELECT evidence FROM transitions WHERE deposit_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(deposit_id)
    .fetch_one(pool)
    .await?
    .try_get("evidence")?)
}

/// Leaves every deposit waiting so only the step under test advances state.
struct WaitStep;

#[async_trait]
impl Step for WaitStep {
    async fn run(&self, _deposit: &db::Deposit) -> StepResult {
        StepResult::new(
            StepOutcome::Wait {
                reason: WaitReason::Paused,
            },
            serde_json::json!({"outcome": "wait"}),
        )
    }
}

fn wait_steps() -> StepSet {
    StepSet::new(Box::new(WaitStep), Box::new(WaitStep))
}

#[tokio::test]
#[tracing_test::traced_test]
async fn only_clear_credits_and_inconclusive_screening_holds_retries_and_alerts() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let seed = seed_account(pool).await?;
        let route = screen_route("screen", Address::repeat_byte(9));
        let alerter = topup::pump::AgeAlerter::new(
            pool.clone(),
            topup::pump::AgeAlertConfig::from_routes(std::slice::from_ref(&route))?,
            StdDuration::from_secs(1),
        );
        let mut number = 0;
        let mut held = None;
        for a in [
            SanctionsVerdict::Clear,
            SanctionsVerdict::Sanctioned,
            SanctionsVerdict::Uncertain,
        ] {
            number += 1;
            let id =
                insert_confirmed(pool, seed, number, Address::repeat_byte(number), 123).await?;
            let step = ScreenStep::new(
                pool.clone(),
                [ScreenRoute::new(route.clone(), Arc::new(Sanctions(a)))],
            )?;
            let pump = confirming_pump(pool, step)?;
            let attempted_at = Utc::now();
            ensure!(pump.run_once().await? == RunOnceResult::Applied { deposit_id: id });
            let deposit = seed::deposit(pool, id).await?;
            let expected = match a {
                SanctionsVerdict::Clear => DepositState::Credited,
                SanctionsVerdict::Sanctioned => DepositState::Rejected,
                _ => DepositState::Confirmed,
            };
            ensure!(deposit.state == expected, "{a:?} -> {:?}", deposit.state);
            let credits: i64 = sql::value_for(
                pool,
                "SELECT count(*) FROM events WHERE object_id=$1 AND type='deposit.credited'",
                id,
            )
            .await?;
            ensure!(credits == i64::from(expected == DepositState::Credited));
            let evidence = transition_evidence(pool, id).await?;
            ensure!(evidence.get("block_hash").is_none());
            if expected == DepositState::Confirmed {
                ensure!(deposit.attempt > 0 && deposit.next_attempt_at >= attempted_at);
                ensure!(evidence["sanctions_hold"] == true);
                ensure!(
                    sql::value_for::<bool, _>(
                        pool,
                        "SELECT sanctions_hit_at IS NULL FROM deposits WHERE id=$1",
                        id
                    )
                    .await?
                );
                held = Some(id);
                sql::execute_for(
                    pool,
                    "UPDATE deposits SET next_attempt_at=now()+interval '1 hour' WHERE id=$1",
                    id,
                )
                .await?;
            }
        }
        ensure!(
            alerter.scan_once().await? == 0,
            "fresh sanctions holds must not alert yet"
        );
        let held = held.context("inconclusive case")?;
        let window = i64::try_from(
            route
                .chain
                .confirmations
                .typical_credit_seconds(route.chain.chain_id),
        )?;
        sqlx::query(
            "UPDATE deposits SET created_at=now()-($2::bigint+1)*interval '1 second' WHERE id=$1",
        )
        .bind(held)
        .bind(window)
        .execute(&database.owner_pool)
        .await?;
        ensure!(alerter.scan_once().await? == 1);
        ensure!(logs_contain("TopupSanctionsHold"));
        let step = ScreenStep::new(
            pool.clone(),
            [ScreenRoute::new(
                route,
                Arc::new(Sanctions(SanctionsVerdict::Clear)),
            )],
        )?;
        let pump = confirming_pump(pool, step)?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET next_attempt_at=now()-interval '1 second' WHERE id=$1",
            held,
        )
        .await?;
        ensure!(pump.run_once().await? == RunOnceResult::Applied { deposit_id: held });
        ensure!(seed::deposit(pool, held).await?.state == DepositState::Credited);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn local_list_stale_holds_and_latest_hit_rejects_with_event() -> Result<()> {
    with_database(async |db| {
        let pool = &db.app_pool;
        let seed = seed_account(pool).await?;
        let sender = Address::repeat_byte(0xaa);
        let id = insert_confirmed(pool, seed, 80, sender, 123).await?;
        let snapshot = seed::sanctions_list(pool, &[]).await?;
        sql::execute(
            pool,
            "UPDATE sanctions_list_snapshots SET verified_at = now() - interval '25 hours'",
        )
        .await?;
        let source = Arc::new(topup::sanctions::ListScreener::new(
            pool.clone(),
            StdDuration::from_secs(86400),
        ));
        let step = ScreenStep::new(
            pool.clone(),
            [ScreenRoute::new(
                screen_route("screen", Address::repeat_byte(9)),
                source,
            )],
        )?;
        let pump = confirming_pump(pool, step)?;
        ensure!(pump.run_once().await? == RunOnceResult::Applied { deposit_id: id });
        let held = seed::deposit(pool, id).await?;
        ensure!(held.state == DepositState::Confirmed);
        let evidence = transition_evidence(pool, id).await?;
        ensure!(evidence["sanctions_hold"] == true && evidence["sanctions"] == "uncertain");
        ensure!(evidence["provenance"]["snapshot_id"] == snapshot.to_string());
        // New activation at decision time sanctions a sender whose transfer block is old.
        let newest = seed::sanctions_list(pool, &[sender]).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET next_attempt_at=now() WHERE id=$1",
            id,
        )
        .await?;
        ensure!(pump.run_once().await? == RunOnceResult::Applied { deposit_id: id });
        ensure!(seed::deposit(pool, id).await?.state == DepositState::Rejected);
        ensure!(
            sql::value_for::<i64, _>(
                pool,
                "SELECT count(*) FROM events WHERE object_id=$1 AND type='deposit.rejected'",
                id
            )
            .await?
                == 1
        );
        let evidence = transition_evidence(pool, id).await?;
        ensure!(
            evidence["sanctions"] == "sanctioned"
                && evidence["provenance"]["snapshot_id"] == newest.to_string()
        );
        ensure!(evidence.get("block_number").is_none());
        Ok(())
    })
    .await
}
