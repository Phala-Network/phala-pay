//! Merchant refunds (design D5): request, attach the merchant's transaction, verify at finality.

use crate::support::atomic;
use crate::support::server::{Server, rpc_block};
use crate::support::sql;
use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU32;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use chrono::{Duration, Utc};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use sqlx::{Connection as _, PgPool};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use topup::api::{AppState, ClientReadLimiter};
use topup::db::{Account, NewDeposit};
use topup::deposit_addresses::{self, ChainContracts};
use topup::outbox::{DeliveryConfig, DeliveryWorker};
use topup::refunds::{
    DestinationScreener, DestinationScreening, EvmRefundChainReader, RefundChainReader,
    RefundReadError, RefundReceipt, RefundVerificationConfig, RefundVerificationWorker,
    Verification,
};
use topup_adapters::chain::evm::EvmClient;
use topup_core::deposit::{DepositState, RejectReason};
use topup_core::refund::RefundTransfer;
use topup_core::route::RouteFile;
use uuid::Uuid;

use crate::support;
use crate::support::api::{self, Answer, Api, Merchant};
use crate::support::routes;
use crate::support::seed::{self, FIXTURE_TREASURY, NewAccount, NewAddress};

/// The chain of the accounts in test mode.
const SEPOLIA: u64 = 11_155_111;
const REFUND_DESTINATION: &str = "0x4444444444444444444444444444444444444444";
/// The error code of a refund that a cap on attached transactions refuses.
const CAP: &str = "refund_attachment_limit_exceeded";
const REFUND_TX: &str = "0xdddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
const OTHER_TX: &str = "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const SANCTIONED: &str = "0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a";
/// The account that sends every refund transaction [`refund_rpc`] knows.
const REFUND_SENDER: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";

async fn pending_credited_refund(pool: &PgPool) -> Result<(Seller, Uuid, String, Uuid)> {
    let api = Api::new(refund_state(pool, vec![routes::pha()]));
    let merchant = Seller::on(&api, pool, "phala-cloud").await?;
    let deposit = merchant.deposit(150, DepositState::Credited, None).await?;
    let id = merchant.refund(deposit, "100").await?;
    let refund = refund_id(&id)?;
    Ok((merchant, deposit, id, refund))
}

async fn wait_for_deposit_lock<T>(pool: &PgPool, task: &tokio::task::JoinHandle<T>) -> Result<()> {
    tokio::time::timeout(StdDuration::from_secs(5), async {
        loop {
            ensure!(
                !task.is_finished(),
                "refund verification bypassed the deposit lock"
            );
            let blocked: bool = sql::value(
                pool,
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock' \
                     AND query LIKE 'SELECT deposit.sanctions_hit_at IS NULL%')",
            )
            .await?;
            if blocked {
                return anyhow::Ok(());
            }
            tokio::time::sleep(StdDuration::from_millis(10)).await;
        }
    })
    .await??;
    Ok(())
}

/// Model a prior day's real attachment without waiting or bypassing admission.
async fn age_attachment(pool: &PgPool, id: &str) -> Result<()> {
    let id = refund_id(id)?;
    sql::execute_for(
        pool,
        "UPDATE refunds SET paid_at = now() - interval '25 hours' WHERE id = $1",
        id,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn refund_attachment_daily_cap_is_atomic_across_merchants_and_keeps_reservations()
-> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        let api = Api::new(refund_state(pool, vec![routes::pha()]));
        let barrier = Arc::new(tokio::sync::Barrier::new(5));
        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..4 {
            let merchant = Seller::on(&api, pool, &format!("cap-{index}")).await?;
            let deposit = merchant.rejected_deposit(100).await?;
            let id = merchant.refund(deposit, "100").await?;
            let barrier = barrier.clone();
            tasks.spawn(async move {
                barrier.wait().await;
                let answer = merchant.mark_paid(&id, REFUND_TX).await?;
                ensure!(answer.header("retry-after").is_none());
                anyhow::Ok((merchant, deposit, id, answer))
            });
        }
        barrier.wait().await;
        let mut admitted = None;
        let mut refusals = 0;
        while let Some(task) = tasks.join_next().await {
            let (merchant, deposit, id, answer) = task??;
            if answer.status == StatusCode::OK {
                ensure!(
                    admitted.is_none(),
                    "daily attachment quota was oversubscribed"
                );
                admitted = Some((merchant, id));
            } else {
                answer.refused(StatusCode::UNPROCESSABLE_ENTITY, CAP)?;
                let refund = merchant.get(&id).await?.ok()?;
                ensure!(
                    refund["status"] == "pending" && refund["transaction_hash"].is_null(),
                    "{refund}"
                );
                // The refusal keeps the reservation.
                merchant
                    .request_refund(deposit, REFUND_DESTINATION, "1")
                    .await?
                    .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;
                refusals += 1;
            }
        }
        ensure!(refusals == 3);
        let (merchant, id) = admitted.context("one admission")?;
        let attachment = async || -> Result<(chrono::DateTime<Utc>, i64)> {
            Ok(sql::row(
                pool,
                "SELECT paid_at, (SELECT count(*) FROM audit WHERE action = 'refund.mark_paid') \
                 FROM refunds WHERE tx_hash IS NOT NULL",
            )
            .await?)
        };
        let original = attachment().await?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(
            attachment().await? == original,
            "idempotent retry consumed quota or changed attachment time"
        );
        // Terminal refunds still consume the rolling daily allowance.
        ensure!(verify(pool, payment(FIXTURE_TREASURY, 100, 7)).await? == Verification::Succeeded);
        let deposit = merchant.rejected_deposit(100).await?;
        let next = merchant.refund(deposit, "100").await?;
        merchant
            .mark_paid(&next, OTHER_TX)
            .await?
            .refused(StatusCode::UNPROCESSABLE_ENTITY, CAP)?;
        age_attachment(pool, &id).await?;
        merchant.mark_paid(&next, OTHER_TX).await?.ok()?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn configured_refund_daily_cap_admits_exactly_three_concurrent_attachments() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        let api = Api::new(AppState {
            max_attached_pending_refunds: NonZeroU32::new(5).context("five")?,
            max_refund_attachments_per_day: 3,
            ..refund_state(pool, vec![routes::pha()])
        });
        let barrier = Arc::new(tokio::sync::Barrier::new(6));
        let auth_shed = Arc::new(Notify::new());
        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..5 {
            let merchant = Seller::on(&api, pool, &format!("configured-cap-{index}")).await?;
            let deposit = merchant.rejected_deposit(100).await?;
            let id = merchant.refund(deposit, "100").await?;
            let barrier = barrier.clone();
            let auth_shed = auth_shed.clone();
            tasks.spawn(async move {
                barrier.wait().await;
                let key = format!("admission-contention-{index}");
                for attempt in 0..4 {
                    let path = format!("/v1/refunds/{id}/mark_paid");
                    let body = json!({"transaction_hash": REFUND_TX});
                    let answer = merchant.api.post_keyed(&path, &body, &key).await?;
                    let (status, code) = (answer.status, &answer.body["error"]["code"]);
                    if status == StatusCode::SERVICE_UNAVAILABLE && code == "unavailable" {
                        ensure!(
                            answer.header("idempotent-replayed").is_none() && attempt < 3,
                            "unsaved overload did not recover: {answer:?}"
                        );
                        ensure!(answer.header("retry-after") == Some("1"));
                        auth_shed.notify_one();
                        tokio::time::sleep(StdDuration::from_secs(1)).await;
                        continue;
                    }
                    ensure!(
                        status == StatusCode::OK
                            || (status == StatusCode::UNPROCESSABLE_ENTITY && code == CAP),
                        "{answer:?}"
                    );
                    return anyhow::Ok(status == StatusCode::OK);
                }
                anyhow::bail!("refund attachment exceeded its bounded attempts")
            });
        }
        // Four authentication slots on this eight-connection pool deliberately shed the
        // fifth HTTP request after 250 ms. Prove it happens before idempotency/admission,
        // then recover like the official SDKs, keeping the same key on every attempt.
        let mut lock = database.owner_pool.begin().await?;
        sqlx::query("LOCK TABLE restores IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await?;
        barrier.wait().await;
        tokio::time::timeout(StdDuration::from_secs(5), auth_shed.notified())
            .await
            .context("the saturated authentication gate did not shed a request")?;
        ensure!(
            sql::count(
                &database.owner_pool,
                "SELECT count(*) FROM idempotency_keys WHERE key LIKE 'admission-contention-%'"
            )
            .await?
                == 0,
            "auth overload must not save an idempotency result"
        );
        lock.rollback().await?;
        let mut admitted = 0;
        while let Some(result) = tasks.join_next().await {
            if result?? {
                admitted += 1;
            }
        }
        ensure!(
            admitted == 3,
            "configured daily cap must be atomic across merchants"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refund_attachment_pending_cap_keeps_existing_checks_and_reservations() -> Result<()> {
    for limit in [1_usize, 2] {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            seed::initialize_dual_chain(pool, 1).await?;
            let api = Api::new(AppState {
                max_attached_pending_refunds: NonZeroU32::new(u32::try_from(limit)?)
                    .context("positive cap")?,
                ..refund_state(pool, vec![routes::pha()])
            });
            let mut refunds = Vec::new();
            for index in 0..=limit {
                let merchant = Seller::on(&api, pool, &format!("pending-cap-{index}")).await?;
                let deposit = merchant.rejected_deposit(100).await?;
                let id = merchant.refund(deposit, "100").await?;
                refunds.push((merchant, deposit, id));
            }
            for (merchant, _, id) in &refunds[..limit] {
                merchant.mark_paid(id, REFUND_TX).await?.ok()?;
                age_attachment(pool, id).await?;
            }
            let (merchant, deposit, id) = &refunds[limit];
            merchant
                .mark_paid(&id, OTHER_TX)
                .await?
                .refused(StatusCode::UNPROCESSABLE_ENTITY, CAP)?;
            // The refusal keeps the reservation.
            merchant
                .request_refund(*deposit, REFUND_DESTINATION, "1")
                .await?
                .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;
            // Admission refusal cannot stop existing verification or invalidate idempotent retries.
            for (merchant, _, id) in &refunds[..limit] {
                merchant.mark_paid(id, REFUND_TX).await?.ok()?;
            }
            ensure!(
                test_worker(
                    pool,
                    vec![RefundReceipt::Missing; 2],
                    vec![RefundReceipt::Missing; 2]
                )
                .check_once()
                .await?
                    == Verification::Waiting
            );
            ensure!(
                verify(pool, payment(FIXTURE_TREASURY, 100, 7)).await? == Verification::Succeeded
            );
            merchant.mark_paid(id, OTHER_TX).await?.ok()?;
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn refund_attachment_caps_are_shared_by_live_and_test_modes() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        let live = Seller::open(pool).await?;
        let test_api = Api::new(refund_state(pool, vec![sepolia_route()]));
        let account = seed::create_account(pool, &NewAccount::named("test-cap")).await?;
        let test = Seller::in_mode(&test_api, pool, account, false).await?;
        let deposit = test.rejected_deposit(100).await?;
        let first = test.refund(deposit, "100").await?;
        test.mark_paid(&first, REFUND_TX).await?.ok()?;
        let deposit = live.rejected_deposit(100).await?;
        let second = live.refund(deposit, "100").await?;
        // The daily cap spans the modes.
        live.mark_paid(&second, OTHER_TX)
            .await?
            .refused(StatusCode::UNPROCESSABLE_ENTITY, CAP)?;
        age_attachment(pool, &first).await?;
        live.mark_paid(&second, OTHER_TX).await?.ok()?;
        age_attachment(pool, &second).await?;
        let deposit = live.rejected_deposit(100).await?;
        let third = live.refund(deposit, "100").await?;
        // So does the pending cap.
        live.mark_paid(&third, REFUND_TX)
            .await?
            .refused(StatusCode::UNPROCESSABLE_ENTITY, CAP)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_pending_refund_cannot_be_marked_paid_after_a_sanctions_hit() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        let (merchant, deposit, id, refund) = pending_credited_refund(pool).await?;
        let mut hit = database.owner_pool.begin().await?;
        sqlx::query("UPDATE deposits SET sanctions_hit_at = now() WHERE id = $1")
            .bind(deposit)
            .execute(&mut *hit)
            .await?;
        let request = tokio::spawn(merchant.mark_paid(&id, REFUND_TX));
        wait_for_deposit_lock(&database.owner_pool, &request).await?;
        hit.commit().await?;
        let answer = tokio::time::timeout(StdDuration::from_secs(5), request).await???;
        answer.refused(StatusCode::BAD_REQUEST, "deposit_not_refundable")?;
        let hash: Option<String> =
            sql::value_for(pool, "SELECT tx_hash FROM refunds WHERE id = $1", refund).await?;
        ensure!(hash.is_none());
        ensure!(refund_status(pool, refund).await? == "pending");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_paid_pending_refund_is_not_claimed_after_a_sanctions_hit() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        let (merchant, deposit, id, refund) = pending_credited_refund(pool).await?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        let paying = payment(FIXTURE_TREASURY, 100, 7);
        let worker = test_worker(pool, vec![paying.clone()], vec![paying]);
        let mut hit = database.owner_pool.begin().await?;
        sqlx::query("UPDATE deposits SET sanctions_hit_at = now() WHERE id = $1")
            .bind(deposit)
            .execute(&mut *hit)
            .await?;
        // The claim skips the locked deposit even while the marker is still uncommitted.
        let while_locked =
            tokio::time::timeout(StdDuration::from_secs(5), worker.check_once()).await;
        hit.commit().await?;
        ensure!(while_locked?? == Verification::Idle);
        ensure!(worker.check_once().await? == Verification::Idle);
        ensure!(refund_status(pool, refund).await? == "pending");
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM events WHERE type = 'deposit.refunded'"
            )
            .await?
                == 0
        );
        Ok(())
    })
    .await
}

struct ReceiptGate {
    receipt: RefundReceipt,
    gate: Option<(Arc<Notify>, Arc<Notify>)>,
}

#[async_trait]
impl RefundChainReader for ReceiptGate {
    async fn receipt_block(&self, _: u64, _: B256) -> Result<Option<u64>, RefundReadError> {
        Ok(Some(90))
    }

    async fn receipt(
        &self,
        _chain_id: u64,
        _tx_hash: B256,
        _checkpoint: u64,
    ) -> Result<RefundReceipt, RefundReadError> {
        if let Some((started, resume)) = &self.gate {
            started.notify_one();
            resume.notified().await;
        }
        Ok(self.receipt.clone())
    }
    async fn origin(
        &self,
        _chain_id: u64,
        _tx_hash: B256,
    ) -> Result<Option<(Address, u64)>, RefundReadError> {
        Ok(None)
    }
}

#[tokio::test]
async fn a_sanctions_hit_during_verification_keeps_the_refund_pending() -> Result<()> {
    for valid_payment in [true, false] {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            seed::initialize_dual_chain(pool, 1).await?;
            let (merchant, deposit, id, refund) = pending_credited_refund(pool).await?;
            merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
            let paying = payment(FIXTURE_TREASURY, if valid_payment { 100 } else { 99 }, 7);
            let started = Arc::new(Notify::new());
            let resume = Arc::new(Notify::new());
            let worker = RefundVerificationWorker::new(
                pool.clone(),
                Arc::new(
                    topup::routes::RouteSet::new(vec![routes::pha()])
                        .map_err(anyhow::Error::msg)?,
                ),
                ReceiptGate {
                    receipt: paying.clone(),
                    gate: Some((started.clone(), resume.clone())),
                },
                ReceiptGate {
                    receipt: paying,
                    gate: None,
                },
                RefundVerificationConfig {
                    observe_timeout: StdDuration::from_secs(10),
                    ..Default::default()
                },
                test_heads(100),
            );
            let verifying = tokio::spawn(async move { worker.check_once().await });
            tokio::time::timeout(StdDuration::from_secs(5), started.notified()).await?;
            let mut hit = database.owner_pool.begin().await?;
            sqlx::query("UPDATE deposits SET sanctions_hit_at = now() WHERE id = $1")
                .bind(deposit)
                .execute(&mut *hit)
                .await?;
            resume.notify_one();
            wait_for_deposit_lock(&database.owner_pool, &verifying).await?;
            hit.commit().await?;
            ensure!(
                tokio::time::timeout(StdDuration::from_secs(5), verifying).await???
                    == Verification::Waiting
            );
            ensure!(refund_status(pool, refund).await? == "pending");
            ensure!(
                sql::count(
                    pool,
                    "SELECT count(*) FROM events WHERE type = 'deposit.refunded'"
                )
                .await?
                    == 0
            );
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_missing_bound_route_version_never_uses_the_current_refund_floor() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant
            .deposit(
                100,
                DepositState::Rejected,
                Some(RejectReason::AssetNotAccepted),
            )
            .await?;
        let mut current = routes::pha();
        current.version = 2;
        current.merchant.min_refund_atomic = topup_core::route::Bounded::at(atomic(1));
        let routes =
            topup::routes::RouteSet::new(vec![current.clone()]).map_err(anyhow::Error::msg)?;
        let error = topup::payment_config::refund_floor(
            &mut *pool.acquire().await?,
            &routes,
            deposit,
            &current,
        )
        .await
        .expect_err("a missing bound version must fail closed");
        ensure!(
            error.to_string().contains("version 1 is not loaded"),
            "{error}"
        );
        let merchant = merchant.through(refund_state(pool, vec![current]));
        let error = merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .refused(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")?;
        ensure!(!error.to_string().contains("version 1"));
        ensure!(sql::count(pool, "SELECT count(*) FROM refunds").await? == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_refund_paid_from_the_address_treasury_succeeds_at_finality() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let other = Seller::on(&merchant.api.api, pool, "builder").await?;
        let deposit = merchant.rejected_deposit(150).await?;
        let other_deposit = other.rejected_deposit(150).await?;

        // Another account's deposit is unknown.
        merchant
            .request_refund(other_deposit, REFUND_DESTINATION, "100")
            .await?
            .expect(StatusCode::NOT_FOUND)?;

        // Each pause scope level holds new refunds.
        let customer: Uuid = sql::value_for(
            pool,
            "SELECT customer_id FROM deposits WHERE id = $1",
            deposit,
        )
        .await?;
        let paused = ["refunds".to_owned()];
        let ensure_paused = async || {
            let refused = merchant
                .request_refund(deposit, REFUND_DESTINATION, "100")
                .await?;
            refused.refused(StatusCode::BAD_REQUEST, "paused")
        };
        seed::set_customer_paused_scopes(pool, customer, &paused).await?;
        ensure_paused().await?;
        seed::set_customer_paused_scopes(pool, customer, &[]).await?;
        seed::set_account_paused_scopes(pool, merchant.account.id, &paused).await?;
        ensure_paused().await?;
        seed::set_account_paused_scopes(pool, merchant.account.id, &[]).await?;
        sql::execute(
            pool,
            "INSERT INTO route_pauses (route, paused_scopes) \
             VALUES ('phala-cloud-ethereum-pha-usd', ARRAY['refunds'])",
        )
        .await?;
        ensure_paused().await?;
        sql::execute(pool, "UPDATE route_pauses SET paused_scopes = '{}'").await?;

        let refund = merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .ok()?;
        ensure!(
            refund["object"] == "refund" && refund["status"] == "pending",
            "{refund}"
        );
        ensure!(refund["deposit"] == format!("dep_{}", deposit.simple()));
        ensure!(refund["amount_atomic"] == "100");
        ensure!(
            refund["treasury"] == format!("{FIXTURE_TREASURY:#x}"),
            "{refund}"
        );
        ensure!(refund["transaction_hash"].is_null() && refund["failure_reason"].is_null());
        let id = refund["id"].as_str().context("refund id")?.to_owned();
        let refund_uuid = refund_id(&id)?;

        // The refund is invisible to another account, whatever the action.
        for invisible in [
            other.get(&id).await?,
            other.mark_paid(&id, REFUND_TX).await?,
            other.cancel(&id).await?,
        ] {
            invisible.expect(StatusCode::NOT_FOUND)?;
        }

        let error = merchant
            .mark_paid(&id, "0xdd")
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(error["error"]["param"] == "transaction_hash", "{error}");

        let marked = merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(marked["status"] == "pending" && marked["transaction_hash"] == REFUND_TX);
        // The same transaction again is a no-op; another one is refused while it is verified.
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        merchant
            .mark_paid(&id, OTHER_TX)
            .await?
            .refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;

        let paying = payment(FIXTURE_TREASURY, 100, 7);
        let worker = test_worker(
            pool,
            vec![
                RefundReceipt::Pending { block_number: 101 },
                paying.clone(),
                paying.clone(),
            ],
            vec![
                paying.clone(),
                RefundReceipt::Finalized {
                    block_number: 90,
                    block_hash: B256::repeat_byte(0x0b),
                    succeeded: true,
                    transfers: vec![transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 100, 7)],
                },
                paying,
            ],
        );
        // Not final on provider A yet, then the providers disagree on its block: it waits.
        ensure!(worker.check_once().await? == Verification::Waiting);
        ensure!(worker.check_once().await? == Verification::Waiting);
        ensure!(refund_status(pool, refund_uuid).await? == "pending");
        ensure!(worker.check_once().await? == Verification::Succeeded);
        ensure!(worker.check_once().await? == Verification::Idle);

        let refund = merchant
            .api
            .get(&format!("/v1/refunds/{id}?expand[]=deposit"))
            .await?
            .ok()?;
        ensure!(
            refund["status"] == "succeeded" && refund["receipt_log_index"] == 7,
            "{refund}"
        );
        ensure!(
            refund["deposit"]["id"] == format!("dep_{}", deposit.simple()),
            "{refund}"
        );
        ensure!(
            refund["deposit"]["amount_refunded_atomic"] == "100",
            "{refund}"
        );
        ensure!(refund["deposit"]["refunded"] == false, "{refund}");
        let event = sql::row::<(Uuid, Uuid, Uuid)>(
            pool,
            "SELECT id, account_id, object_id FROM events WHERE type = 'deposit.refunded'",
        )
        .await?;
        ensure!(
            event
                == (
                    topup_core::identity::event_id("deposit.refunded", refund_uuid),
                    merchant.account.id,
                    deposit
                )
        );

        merchant
            .cancel(&id)
            .await?
            .refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_refused_or_repeated_refund_call_holds_no_lock_once_it_answers() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(150).await?;
        // Connected, and each probe prepared, up front: a probe right after a response is then a
        // single round trip, which reaches the server before a dropped transaction's queued
        // rollback would.
        let mut probe = sqlx::PgConnection::connect(&database.app_url).await?;
        ensure!(unlocked(&mut probe, DEPOSIT_ROW, deposit).await?);

        merchant
            .request_refund(deposit, REFUND_DESTINATION, "151")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        ensure!(
            unlocked(&mut probe, DEPOSIT_ROW, deposit).await?,
            "a refused refund request left its deposit locked"
        );

        let id = merchant.refund(deposit, "100").await?;
        let refund_uuid = refund_id(&id)?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(unlocked(&mut probe, REFUND_ROW, refund_uuid).await?);
        for call in [
            "repeated mark_paid",
            "mark_paid with another transaction",
            "cancel",
        ] {
            let (answer, expected) = match call {
                "repeated mark_paid" => (merchant.mark_paid(&id, REFUND_TX).await?, StatusCode::OK),
                "cancel" => (merchant.cancel(&id).await?, StatusCode::BAD_REQUEST),
                _ => (
                    merchant.mark_paid(&id, OTHER_TX).await?,
                    StatusCode::BAD_REQUEST,
                ),
            };
            ensure!(
                unlocked(&mut probe, REFUND_ROW, refund_uuid).await?,
                "a {call} left the refund locked"
            );
            answer.expect(expected)?;
        }
        // So the verification worker, which skips locked refunds, claims it straight away.
        let not_final = RefundReceipt::Pending { block_number: 101 };
        ensure!(verify(pool, not_final).await? == Verification::Waiting);
        Ok(())
    })
    .await
}

const DEPOSIT_ROW: &str = "SELECT id FROM deposits WHERE id = $1 FOR UPDATE SKIP LOCKED";
const REFUND_ROW: &str = "SELECT id FROM refunds WHERE id = $1 FOR UPDATE SKIP LOCKED";

/// Whether no other transaction holds row `id`, taken as the workers take rows: `FOR UPDATE SKIP
/// LOCKED`, which returns nothing for a locked row.
async fn unlocked(probe: &mut sqlx::PgConnection, query: &'static str, id: Uuid) -> Result<bool> {
    let row: Option<Uuid> = sqlx::query_scalar(query)
        .bind(id)
        .fetch_optional(&mut *probe)
        .await?;
    Ok(row == Some(id))
}

#[tokio::test]
async fn transfers_that_do_not_pay_the_refund_fail_it_and_release_the_reservation() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        // The account has since moved to another treasury; its older addresses still pay the
        // treasury they were issued for, and refunds of their deposits come from that one.
        let current_treasury = Address::repeat_byte(0x7c);
        seed::set_treasury(pool, merchant.account.id, true, 1, current_treasury).await?;

        let cases = [
            (
                "from the account's current treasury",
                payment(current_treasury, 100, 3),
                "sender_mismatch",
            ),
            (
                "to another address",
                finalized(vec![transfer(
                    FIXTURE_TREASURY,
                    "0x5555555555555555555555555555555555555555",
                    100,
                    3,
                )]),
                "destination_mismatch",
            ),
            (
                "one base unit short",
                payment(FIXTURE_TREASURY, 99, 3),
                "amount_mismatch",
            ),
            (
                "of another token",
                finalized(vec![RefundTransfer {
                    token: Address::repeat_byte(0x77),
                    ..transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 100, 3)
                }]),
                "transfer_not_found",
            ),
            (
                "reverted",
                RefundReceipt::Finalized {
                    block_number: 90,
                    block_hash: B256::repeat_byte(0x09),
                    succeeded: false,
                    transfers: Vec::new(),
                },
                "transaction_failed",
            ),
        ];
        let mut failed = Vec::new();
        for (name, receipt, reason) in cases {
            let deposit = merchant.rejected_deposit(100).await?;
            let id = merchant.refund(deposit, "100").await?;
            merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
            ensure!(
                verify(pool, receipt).await? == Verification::Failed,
                "{name}"
            );
            let refund = merchant.get(&id).await?.ok()?;
            ensure!(refund["status"] == "failed", "{name}: {refund}");
            ensure!(refund["failure_reason"] == reason, "{name}: {refund}");
            failed.push((id.clone(), reason));
            age_attachment(pool, &id).await?;
            // The failed refund no longer holds the deposit: the whole amount can be refunded.
            merchant.refund(deposit, "100").await?;
        }

        // Each failure sends one `refund.failed` about its refund, and a `refund.updated` with
        // the status it left.
        let events: Vec<(Uuid, String, String, Uuid)> = sqlx::query_as(
            "SELECT id, type, object_type, object_id FROM events WHERE type = 'refund.failed' \
             ORDER BY created, id",
        )
        .fetch_all(pool)
        .await?;
        ensure!(events.len() == failed.len(), "{events:?}");
        let updated: i64 = sql::value(
            pool,
            "SELECT count(*) FROM events WHERE type = 'refund.updated' \
             AND data -> 'previous_attributes' ->> 'status' = 'pending' \
             AND data -> 'object' ->> 'status' = 'failed'",
        )
        .await?;
        ensure!(usize::try_from(updated)? == failed.len());
        for (id, _) in &failed {
            let refund_uuid = refund_id(id)?;
            ensure!(
                events.contains(&(
                    topup_core::identity::event_id("refund.failed", refund_uuid),
                    "refund.failed".to_owned(),
                    "refund".to_owned(),
                    refund_uuid,
                )),
                "{id}: {events:?}"
            );
        }
        // Delivered through the outbox, `data.object` is the failed refund with its reason.
        let bodies: Vec<Value> = deliver_events(pool, merchant.account.id)
            .await?
            .into_iter()
            .filter(|body| body["type"] == "refund.failed")
            .collect();
        ensure!(bodies.len() == failed.len(), "{bodies:?}");
        for (id, reason) in &failed {
            let body = bodies
                .iter()
                .find(|body| body["data"]["object"]["id"] == id.as_str())
                .with_context(|| format!("no refund.failed for {id}"))?;
            ensure!(body["type"] == "refund.failed", "{body}");
            let refund = &body["data"]["object"];
            ensure!(
                refund["object"] == "refund" && refund["status"] == "failed",
                "{body}"
            );
            ensure!(refund["failure_reason"] == *reason, "{body}");
            ensure!(refund["transaction_hash"] == REFUND_TX, "{body}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_deposit_address_refund_is_paid_from_that_networks_own_treasury() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let customer = seed::customer(pool, merchant.account.id, true, "team-42").await?;
        // The customer's deposit address on chain 1 over the fixture treasury; the account then
        // moves chain 1 to another treasury, which supersedes that network with a forwarder over
        // the new one. Both are still credited.
        let chains = [ChainContracts::of(&routes::pha(), 1000)];
        let current_treasury = Address::repeat_byte(0x7c);
        let (issued, _) =
            deposit_addresses::create(pool, &merchant.account, &customer, &chains, None).await?;
        seed::set_treasury(pool, merchant.account.id, true, 1, current_treasury).await?;
        let (moved, _) =
            deposit_addresses::create(pool, &merchant.account, &customer, &chains, None).await?;
        ensure!(moved.id == issued.id);
        let [old_network] = issued.networks.as_slice() else {
            anyhow::bail!("one network: {issued:?}");
        };
        let [current_network] = moved.networks.as_slice() else {
            anyhow::bail!("one network: {moved:?}");
        };
        ensure!(old_network.treasury == FIXTURE_TREASURY);
        ensure!(current_network.treasury == current_treasury);
        ensure!(old_network.address != current_network.address);

        // A deposit to the superseded network is refunded from that network's treasury: a
        // payment from the account's current treasury fails it, and one from the old treasury
        // pays it.
        let to_old = merchant
            .rejected_deposit_to(old_network.address_id, 100)
            .await?;
        let refund = merchant
            .request_refund(to_old, REFUND_DESTINATION, "100")
            .await?
            .ok()?;
        ensure!(
            refund["treasury"] == format!("{FIXTURE_TREASURY:#x}"),
            "{refund}"
        );
        let id = refund["id"].as_str().context("refund id")?.to_owned();
        let receipt = payment(current_treasury, 100, 3);
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(verify(pool, receipt).await? == Verification::Failed);
        let failed = merchant.get(&id).await?.ok()?;
        ensure!(failed["failure_reason"] == "sender_mismatch", "{failed}");
        age_attachment(pool, &id).await?;

        let id = merchant.refund(to_old, "100").await?;
        let receipt = payment(FIXTURE_TREASURY, 100, 4);
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(verify(pool, receipt).await? == Verification::Succeeded);

        age_attachment(pool, &id).await?;

        // A deposit to the current network is refunded from the current treasury, and the old
        // treasury does not pay it.
        let to_current = merchant
            .rejected_deposit_to(current_network.address_id, 100)
            .await?;
        let refund = merchant
            .request_refund(to_current, REFUND_DESTINATION, "100")
            .await?
            .ok()?;
        ensure!(
            refund["treasury"] == format!("{current_treasury:#x}"),
            "{refund}"
        );
        let id = refund["id"].as_str().context("refund id")?.to_owned();
        let receipt = payment(FIXTURE_TREASURY, 100, 5);
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        let worker = test_worker(pool, vec![receipt.clone()], vec![receipt]);
        ensure!(worker.check_once().await? == Verification::Failed);
        age_attachment(pool, &id).await?;
        let id = merchant.refund(to_current, "100").await?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(verify(pool, payment(current_treasury, 100, 6)).await? == Verification::Succeeded);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_transfer_log_pays_only_one_refund() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let first_deposit = merchant.rejected_deposit(100).await?;
        let second_deposit = merchant.rejected_deposit(100).await?;
        let first = merchant.refund(first_deposit, "100").await?;
        let second = merchant.refund(second_deposit, "100").await?;

        merchant
            .api
            .post(
                &format!("/v1/refunds/{first}/mark_paid"),
                &json!({"transaction_hash": REFUND_TX, "receipt_log_index": 7}),
            )
            .await?
            .ok()?;
        age_attachment(pool, &first).await?;
        // Naming a log another refund holds is refused at once.
        merchant
            .api
            .post(
                &format!("/v1/refunds/{second}/mark_paid"),
                &json!({"transaction_hash": REFUND_TX, "receipt_log_index": 7}),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "transfer_already_used")?;
        // Without a log the transaction is accepted, and verification finds its only log taken.
        merchant.mark_paid(&second, REFUND_TX).await?.ok()?;

        let paying = payment(FIXTURE_TREASURY, 100, 7);
        let worker = test_worker(
            pool,
            vec![paying.clone(), paying.clone()],
            vec![paying.clone(), paying],
        );
        let mut outcomes = vec![worker.check_once().await?, worker.check_once().await?];
        outcomes.sort_by_key(|outcome| format!("{outcome:?}"));
        ensure!(
            outcomes == [Verification::Failed, Verification::Succeeded],
            "{outcomes:?}"
        );
        let refund = merchant.get(&first).await?.ok()?;
        ensure!(
            refund["status"] == "succeeded" && refund["receipt_log_index"] == 7,
            "{refund}"
        );
        let refund = merchant.get(&second).await?.ok()?;
        ensure!(refund["status"] == "failed", "{refund}");
        ensure!(
            refund["failure_reason"] == "transfer_already_used",
            "{refund}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn only_an_unpaid_refund_is_canceled_and_missing_receipts_keep_the_reservation() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(150).await?;
        let first = merchant.refund(deposit, "100").await?;
        // A pending refund reserves its amount.
        let error = merchant
            .request_refund(deposit, REFUND_DESTINATION, "60")
            .await?
            .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;
        ensure!(error["param"] == "amount_atomic", "{error}");

        for _ in 0..2 {
            let canceled = merchant.cancel(&first).await?.ok()?;
            ensure!(canceled["status"] == "canceled", "{canceled}");
        }
        merchant
            .mark_paid(&first, REFUND_TX)
            .await?
            .refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;

        // Once marked paid, a refund cannot be canceled: its transaction could still pay it, and
        // a new refund would pay the deposit back twice. It keeps its reservation.
        let second = merchant.refund(deposit, "150").await?;
        merchant.mark_paid(&second, REFUND_TX).await?.ok()?;
        merchant
            .cancel(&second)
            .await?
            .refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;
        merchant
            .request_refund(deposit, REFUND_DESTINATION, "1")
            .await?
            .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;

        // Missing receipts cannot prove a drop, even after a sender and nonce were recorded.
        // Keep the reservation: a replacement may increment the nonce without paying a refund.
        let sender = Address::repeat_byte(0x5e);
        let missing = || vec![RefundReceipt::Missing];
        let worker = test_worker_with(pool, missing(), missing(), Some((sender, 7)));
        ensure!(worker.check_once().await? == Verification::Waiting);
        let second_id = refund_id(&second)?;
        ensure!(refund_status(pool, second_id).await? == "pending");
        let origin: (Option<String>, Option<String>) = sql::row_for(
            pool,
            "SELECT tx_from, tx_nonce::text FROM refunds WHERE id = $1",
            second_id,
        )
        .await?;
        ensure!(origin == (Some(format!("{sender:#x}")), Some("7".to_owned())));
        // Losing the transaction after its origin was recorded still cannot release funds.
        let worker = test_worker_with(pool, missing(), missing(), None);
        ensure!(worker.check_once().await? == Verification::Waiting);
        let dropped = merchant.get(&second).await?.ok()?;
        ensure!(
            dropped["status"] == "pending" && dropped["failure_reason"].is_null(),
            "{dropped}"
        );
        merchant
            .request_refund(deposit, REFUND_DESTINATION, "1")
            .await?
            .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;
        // The list pages newest first and filters by deposit and status.
        let deposit_id = format!("dep_{}", deposit.simple());
        let list = merchant
            .api
            .get(&format!("/v1/refunds?deposit={deposit_id}"))
            .await?
            .ok()?;
        let ids: Vec<&str> = list["data"]
            .as_array()
            .context("data")?
            .iter()
            .filter_map(|refund| refund["id"].as_str())
            .collect();
        ensure!(ids == [second.as_str(), first.as_str()], "{list}");
        let canceled = merchant
            .api
            .get("/v1/refunds?status=canceled&limit=1")
            .await?
            .ok()?;
        ensure!(canceled["has_more"] == false && canceled["data"][0]["id"] == first);
        let failed = merchant.api.get("/v1/refunds?status=failed").await?.ok()?;
        ensure!(
            failed["has_more"] == false && failed["data"] == json!([]),
            "{failed}"
        );
        merchant
            .api
            .get("/v1/refunds?status=done")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let actions: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit WHERE action LIKE 'refund_%' ORDER BY created_at, action",
        )
        .fetch_all(pool)
        .await?;
        ensure!(
            actions
                .iter()
                .filter(|action| *action == "refund.cancel")
                .count()
                == 1
        );
        ensure!(
            actions
                .iter()
                .filter(|action| *action == "refund.mark_paid")
                .count()
                == 1
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[tracing_test::traced_test]
async fn an_unseen_refund_alerts_after_a_day_and_cannot_be_refunded_twice() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        let id = merchant.refund(deposit, "100").await?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        let refund_uuid = refund_id(&id)?;
        let missing = || vec![RefundReceipt::Missing];

        // Unknown to both providers, and without a sender to prove it dropped: it waits.
        let worker = test_worker(pool, missing(), missing());
        ensure!(worker.check_once().await? == Verification::Waiting);
        ensure!(refund_status(pool, refund_uuid).await? == "pending");

        // A day after `mark_paid`, absence still cannot prove it will never pay.
        sql::execute_for(
            pool,
            "UPDATE refunds SET paid_at = now() - interval '25 hours' WHERE id = $1",
            refund_uuid,
        )
        .await?;
        let worker = test_worker(pool, missing(), missing());
        ensure!(worker.check_once().await? == Verification::Waiting);
        let refund = merchant.get(&id).await?.ok()?;
        ensure!(
            refund["status"] == "pending" && refund["failure_reason"].is_null(),
            "{refund}"
        );
        let evidence: Value = sql::value_for(
            pool,
            "SELECT confirmation_evidence FROM refunds WHERE id=$1",
            refund_uuid,
        )
        .await?;
        ensure!(evidence["result"] == "not_found_overdue", "{evidence}");
        ensure!(
            logs_contain("TopupRefundProgressAge"),
            "missing timeout alert"
        );
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM events WHERE type = 'refund.failed'"
            )
            .await?
                == 0,
            "absence emitted a failure event"
        );
        merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        merchant
            .cancel(&id)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        // The original payout can still arrive later and must resolve the same reservation.
        ensure!(verify(pool, payment(FIXTURE_TREASURY, 100, 0)).await? == Verification::Succeeded);
        ensure!(refund_status(pool, refund_uuid).await? == "succeeded");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refunds_take_back_the_credit_pro_rata_in_each_deposit_snapshot() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let client_reads = Arc::new(ClientReadLimiter::default());
        let api = Api::new(AppState {
            client_reads: Arc::clone(&client_reads),
            ..refund_state(pool, vec![routes::pha()])
        });
        let merchant = Seller::on(&api, pool, "phala-cloud").await?;
        let deposit = merchant.deposit(300, DepositState::Credited, None).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET credit_minor = 1000 WHERE id = $1",
            deposit,
        )
        .await?;

        // A third of the tokens takes back a third of the credit, rounded down: 333 of 1000.
        let first = merchant.refund(deposit, "100").await?;
        merchant.mark_paid(&first, REFUND_TX).await?.ok()?;
        ensure!(verify(pool, payment(FIXTURE_TREASURY, 100, 0)).await? == Verification::Succeeded);
        // The payer's view of the deposit's quote still states what the payment credited: a
        // refund takes credit back in the merchant's ledger, it does not change the credit.
        let quote: Uuid = sql::value_for(
            pool,
            "SELECT address.quote_id FROM deposits AS deposit \
             JOIN addresses AS address ON address.id = deposit.address_id WHERE deposit.id = $1",
            deposit,
        )
        .await?;
        let secret = support::issue_client_secret(pool, &client_reads, quote).await?;
        let view = support::client_quote(&api, &secret).await?;
        ensure!(
            view["payment_status"] == "credited" && view["amount_credited"] == 1000,
            "{view}"
        );
        age_attachment(pool, &first).await?;
        // The rest, paid by a second log of the same transaction, takes back all of it.
        let second = merchant.refund(deposit, "200").await?;
        merchant.mark_paid(&second, REFUND_TX).await?.ok()?;
        let both = finalized(vec![
            transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 100, 0),
            transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 200, 1),
        ]);
        ensure!(verify(pool, both).await? == Verification::Succeeded);

        // Each `deposit.refunded` carries the cumulative amounts at its refund.
        let snapshots: Vec<Value> = sqlx::query_scalar(
            "SELECT data -> 'object' FROM events WHERE type = 'deposit.refunded' \
             ORDER BY created, id",
        )
        .fetch_all(pool)
        .await?;
        let mut cumulative: Vec<(Value, Value, Value)> = snapshots
            .iter()
            .map(|deposit| {
                (
                    deposit["amount_refunded_atomic"].clone(),
                    deposit["amount_refunded"].clone(),
                    deposit["amount_reversed"].clone(),
                )
            })
            .collect();
        cumulative.sort_by_key(|(atomic, _, _)| atomic.to_string());
        ensure!(
            cumulative
                == [
                    (json!("100"), json!(333), json!(0)),
                    (json!("300"), json!(1000), json!(0)),
                ],
            "{snapshots:?}"
        );
        let current = merchant
            .api
            .get(&format!("/v1/deposits/dep_{}", deposit.simple()))
            .await?
            .ok()?;
        ensure!(
            current["amount"] == 1000
                && current["amount_refunded"] == 1000
                && current["refunded"] == true,
            "{current}"
        );
        let view = support::client_quote(&api, &secret).await?;
        ensure!(
            view["payment_status"] == "credited" && view["amount_credited"] == current["amount"],
            "{view}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn only_a_refundable_deposit_to_a_screened_destination_is_refunded() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;

        let error = merchant
            .request_refund(deposit, SANCTIONED, "100")
            .await?
            .refused(StatusCode::BAD_REQUEST, "destination_sanctioned")?;
        ensure!(error["param"] == "destination_address", "{error}");
        // Screening that cannot answer refuses too, for a retry.
        let unscreened = merchant.through(AppState {
            screening: Arc::new(StaticScreener::Unavailable),
            ..refund_state(pool, vec![routes::pha()])
        });
        unscreened
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        ensure!(sql::count(pool, "SELECT count(*) FROM refunds").await? == 0);

        // Not refundable: a deposit still in the pipeline, and sanctioned funds.
        let detected = merchant.deposit(100, DepositState::Detected, None).await?;
        let sanctioned = merchant
            .deposit(100, DepositState::Rejected, Some(RejectReason::Sanctioned))
            .await?;
        for deposit in [detected, sanctioned] {
            merchant
                .request_refund(deposit, REFUND_DESTINATION, "100")
                .await?
                .refused(StatusCode::BAD_REQUEST, "deposit_not_refundable")?;
        }
        // A credited deposit the merchant chooses to refund.
        let credited = merchant.deposit(100, DepositState::Credited, None).await?;
        merchant.refund(credited, "100").await?;
        Ok(())
    })
    .await
}

/// The dust floor of a deposit its binding does not accept is the default of the route version
/// it was recorded on, so raising the default later never strands it (design §9).
#[tokio::test]
async fn a_raised_refund_floor_does_not_strand_a_deposit_recorded_before() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        // The account accepts nothing: the deposit is `asset_not_accepted` on version 1, whose
        // floor of 20 its 100 clears.
        let merchant = Seller::open(pool).await?;
        let deposit = merchant
            .deposit(
                100,
                DepositState::Rejected,
                Some(RejectReason::AssetNotAccepted),
            )
            .await?;
        // Version 2 raises the default floor past the deposit.
        let mut raised = routes::pha();
        raised.version = 2;
        raised.merchant.min_refund_atomic = topup_core::route::Bounded::at(atomic(1_000));
        let merchant = merchant.through(refund_state(pool, vec![routes::pha(), raised]));
        merchant.refund(deposit, "100").await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_deposit_that_could_still_be_reversed_is_not_refunded() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET final_at = NULL WHERE id = $1",
            deposit,
        )
        .await?;
        let refused = merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?;
        refused.refused(StatusCode::BAD_REQUEST, "deposit_not_final")?;

        sql::execute_for(
            pool,
            "UPDATE deposits SET final_at = now() WHERE id = $1",
            deposit,
        )
        .await?;
        merchant.refund(deposit, "100").await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refund_idempotency_keys_replay_and_refuse_other_parameters() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(150).await?;
        let request = |body: &Value| merchant.api.post_keyed("/v1/refunds", body, "\"refund-1\"");
        // Without an amount the whole unrefunded remainder is requested.
        let mut body = json!({
            "deposit": format!("dep_{}", deposit.simple()),
            "destination_address": REFUND_DESTINATION,
        });
        let first = request(&body).await?.ok()?;
        ensure!(first["amount_atomic"] == "150", "{first}");
        let repeat = request(&body).await?;
        ensure!(repeat.replayed());
        ensure!(repeat.body == first);
        body["destination_address"] = json!("0x6666666666666666666666666666666666666666");
        body["amount_atomic"] = json!("150");
        let other = request(&body).await?.expect(StatusCode::BAD_REQUEST)?;
        ensure!(other.body["error"]["type"] == "idempotency_error");
        ensure!(sql::count(pool, "SELECT count(*) FROM refunds").await? == 1);
        Ok(())
    })
    .await
}

/// Batched refund pages preserve both cursor directions and filters, with the same objects
/// returned by individual reads, including when creation timestamps tie.
#[tokio::test]
async fn refund_lists_page_with_stripe_cursors_and_match_individual_reads() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        let api = Api::new(refund_state(pool, vec![routes::pha()]));
        let merchant = Seller::on(&api, pool, "refund-pages").await?;
        let first = merchant.rejected_deposit(100).await?;
        let second = merchant.rejected_deposit(100).await?;
        let base = Utc::now() - Duration::hours(1);
        let mut refunds = Vec::new();
        for number in 1..=12 {
            for deposit in [first, second] {
                let id = merchant.refund(deposit, &number.to_string()).await?;
                let refund_status = if number % 2 == 0 {
                    "pending"
                } else {
                    merchant.cancel(&id).await?.ok()?;
                    "canceled"
                };
                let created_at = base + Duration::seconds(number / 2);
                let uuid = refund_id(&id)?;
                sqlx::query("UPDATE refunds SET created_at = $2, metadata = $3 WHERE id = $1")
                    .bind(uuid)
                    .bind(created_at)
                    .bind(json!({"number": number.to_string(), "deposit": deposit.to_string()}))
                    .execute(pool)
                    .await?;
                let object = merchant.get(&id).await?.ok()?;
                ensure!(object["status"] == refund_status, "{object}");
                refunds.push((created_at, uuid, deposit, refund_status, object));
            }
        }
        refunds.sort_by_key(|refund| std::cmp::Reverse((refund.0, refund.1)));

        for deposit in [None, Some(first), Some(second)] {
            for refund_status in [None, Some("pending"), Some("canceled")] {
                let expected: Vec<Value> = refunds
                    .iter()
                    .filter(|(_, _, row_deposit, row_status, _)| {
                        deposit.is_none_or(|deposit| deposit == *row_deposit)
                            && refund_status.is_none_or(|status| status == *row_status)
                    })
                    .map(|(_, _, _, _, object)| object.clone())
                    .collect();
                let pages = expected.len().div_ceil(2);
                ensure!(pages >= 3);
                let mut query = "limit=2".to_owned();
                if let Some(deposit) = deposit {
                    query.push_str(&format!("&deposit=dep_{}", deposit.simple()));
                }
                if let Some(status) = refund_status {
                    query.push_str(&format!("&status={status}"));
                }
                // Each scenario gets a fresh request limiter so elapsed time does not
                // determine whether the pagination checks reach the API.
                let merchant = merchant.through(refund_state(pool, vec![routes::pha()]));
                let mut cursor = None;
                let mut forward = Vec::new();
                let mut last_page = Vec::new();
                for page_number in 0..pages {
                    let mut path = format!("/v1/refunds?{query}");
                    if let Some(id) = &cursor {
                        path.push_str(&format!("&starting_after={id}"));
                    }
                    let page = merchant.api.get(&path).await?.ok()?;
                    ensure!(page["object"] == "list" && page["url"] == "/v1/refunds");
                    ensure!(
                        page["has_more"] == (page_number + 1 < pages),
                        "{path}: {page}"
                    );
                    let data = page["data"].as_array().context("refund page data")?;
                    ensure!(data.len() == 2, "{path}: {page}");
                    cursor = Some(
                        data.last().context("last refund")?["id"]
                            .as_str()
                            .context("refund id")?
                            .to_owned(),
                    );
                    forward.extend(data.iter().cloned());
                    last_page = data.clone();
                }
                ensure!(
                    forward == expected,
                    "forward order or GET objects differ: {query}"
                );

                // Walk from the final forward page back to the newest page. Each
                // ending_before page stays newest first and is prepended to the result.
                let mut backward = last_page;
                for page_number in 1..pages {
                    let cursor = backward.first().context("first refund")?["id"]
                        .as_str()
                        .context("refund id")?;
                    let path = format!("/v1/refunds?{query}&ending_before={cursor}");
                    let page = merchant.api.get(&path).await?.ok()?;
                    ensure!(
                        page["has_more"] == (page_number + 1 < pages),
                        "{path}: {page}"
                    );
                    let mut data = page["data"].as_array().context("refund page data")?.clone();
                    ensure!(data.len() == 2, "{path}: {page}");
                    data.extend(backward);
                    backward = data;
                }
                ensure!(
                    backward == expected,
                    "backward order or GET objects differ: {query}"
                );
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn deposit_lists_page_with_stripe_cursors() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        seed_same_address_deposits(pool, merchant.account.id, 52).await?;
        let list = |query: &str| merchant.api.get(&format!("/v1/deposits{query}"));
        let ids = |page: &Value| -> Result<Vec<String>> {
            page["data"]
                .as_array()
                .with_context(|| format!("no data in {page}"))?
                .iter()
                .map(|deposit| deposit["id"].as_str().map(str::to_owned).context("id"))
                .collect()
        };

        let first = list("?limit=50").await?.ok()?;
        ensure!(first["object"] == "list" && first["url"] == "/v1/deposits");
        ensure!(first["has_more"] == true);
        let first_ids = ids(&first)?;
        ensure!(first_ids.len() == 50);
        let last = first_ids.last().context("last")?;
        let second = list(&format!("?limit=50&starting_after={last}"))
            .await?
            .ok()?;
        let second_ids = ids(&second)?;
        ensure!(second_ids.len() == 2 && second["has_more"] == false);
        ensure!(second_ids.iter().all(|id| !first_ids.contains(id)));
        // Paging back from the second page returns the end of the first, in the same order.
        let back = list(&format!("?limit=3&ending_before={}", second_ids[0]))
            .await?
            .ok()?;
        ensure!(ids(&back)? == first_ids[47..]);
        ensure!(back["has_more"] == true);
        let default = list("").await?.ok()?;
        ensure!(ids(&default)?.len() == 10);

        for (query, param) in [
            ("?limit=101", "limit"),
            ("?status=paid", "status"),
            ("?expand[]=quote", "expand"),
            ("?color=red", "color"),
        ] {
            let error = list(query).await?.expect(StatusCode::BAD_REQUEST)?.body;
            ensure!(error["error"]["param"] == param, "{query}: {error}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn evm_reader_reads_every_transfer_only_at_finality_and_times_out() -> Result<()> {
    support::with_database(async |database| {
        seed::checkpoint(&database.app_pool, 1, 100, Utc::now()).await?;
        let node = Server::start(
            Router::new()
                .route("/", post(refund_rpc))
                .route("/hang", post(std::future::pending::<Json<Value>>)),
        )
        .await?;
        let reader =
            EvmRefundChainReader::new(BTreeMap::from([(1, Arc::new(EvmClient::new(&node.url)?))]));
        let token = routes::pha().asset.contract;
        // Scenario 1 transfers another token, 4 is above `finalized`, 5 reverted.
        for scenario in [1_u64, 2, 3, 5] {
            let receipt = reader
                .receipt(1, B256::from(U256::from(scenario)), 100)
                .await?;
            let RefundReceipt::Finalized {
                block_number,
                succeeded,
                transfers,
                ..
            } = receipt
            else {
                anyhow::bail!("scenario {scenario}: expected a finalized receipt");
            };
            ensure!(block_number == 90 && succeeded == (scenario != 5));
            let [transfer] = transfers.as_slice() else {
                anyhow::bail!("scenario {scenario}: expected one transfer");
            };
            // The log's position in its receipt, not its block-wide `logIndex` (7).
            ensure!(transfer.receipt_log_index == 0 && transfer.amount == U256::from(100_u64));
            ensure!((transfer.token == token) == (scenario != 1));
        }
        ensure!(
            reader
                .receipt(1, B256::from(U256::from(4_u64)), 100)
                .await?
                == RefundReceipt::Pending { block_number: 101 }
        );
        ensure!(
            reader
                .receipt(1, B256::from(U256::from(7_u64)), 100)
                .await?
                == RefundReceipt::Missing
        );
        ensure!(
            reader.origin(1, B256::from(U256::from(2_u64))).await?
                == Some((Address::from_str(REFUND_SENDER)?, 5))
        );
        ensure!(
            reader
                .origin(1, B256::from(U256::from(7_u64)))
                .await?
                .is_none()
        );
        ensure!(
            matches!(
                reader.origin(1, B256::from(U256::from(6_u64))).await,
                Err(RefundReadError::Rpc("transaction fetch"))
            ),
            "an origin from another transaction was accepted"
        );
        let hanging = EvmRefundChainReader::new(BTreeMap::from([(
            1,
            Arc::new(EvmClient::with_timeout(
                &format!("{}/hang", node.url),
                StdDuration::from_millis(50),
            )?),
        )]));
        ensure!(matches!(
            hanging.receipt(1, B256::from(U256::from(6_u64)), 100).await,
            Err(RefundReadError::Rpc("transaction receipt fetch"))
        ));
        ensure!(matches!(
            reader.receipt(2, B256::ZERO, 100).await,
            Err(RefundReadError::UnknownChain(2))
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn worker_shutdown_cancels_a_hung_read() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        let id = merchant.refund(deposit, "100").await?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        let started = Arc::new(Notify::new());
        let worker = RefundVerificationWorker::new(
            pool.clone(),
            Arc::default(),
            HangingReader {
                started: Arc::clone(&started),
            },
            HangingReader {
                started: Arc::new(Notify::new()),
            },
            RefundVerificationConfig {
                poll_interval: StdDuration::from_secs(60),
                observe_timeout: StdDuration::from_secs(60),
            },
            test_heads(100),
        );
        let cancellation = CancellationToken::new();
        let child = cancellation.clone();
        let task = tokio::spawn(async move { worker.run(child).await });
        started.notified().await;
        cancellation.cancel();
        tokio::time::timeout(StdDuration::from_millis(100), task).await??;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn admin_nudge_reschedules_only_a_deposit_the_pump_claims() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let detected = merchant.deposit(100, DepositState::Detected, None).await?;
        let credited = merchant.deposit(100, DepositState::Credited, None).await?;
        let rejected = merchant.rejected_deposit(100).await?;
        sql::execute(
            pool,
            "UPDATE deposits SET next_attempt_at = now() + interval '1 day'",
        )
        .await?;
        let api = &merchant.api.api;
        let nudge =
            |id: String| api.admin_post(&format!("/v1/admin/deposits/{id}/nudge"), &Value::Null);

        // The deposit is named by its `dep_` id, the only form; a bare UUID names nothing.
        let id = format!("dep_{}", detected.simple());
        let nudged = nudge(id.clone()).await?.ok()?;
        ensure!(nudged["deposit_id"] == id, "{nudged}");
        nudge(detected.to_string())
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        let (state, due): (String, bool) = sql::row_for(
            pool,
            "SELECT state, next_attempt_at <= now() FROM deposits WHERE id = $1",
            detected,
        )
        .await?;
        ensure!(state == "detected" && due);

        // A credited deposit waits for its sweep and a rejected one is final: the pump claims
        // neither, so a nudge is refused rather than silently doing nothing.
        for (deposit, state) in [(credited, "credited"), (rejected, "rejected")] {
            let refused = nudge(format!("dep_{}", deposit.simple())).await?;
            let error = refused.refused(StatusCode::BAD_REQUEST, "deposit_unexpected_state")?;
            ensure!(
                error["message"]
                    .as_str()
                    .is_some_and(|message| message.contains(state)),
                "{error}"
            );
        }
        let audits: Vec<String> = sqlx::query_scalar(
            "SELECT subject FROM audit WHERE action = 'deposit_nudged' ORDER BY subject",
        )
        .fetch_all(pool)
        .await?;
        ensure!(
            audits == vec![format!("deposit:dep_{}", detected.simple())],
            "{audits:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn admin_daily_report_uses_seeded_integer_facts() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let rejected = merchant.rejected_deposit(100).await?;
        let unsupported = merchant.rejected_deposit(25).await?;
        let credited = merchant.deposit(200, DepositState::Credited, None).await?;
        sql::execute_for(
            pool,
            r#"
            UPDATE deposits
            SET route = NULL,
                route_version = NULL,
                reason = 'unsupported_asset',
                asset_contract = '0x7777777777777777777777777777777777777777'
            WHERE id = $1
            "#,
            unsupported,
        )
        .await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET next_attempt_at = now() + interval '1 day', created_at = \
            now() - interval '2 hours' WHERE id = ANY($1)",
            [rejected, credited],
        )
        .await?;
        // The credited deposit's fulfillment event is still waiting for the account's endpoint.
        sqlx::query(
            r#"
            WITH event AS (
                INSERT INTO events (id, account_id, livemode, type, object_type, object_id,
                                    created, actor, data)
                VALUES ($1, $2, true, 'deposit.credited', 'deposit', $3, now() - interval '1 hour',
                        'system',
                        '{"object": {"receipt_log_index": 0, "revision": 0,
                                     "block_hash": "0x", "block_time": 0}}')
                RETURNING id, account_id
            )
            INSERT INTO webhook_deliveries (event_id, endpoint_id, next_attempt_at)
            SELECT event.id, endpoint.id, now()
            FROM event
            JOIN webhook_endpoints AS endpoint ON endpoint.account_id = event.account_id
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(merchant.account.id)
        .bind(credited)
        .execute(pool)
        .await?;
        // A merchant swept 120 of the route's token from the credited deposit's forwarder.
        sql::execute_for(
            pool,
            r#"
            INSERT INTO flushed
                (chain_id, tx_hash, log_index, address_id, token, treasury, amount_atomic,
                 block_number, block_hash)
            SELECT deposit.chain_id, '0x' || repeat('ab', 32), 0, deposit.address_id,
                   deposit.asset_contract, address.treasury, 120, deposit.block_number + 1,
                   '0x' || repeat('cd', 32)
            FROM deposits AS deposit
            JOIN addresses AS address ON address.id = deposit.address_id
            WHERE deposit.id = $1
            "#,
            credited,
        )
        .await?;
        seed_open_lock(pool, merchant.account.id).await?;
        seed_expired_lock(pool, merchant.account.id).await?;
        seed_refund_row(pool, rejected, 20).await?;
        // The report sums the open reserved locks, as lock creation would have reserved them.
        sql::execute(
            pool,
            "UPDATE quotes SET exposure_reserved = true WHERE expires_at > now()",
        )
        .await?;

        let report = merchant
            .api
            .api
            .admin_get("/v1/admin/reports/daily")
            .await?
            .ok()?;
        ensure!(report["exposure_minor"] == "50");
        let routes = report["routes"].as_array().context("report routes")?;
        let route = routes
            .iter()
            .find(|route| route["route"] == "phala-cloud-ethereum-pha-usd")
            .context("configured route report")?;
        ensure!(route["route"] == "phala-cloud-ethereum-pha-usd");
        // Forwarders hold deposits that are not reversed minus what finalized sweeps moved.
        ensure!(route["unflushed_balance_atomic"] == "180");
        ensure!(route["open_rate_lock_exposure_atomic"] == "50");
        ensure!(route["rejected_holds_atomic"] == "100");
        ensure!(route["deposits_by_state"]["rejected"] == 1);
        ensure!(route["deposits_by_state"]["credited"] == 1);
        ensure!(route["credited_undelivered"] == 1);
        ensure!(
            route["credited_undelivered_max_age_seconds"]
                .as_u64()
                .context("undelivered age")?
                >= 3_600
        );
        ensure!(route["refunds_by_status"]["pending"] == 1);
        ensure!(
            route["age_in_state_max_seconds"]["credited"]
                .as_u64()
                .context("credited age")?
                >= 7_000
        );
        ensure!(route.get("flush_planning").is_none());
        let unrouted = routes
            .iter()
            .find(|route| route["route"] == "unrouted:1:0x7777777777777777777777777777777777777777")
            .context("unrouted asset report")?;
        ensure!(unrouted["unflushed_balance_atomic"] == "25");
        ensure!(unrouted["rejected_holds_atomic"] == "25");
        ensure!(unrouted["deposits_by_state"]["rejected"] == 1);
        Ok(())
    })
    .await
}

async fn refund_rpc(Json(request): Json<Value>) -> Json<Value> {
    let id = request["id"].clone();
    let method = request["method"].as_str().unwrap_or_default();
    let unknown = |tx_hash: &str| tx_hash == format!("{:#x}", B256::from(U256::from(7_u64)));
    if method == "eth_getTransactionByHash" {
        let tx_hash = request["params"][0].as_str().unwrap_or_default();
        let mut transaction = json!({
            "hash": tx_hash,
            "nonce": "0x5",
            "blockHash": format!("{:#x}", B256::from(U256::from(900_u64))),
            "blockNumber": "0x5a",
            "transactionIndex": "0x0",
            "from": REFUND_SENDER,
            "to": "0x6c5ba91642f10282b576d91922ae6448c9d52f4e",
            "value": "0x0",
            "gas": "0x0",
            "maxFeePerGas": "0x0",
            "maxPriorityFeePerGas": "0x0",
            "gasPrice": "0x0",
            "input": "0x",
            "chainId": "0x1",
            "type": "0x2",
            "accessList": [],
            "v": "0x0",
            "yParity": "0x0",
            "r": "0x1",
            "s": "0x1",
        });
        if tx_hash == format!("{:#x}", B256::from(U256::from(6_u64))) {
            transaction["hash"] = json!(OTHER_TX);
        }
        let result = if unknown(tx_hash) {
            Value::Null
        } else {
            transaction
        };
        return Json(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }
    if method == "eth_getTransactionCount" {
        return Json(json!({"jsonrpc": "2.0", "id": id, "result": "0x6"}));
    }
    if method == "eth_getTransactionReceipt" {
        let tx_hash = request["params"][0].as_str().unwrap_or_default();
        let receipt = if unknown(tx_hash) {
            Value::Null
        } else {
            refund_receipt(tx_hash)
        };
        return Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": receipt,
        }));
    }
    let mut block = rpc_block(100, 0);
    if request["params"][0] == "0x5a" {
        block["number"] = json!("0x5a");
        block["hash"] = json!(format!("{:#x}", B256::from(U256::from(900_u64))));
    }
    Json(json!({"jsonrpc":"2.0","id":id,"result":block}))
}

fn refund_receipt(tx_hash: &str) -> Value {
    let scenario = (1_u64..=5)
        .find(|value| tx_hash == format!("{:#x}", B256::from(U256::from(*value))))
        .unwrap_or_default();
    let asset = if scenario == 1 {
        "0x7777777777777777777777777777777777777777"
    } else {
        "0x6c5ba91642f10282b576d91922ae6448c9d52f4e"
    };
    let from = if scenario == 2 {
        "0x3333333333333333333333333333333333333333"
    } else {
        "0x0000000000000000000000000000000000007ea5"
    };
    let to = if scenario == 3 {
        "0x5555555555555555555555555555555555555555"
    } else {
        REFUND_DESTINATION
    };
    let block_number = if scenario == 4 { "0x65" } else { "0x5a" };
    let status = if scenario == 5 { "0x0" } else { "0x1" };
    json!({
        "transactionHash": tx_hash,
        "transactionIndex": "0x0",
        "blockHash": format!("{:#x}", B256::from(U256::from(900_u64))),
        "blockNumber": block_number,
        "from": from,
        "to": to,
        "cumulativeGasUsed": "0x5208",
        "gasUsed": "0x5208",
        "contractAddress": null,
        "logs": [{
            "address": asset,
            "topics": [
                "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef",
                address_topic(from),
                address_topic(to)
            ],
            "data": format!("0x{:064x}", 100_u64),
            "blockNumber": block_number,
            "transactionHash": tx_hash,
            "transactionIndex": "0x0",
            "blockHash": format!("{:#x}", B256::from(U256::from(900_u64))),
            "logIndex": "0x7",
            "removed": false
        }],
        "logsBloom": format!("0x{}", "00".repeat(256)),
        "status": status,
        "type": "0x2",
        "effectiveGasPrice": "0x1"
    })
}

fn address_topic(address: &str) -> String {
    format!("0x{:0>64}", address.trim_start_matches("0x"))
}

/// A merchant account and its calls about refunds.
#[derive(Clone)]
struct Seller {
    pool: PgPool,
    account: Account,
    /// Whether it calls the API, and is paid, in live mode on Ethereum or in test mode on Sepolia.
    livemode: bool,
    api: Merchant,
}

impl Seller {
    /// The account `phala-cloud`, calling an API that serves the route fixture.
    async fn open(pool: &PgPool) -> Result<Self> {
        let api = Api::new(refund_state(pool, vec![routes::pha()]));
        Self::on(&api, pool, "phala-cloud").await
    }

    /// The live account `name`, calling `api`.
    async fn on(api: &Api, pool: &PgPool, name: &str) -> Result<Self> {
        let account = NewAccount::named(name).with_webhook("https://product.test/webhooks");
        let account = seed::create_account(pool, &account).await?;
        Self::in_mode(api, pool, account, true).await
    }

    /// `account` in one mode, paid to [`FIXTURE_TREASURY`] on the mode's chain.
    async fn in_mode(api: &Api, pool: &PgPool, account: Account, livemode: bool) -> Result<Self> {
        let chain_id = if livemode { 1 } else { SEPOLIA };
        seed::initialize_dual_chain(pool, chain_id).await?;
        let key = seed::create_api_key(pool, account.id, livemode).await?;
        seed::set_treasury(pool, account.id, livemode, chain_id, FIXTURE_TREASURY).await?;
        Ok(Self {
            pool: pool.clone(),
            account,
            livemode,
            api: api.merchant(&key),
        })
    }

    /// The same account, calling an API in `state` instead.
    fn through(&self, state: AppState) -> Self {
        Self {
            api: Api::new(state).merchant(&self.api.key),
            ..self.clone()
        }
    }

    fn chain_id(&self) -> u64 {
        if self.livemode { 1 } else { SEPOLIA }
    }

    /// A final deposit of `amount` that was too small or too large to credit, so it can be
    /// refunded.
    async fn rejected_deposit(&self, amount: u64) -> Result<Uuid> {
        let too_small = Some(RejectReason::OutOfBounds);
        self.deposit(amount, DepositState::Rejected, too_small)
            .await
    }

    /// A final deposit of `amount` to a new customer's address.
    async fn deposit(
        &self,
        amount: u64,
        state: DepositState,
        reason: Option<RejectReason>,
    ) -> Result<Uuid> {
        let unique = B256::from(U256::from(Uuid::new_v4().as_u128()));
        let reference = format!("{unique:#x}");
        let customer =
            seed::customer(&self.pool, self.account.id, self.livemode, &reference).await?;
        let address = NewAddress {
            chain_id: self.chain_id(),
            salt: unique,
            address: Address::from_word(unique),
            ..NewAddress::of(customer.id, 0)
        };
        let address = seed::insert_address(&self.pool, &address).await?;
        self.deposit_to(address.id, amount, state, reason).await
    }

    /// [`Self::rejected_deposit`] to an address the account already has.
    async fn rejected_deposit_to(&self, address: Uuid, amount: u64) -> Result<Uuid> {
        let too_small = Some(RejectReason::OutOfBounds);
        self.deposit_to(address, amount, DepositState::Rejected, too_small)
            .await
    }

    async fn deposit_to(
        &self,
        address: Uuid,
        amount: u64,
        state: DepositState,
        reason: Option<RejectReason>,
    ) -> Result<Uuid> {
        let deposit = NewDeposit {
            chain_id: self.chain_id(),
            tx_hash: B256::from(U256::from(Uuid::new_v4().as_u128())),
            block_number: 80,
            block_time: Utc::now() - Duration::hours(2),
            from_address: Address::repeat_byte(0x33),
            amount_atomic: atomic(amount),
            state,
            reason,
            next_attempt_at: Utc::now() + Duration::hours(1),
            ..seed::new_deposit(address, 1)
        };
        seed::insert_deposit(&self.pool, &deposit).await
    }

    /// Asks to refund `amount` of `deposit` to `destination`.
    #[track_caller]
    fn request_refund(
        &self,
        deposit: Uuid,
        destination: &str,
        amount: &str,
    ) -> impl Future<Output = Result<Answer>> + use<> {
        let body = json!({
            "deposit": format!("dep_{}", deposit.simple()),
            "destination_address": destination,
            "amount_atomic": amount,
        });
        self.api.post("/v1/refunds", &body)
    }

    /// Creates a refund to the test destination and returns its `re_` id.
    #[track_caller]
    fn refund(&self, deposit: Uuid, amount: &str) -> impl Future<Output = Result<String>> + use<> {
        let request = self.request_refund(deposit, REFUND_DESTINATION, amount);
        async move {
            let refund = request.await?.ok()?;
            ensure!(refund["status"] == "pending", "{refund}");
            Ok(refund["id"].as_str().context("refund id")?.to_owned())
        }
    }

    /// Tells the API that `transaction_hash` pays the refund `id`.
    #[track_caller]
    fn mark_paid(
        &self,
        id: &str,
        transaction_hash: &str,
    ) -> impl Future<Output = Result<Answer>> + use<> {
        let body = json!({"transaction_hash": transaction_hash});
        self.api.post(&format!("/v1/refunds/{id}/mark_paid"), &body)
    }

    #[track_caller]
    fn cancel(&self, id: &str) -> impl Future<Output = Result<Answer>> + use<> {
        self.api
            .post(&format!("/v1/refunds/{id}/cancel"), &Value::Null)
    }

    #[track_caller]
    fn get(&self, id: &str) -> impl Future<Output = Result<Answer>> + use<> {
        self.api.get(&format!("/v1/refunds/{id}"))
    }
}

/// The route fixture in test mode on Sepolia.
fn sepolia_route() -> RouteFile {
    routes::named("phala-cloud-ethereum-pha-usd", SEPOLIA, false)
}

/// The API state of these tests: it serves `routes` and screens destinations against
/// [`SANCTIONED`].
fn refund_state(pool: &PgPool, routes: Vec<RouteFile>) -> AppState {
    AppState {
        screening: Arc::new(StaticScreener::Listing),
        ..api::state(pool, api::route_set(routes))
    }
}

fn refund_id(id: &str) -> Result<Uuid> {
    topup::ids::parse(topup::ids::REFUND, id).context("refund id")
}

/// The final receipt of a transaction that pays `amount` from `from` to the test destination in
/// the log `receipt_log_index`.
fn payment(from: Address, amount: u64, receipt_log_index: u64) -> RefundReceipt {
    finalized(vec![transfer(
        from,
        REFUND_DESTINATION,
        amount,
        receipt_log_index,
    )])
}

fn finalized(transfers: Vec<RefundTransfer>) -> RefundReceipt {
    RefundReceipt::Finalized {
        block_number: 90,
        block_hash: B256::repeat_byte(0x09),
        succeeded: true,
        transfers,
    }
}

/// One verification pass in which both providers return `receipt`.
async fn verify(pool: &PgPool, receipt: RefundReceipt) -> Result<Verification> {
    test_worker(pool, vec![receipt.clone()], vec![receipt])
        .check_once()
        .await
}

/// A transfer of the route fixture's token, at `receipt_log_index` in its receipt.
fn transfer(from: Address, to: &str, amount: u64, receipt_log_index: u64) -> RefundTransfer {
    RefundTransfer {
        receipt_log_index,
        token: routes::pha().asset.contract,
        from,
        to: to.parse().expect("an address"),
        amount: U256::from(amount),
    }
}

async fn refund_status(pool: &PgPool, id: Uuid) -> Result<String> {
    Ok(sql::value_for(pool, "SELECT status FROM refunds WHERE id = $1", id).await?)
}

/// One provider answering with a script of receipts, in order, and with a fixed view of the
/// transaction's sender and nonce and of the sender's nonce at `finalized`.
struct ScriptedReader {
    receipts: Mutex<VecDeque<RefundReceipt>>,
    origin: Option<(Address, u64)>,
}

#[async_trait]
impl RefundChainReader for ScriptedReader {
    async fn receipt_block(&self, _: u64, _: B256) -> Result<Option<u64>, RefundReadError> {
        Ok(Some(90))
    }

    async fn receipt(
        &self,
        chain_id: u64,
        tx_hash: B256,
        _checkpoint: u64,
    ) -> Result<RefundReceipt, RefundReadError> {
        assert_eq!(chain_id, 1);
        assert_eq!(tx_hash, B256::from_str(REFUND_TX).expect("valid refund tx"));
        self.receipts
            .lock()
            .map_err(|_| RefundReadError::Rpc("script lock"))?
            .pop_front()
            .ok_or(RefundReadError::Rpc("script exhausted"))
    }

    async fn origin(
        &self,
        _chain_id: u64,
        _tx_hash: B256,
    ) -> Result<Option<(Address, u64)>, RefundReadError> {
        Ok(self.origin)
    }
}

struct HangingReader {
    started: Arc<Notify>,
}

#[async_trait]
impl RefundChainReader for HangingReader {
    async fn receipt_block(&self, _: u64, _: B256) -> Result<Option<u64>, RefundReadError> {
        self.started.notify_one();
        std::future::pending().await
    }

    async fn receipt(
        &self,
        _chain_id: u64,
        _tx_hash: B256,
        _checkpoint: u64,
    ) -> Result<RefundReceipt, RefundReadError> {
        self.started.notify_one();
        std::future::pending().await
    }

    async fn origin(
        &self,
        _chain_id: u64,
        _tx_hash: B256,
    ) -> Result<Option<(Address, u64)>, RefundReadError> {
        std::future::pending().await
    }
}

fn test_worker(
    pool: &PgPool,
    primary: Vec<RefundReceipt>,
    secondary: Vec<RefundReceipt>,
) -> TestWorker {
    test_worker_with(pool, primary, secondary, None)
}

/// [`test_worker`] whose providers both return the transaction as sent by `origin`.
fn test_worker_with(
    pool: &PgPool,
    primary: Vec<RefundReceipt>,
    secondary: Vec<RefundReceipt>,
    origin: Option<(Address, u64)>,
) -> TestWorker {
    let reader = |receipts: Vec<RefundReceipt>| ScriptedReader {
        receipts: Mutex::new(receipts.into()),
        origin,
    };
    TestWorker {
        pool: pool.clone(),
        inner: RefundVerificationWorker::new(
            pool.clone(),
            Arc::new(
                topup::routes::RouteSet::new(vec![routes::pha()]).expect("route fixture loads"),
            ),
            reader(primary),
            reader(secondary),
            RefundVerificationConfig {
                poll_interval: StdDuration::ZERO,
                observe_timeout: StdDuration::from_secs(1),
            },
            test_heads(100),
        ),
    }
}

/// Monetary behavior fixtures explicitly make pending rows due between scripted observations.
/// Cadence is exercised separately with the real worker and a controlled clock.
struct TestWorker {
    pool: sqlx::PgPool,
    inner: RefundVerificationWorker<ScriptedReader, ScriptedReader>,
}

impl TestWorker {
    async fn check_once(&self) -> Result<Verification> {
        sql::execute(
            &self.pool,
            "UPDATE refunds SET next_check_at=now(), observed_block=0 WHERE \
            status='pending'",
        )
        .await?;
        Ok(self.inner.check_once().await?)
    }
}

/// Screening that lists [`SANCTIONED`], or that cannot answer.
enum StaticScreener {
    Listing,
    Unavailable,
}

#[async_trait]
impl DestinationScreener for StaticScreener {
    async fn screen(&self, route: &RouteFile, destination: Address) -> DestinationScreening {
        assert_eq!(
            route.chain.chain_id,
            if route.livemode { 1 } else { SEPOLIA }
        );
        match self {
            Self::Unavailable => DestinationScreening::Unavailable,
            Self::Listing if destination == Address::from_str(SANCTIONED).expect("address") => {
                DestinationScreening::Sanctioned
            }
            Self::Listing => DestinationScreening::Clear,
        }
    }
}

/// Delivers every pending event of `account_id` to a local receiver and returns the bodies.
async fn deliver_events(pool: &PgPool, account_id: Uuid) -> Result<Vec<Value>> {
    let received = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    let receiver = Server::start(Router::new().route(
        "/",
        post(move |Json(body): Json<Value>| {
            let sink = Arc::clone(&sink);
            async move {
                sink.lock().expect("receiver lock").push(body);
                StatusCode::OK
            }
        }),
    ))
    .await?;
    sqlx::query("UPDATE webhook_endpoints SET url = $2 WHERE account_id = $1")
        .bind(account_id)
        .bind(&receiver.url)
        .execute(pool)
        .await?;
    let worker = DeliveryWorker::new(
        pool.clone(),
        Arc::new(WebhookSigner(SigningKey::from_bytes(&[11; 32]))),
        true,
        DeliveryConfig {
            request_timeout: StdDuration::from_secs(2),
            claim_lease: StdDuration::from_secs(30),
            poll_interval: StdDuration::from_millis(10),
            response_body_limit: 16,
            age_alert_threshold: StdDuration::from_secs(60),
            ..DeliveryConfig::default()
        },
    )?;
    for _ in 0..20 {
        if worker.run_once().await? == 0 {
            break;
        }
    }
    let bodies = received.lock().expect("receiver lock").clone();
    Ok(bodies)
}

struct WebhookSigner(SigningKey);

/// Signs with one key whatever the account; this receiver does not verify signatures.
impl topup_core::Signer for WebhookSigner {
    async fn sign_webhook(
        &self,
        _key: &topup_core::WebhookKeyId,
        content: &[u8],
    ) -> Result<topup_core::Ed25519Signature, topup_core::SignerError> {
        use ed25519_dalek::Signer as _;
        Ok(topup_core::Ed25519Signature(
            self.0.sign(content).to_bytes(),
        ))
    }

    async fn webhook_public_key(
        &self,
        _key: &topup_core::WebhookKeyId,
    ) -> Result<topup_core::Ed25519PublicKey, topup_core::SignerError> {
        Ok(topup_core::Ed25519PublicKey(
            self.0.verifying_key().to_bytes(),
        ))
    }
}

async fn seed_refund_row(pool: &PgPool, deposit_id: Uuid, amount: u64) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO refunds (
            id, account_id, livemode, chain_id, deposit_id, amount_atomic, destination_address,
            status
        )
        SELECT $1, account_id, livemode, chain_id, id, $3::text::numeric, $4, 'pending'
        FROM deposits WHERE id = $2
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(deposit_id)
    .bind(amount.to_string())
    .bind(REFUND_DESTINATION)
    .execute(pool)
    .await?;
    Ok(())
}

async fn seed_open_lock(pool: &PgPool, product_id: Uuid) -> Result<()> {
    seed_lock(pool, product_id, "open-lock", 50, "1 hour").await
}

async fn seed_expired_lock(pool: &PgPool, product_id: Uuid) -> Result<()> {
    seed_lock(pool, product_id, "expired-lock", 70, "-1 hour").await
}

async fn seed_lock(
    pool: &PgPool,
    product_id: Uuid,
    external_id: &str,
    amount: u64,
    expiry: &str,
) -> Result<()> {
    let customer = seed::customer(pool, product_id, true, external_id).await?;
    let address = seed::insert_address(
        pool,
        &NewAddress {
            salt: B256::from(U256::from(Uuid::new_v4().as_u128())),
            address: Address::from_word(B256::from(U256::from(Uuid::new_v4().as_u128()))),
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;
    sqlx::query(
        r#"
        UPDATE quotes
        SET amount_atomic = $2::text::numeric, price_scaled = 100000000,
            credit_minor = $2::text::numeric, expires_at = now() + $3::text::interval,
            status = 'open', closed_at = NULL
        WHERE id = $1
        "#,
    )
    .bind(address.quote_id)
    .bind(amount.to_string())
    .bind(expiry)
    .execute(pool)
    .await?;
    Ok(())
}

async fn seed_same_address_deposits(pool: &PgPool, product_id: Uuid, count: u64) -> Result<String> {
    let customer = seed::customer(pool, product_id, true, "support-pages").await?;
    let receiving = Address::from_str("0x5656565656565656565656565656565656565656")?;
    let address = seed::insert_address(
        pool,
        &NewAddress {
            salt: B256::from(U256::from(99_u64)),
            address: receiving,
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;
    for index in 1..=count {
        topup::db::insert_deposit(
            pool,
            &NewDeposit {
                tx_hash: B256::from(U256::from(index)),
                block_number: index,
                block_hash: B256::from(U256::from(index.checked_add(1).context("block hash")?)),
                from_address: Address::from_str("0x3333333333333333333333333333333333333333")?,
                amount_atomic: atomic(100),
                state: DepositState::Rejected,
                reason: Some(RejectReason::OutOfBounds),
                ..seed::new_deposit(address.id, 1)
            },
        )
        .await?;
    }
    Ok(format!("{receiving:#x}"))
}

#[tokio::test]
#[tracing_test::traced_test]
async fn list_activation_rescreens_pending_refund_and_stale_hit_still_denies() -> Result<()> {
    support::with_database(async |db| {
        let pool = &db.app_pool;
        let (_, _, _, refund) = pending_credited_refund(pool).await?;
        let address: Address = REFUND_DESTINATION.parse()?;
        seed::sanctions_list(pool, &[address]).await?;
        let route = routes::pha();
        let routes =
            topup::routes::RouteSet::new(vec![route.clone()]).map_err(anyhow::Error::msg)?;
        let source =
            topup::sanctions::ListScreener::new(pool.clone(), StdDuration::from_secs(86400));
        ensure!(source.screen(&route, address).await == DestinationScreening::Sanctioned);
        topup::sanctions::rescreen(pool, &routes, &source).await?;
        ensure!(
            sql::value_for::<i64, _>(
                pool,
                "SELECT count(*) FROM audit WHERE action='sanctions.refund_destination_hit' \
            AND subject=$1",
                refund.to_string()
            )
            .await?
                == 1
        );
        ensure!(logs_contain("pending refund destination"));
        // A restarted worker uses a new source, but must retain the durable hit evidence.
        let restarted =
            topup::sanctions::ListScreener::new(pool.clone(), StdDuration::from_secs(86400));
        topup::sanctions::rescreen(pool, &routes, &restarted).await?;
        ensure!(
            sql::value_for::<i64, _>(
                pool,
                "SELECT count(*) FROM audit WHERE action='sanctions.refund_destination_hit' \
            AND subject=$1",
                refund.to_string()
            )
            .await?
                == 1
        );
        sql::execute(
            pool,
            "UPDATE sanctions_list_snapshots SET verified_at=now()-interval '25 hours'",
        )
        .await?;
        ensure!(source.screen(&route, address).await == DestinationScreening::Sanctioned);
        Ok(())
    })
    .await
}

fn test_heads(number: u64) -> topup::scanner::FinalizedHeads {
    let heads = topup::scanner::FinalizedHeads::default();
    heads.publish(
        1,
        topup_adapters::chain::evm::FinalizedHead {
            number,
            time: Utc::now(),
        },
    );
    heads
}

#[cfg(feature = "test-support")]
mod event_driven {
    use super::*;
    use axum::extract::State;
    use topup::scanner::FinalizedHeads;

    #[derive(Clone, Default)]
    struct Rpc {
        receipts: Arc<Mutex<BTreeMap<String, Value>>>,
        origins: Arc<Mutex<BTreeMap<String, (String, u64)>>>,
        unknown_origins: Arc<Mutex<std::collections::BTreeSet<String>>>,
        calls: Arc<Mutex<BTreeMap<String, usize>>>,
        by_hash: Arc<Mutex<BTreeMap<String, usize>>>,
    }
    impl Rpc {
        fn receipt(&self, hash: &str, block: u64, amount: u64) {
            let mut receipt = refund_receipt(hash);
            receipt["blockNumber"] = json!(format!("{block:#x}"));
            receipt["logs"][0]["data"] = json!(format!("0x{amount:064x}"));
            self.receipts
                .lock()
                .expect("receipts")
                .insert(hash.to_owned(), receipt);
        }
        /// Returns `hash` as sent by `sender` with `nonce`, not by [`REFUND_SENDER`] with 5.
        fn origin(&self, hash: &str, sender: &str, nonce: u64) {
            let origin = (sender.to_owned(), nonce);
            self.origins
                .lock()
                .expect("origins")
                .insert(hash.to_owned(), origin);
        }
        /// Stops returning the transaction `hash`, as a node does that evicted it.
        fn forget_origin(&self, hash: &str) {
            self.unknown_origins
                .lock()
                .expect("unknown origins")
                .insert(hash.to_owned());
        }
        fn recall_origins(&self) {
            self.unknown_origins
                .lock()
                .expect("unknown origins")
                .clear();
        }
        fn tx_calls(&self, hash: &str) -> usize {
            self.by_hash
                .lock()
                .expect("hash calls")
                .get(hash)
                .copied()
                .unwrap_or_default()
        }
        fn count(&self, method: &str) -> usize {
            self.calls
                .lock()
                .expect("calls")
                .get(method)
                .copied()
                .unwrap_or_default()
        }
        fn total(&self) -> usize {
            self.calls.lock().expect("calls").values().sum()
        }
    }
    async fn rpc(State(state): State<Rpc>, Json(request): Json<Value>) -> Json<Value> {
        let method = request["method"].as_str().unwrap_or_default().to_owned();
        *state
            .calls
            .lock()
            .expect("calls")
            .entry(method.clone())
            .or_default() += 1;
        if matches!(
            method.as_str(),
            "eth_getTransactionReceipt" | "eth_getTransactionByHash"
        ) {
            let hash = request["params"][0].as_str().unwrap_or_default().to_owned();
            *state
                .by_hash
                .lock()
                .expect("hash calls")
                .entry(hash)
                .or_default() += 1;
        }
        if method == "eth_getTransactionReceipt" {
            let hash = request["params"][0].as_str().unwrap_or_default();
            let result = state
                .receipts
                .lock()
                .expect("receipts")
                .get(hash)
                .cloned()
                .unwrap_or(Value::Null);
            return Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}));
        }
        let mut response = refund_rpc(Json(request.clone())).await.0;
        if method == "eth_getBlockByNumber" {
            response["result"]["number"] = request["params"][0].clone();
            response["result"]["hash"] = json!(format!("{:#x}", B256::from(U256::from(900_u64))));
        }
        if method == "eth_getTransactionByHash" {
            let hash = request["params"][0].as_str().unwrap_or_default();
            if state
                .unknown_origins
                .lock()
                .expect("unknown origins")
                .contains(hash)
            {
                response["result"] = Value::Null;
                return Json(response);
            }
            if let Some((sender, nonce)) = state.origins.lock().expect("origins").get(hash) {
                response["result"]["from"] = json!(sender);
                response["result"]["nonce"] = json!(format!("{nonce:#x}"));
            }
        }
        Json(response)
    }
    struct Endpoint {
        state: Rpc,
        reader: EvmRefundChainReader,
        _node: Server,
    }
    impl Endpoint {
        async fn start() -> Result<Self> {
            let state = Rpc::default();
            let api = Router::new().route("/", post(rpc));
            let node = Server::start(api.with_state(state.clone())).await?;
            let client = EvmClient::new(&node.url)?;
            Ok(Self {
                state,
                reader: EvmRefundChainReader::new(BTreeMap::from([(1, Arc::new(client))])),
                _node: node,
            })
        }
    }
    struct BorrowedReader<'a>(&'a EvmRefundChainReader);
    // Borrow endpoints so their server lifetime spans the worker and every assertion.
    #[async_trait]
    impl RefundChainReader for BorrowedReader<'_> {
        async fn receipt_block(&self, c: u64, t: B256) -> Result<Option<u64>, RefundReadError> {
            self.0.receipt_block(c, t).await
        }
        async fn receipt(&self, c: u64, t: B256, b: u64) -> Result<RefundReceipt, RefundReadError> {
            self.0.receipt(c, t, b).await
        }
        async fn origin(&self, c: u64, t: B256) -> Result<Option<(Address, u64)>, RefundReadError> {
            self.0.origin(c, t).await
        }
    }
    fn worker<'a>(
        pool: &PgPool,
        a: &'a Endpoint,
        b: &'a Endpoint,
        heads: &FinalizedHeads,
    ) -> RefundVerificationWorker<BorrowedReader<'a>, BorrowedReader<'a>> {
        RefundVerificationWorker::new(
            pool.clone(),
            Arc::new(topup::routes::RouteSet::new(vec![routes::pha()]).expect("routes")),
            BorrowedReader(&a.reader),
            BorrowedReader(&b.reader),
            RefundVerificationConfig::default(),
            heads.clone(),
        )
    }
    async fn attached(pool: &PgPool) -> Result<(Seller, String, Uuid, chrono::DateTime<Utc>)> {
        attached_transaction(pool, REFUND_TX).await
    }
    async fn attached_transaction(
        pool: &PgPool,
        hash: &str,
    ) -> Result<(Seller, String, Uuid, chrono::DateTime<Utc>)> {
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        let id = merchant.refund(deposit, "100").await?;
        merchant.mark_paid(&id, hash).await?.ok()?;
        let uuid = refund_id(&id)?;
        let time = chrono::DateTime::from_timestamp(Utc::now().timestamp(), 0).context("clock")?;
        sqlx::query("UPDATE refunds SET paid_at=$2,next_check_at=$2 WHERE id=$1")
            .bind(uuid)
            .bind(time)
            .execute(pool)
            .await?;
        Ok((merchant, id, uuid, time))
    }
    /// How many requests of `method` each endpoint got.
    fn counts(a: &Endpoint, b: &Endpoint, method: &str) -> (usize, usize) {
        (a.state.count(method), b.state.count(method))
    }
    async fn due_at(pool: &PgPool, id: Uuid, time: chrono::DateTime<Utc>) -> Result<()> {
        sqlx::query("UPDATE refunds SET next_check_at=$2 WHERE id=$1")
            .bind(id)
            .bind(time)
            .execute(pool)
            .await?;
        Ok(())
    }
    /// The sender and nonce recorded for the refund's transaction.
    async fn recorded_origin(pool: &PgPool, id: Uuid) -> Result<(Option<String>, Option<String>)> {
        let origin = sqlx::query_as("SELECT tx_from,tx_nonce::text FROM refunds WHERE id=$1");
        Ok(origin.bind(id).fetch_one(pool).await?)
    }
    /// Names [`OTHER_TX`] as the replacement of the refund's transaction.
    #[track_caller]
    fn replace(merchant: &Seller, id: &str) -> impl Future<Output = Result<Answer>> + use<> {
        let body = json!({
            "transaction_hash": REFUND_TX, "replacement_transaction_hash": OTHER_TX,
        });
        merchant
            .api
            .post(&format!("/v1/refunds/{id}/mark_paid"), &body)
    }
    async fn next(pool: &PgPool, id: Uuid) -> Result<chrono::DateTime<Utc>> {
        Ok(sql::value_for(pool, "SELECT next_check_at FROM refunds WHERE id=$1", id).await?)
    }

    #[tokio::test]
    async fn typical_refund_waits_for_published_checkpoint_and_costs_seven_calls() -> Result<()> {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (_, _, id, time) = attached(pool).await?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            a.state.receipt(REFUND_TX, 90, 100);
            b.state.receipt(REFUND_TX, 90, 100);
            let heads = test_heads(89);
            let worker = worker(pool, &a, &b, &heads);
            ensure!(worker.check_once_at(time).await? == Verification::Waiting);
            ensure!(a.state.total() == 1 && b.state.total() == 0);
            for minute in [1, 2, 5, 10, 60] {
                ensure!(
                    worker
                        .check_once_at(time + Duration::minutes(minute))
                        .await?
                        == Verification::Idle
                );
                ensure!(
                    a.state.total() == 1 && b.state.total() == 0,
                    "phase B performed RPC"
                );
            }
            heads.publish(
                1,
                topup_adapters::chain::evm::FinalizedHead { number: 90, time },
            );
            ensure!(
                worker.check_once_at(time + Duration::minutes(60)).await?
                    == Verification::Succeeded
            );
            ensure!(a.state.total() == 4 && b.state.total() == 3);
            ensure!(
                counts(&a, &b, "eth_getBlockByNumber") == (1, 1),
                "checkpoint header was reread"
            );
            ensure!(refund_status(pool, id).await? == "succeeded");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn absent_receipts_use_sixty_calls_in_first_day_and_preserve_cadence_on_restart()
    -> Result<()> {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (_, _, id, time) = attached(pool).await?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            let heads = test_heads(100);
            let mut now = time;
            let mut ticks = Vec::new();
            while now < time + Duration::days(1) {
                // Reconstructing the worker simulates a restart: all cadence state is durable.
                let worker = worker(pool, &a, &b, &heads);
                ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                ticks.push((now - time).num_minutes());
                now = next(pool, id).await?;
                ensure!(
                    worker.check_once_at(now - Duration::seconds(1)).await? == Verification::Idle
                );
            }
            ensure!(ticks.starts_with(&[
                0, 1, 2, 5, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 180
            ]));
            ensure!(
                counts(&a, &b, "eth_getTransactionReceipt") == (37, 23),
                "read {}, verify {}",
                a.state.total(),
                b.state.total()
            );
            ensure!(
                counts(&a, &b, "eth_getTransactionByHash") == (1, 1)
                    && a.state.count("eth_getBlockByNumber") == 0
            );
            let later = time + Duration::days(365);
            let worker = worker(pool, &a, &b, &heads);
            ensure!(worker.check_once_at(later).await? == Verification::Waiting);
            ensure!(
                worker.check_once_at(later + Duration::minutes(59)).await? == Verification::Idle
            );
            ensure!(
                worker.check_once_at(later + Duration::hours(6)).await? == Verification::Waiting
            );
            ensure!(refund_status(pool, id).await? == "pending");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn disagreeing_receipts_back_off_to_six_hours_and_cache_origin_once() -> Result<()> {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (_, _, id, time) = attached(pool).await?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            let heads = test_heads(100);
            a.state.receipt(REFUND_TX, 90, 100);
            b.state.receipt(REFUND_TX, 90, 101);
            let mut now = time;
            let mut checks = 0;
            while now < time + Duration::days(1) {
                let worker = worker(pool, &a, &b, &heads);
                ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                checks += 1;
                let due = next(pool, id).await?;
                ensure!(
                    due - now
                        == if checks == 1 {
                            Duration::minutes(10)
                        } else {
                            Duration::hours(1)
                        }
                );
                ensure!(
                    worker.check_once_at(due - Duration::seconds(1)).await? == Verification::Idle
                );
                now = due;
            }
            ensure!(checks == 25 && a.state.total() == 52 && b.state.total() == 51);
            ensure!(a.state.total() <= 80 && b.state.total() <= 80);
            ensure!(counts(&a, &b, "eth_getTransactionByHash") == (1, 1));
            let worker = worker(pool, &a, &b, &heads);
            ensure!(worker.check_once_at(now).await? == Verification::Waiting);
            ensure!(next(pool, id).await? - now == Duration::hours(6));
            b.state.receipt(REFUND_TX, 90, 100);
            ensure!(
                worker.check_once_at(now + Duration::hours(6)).await? == Verification::Succeeded
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn late_inclusion_and_unknown_origin_stay_within_eighty_calls_per_endpoint() -> Result<()>
    {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (_, _, id, time) = attached(pool).await?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            let heads = test_heads(100);
            a.state.forget_origin(REFUND_TX);
            b.state.forget_origin(REFUND_TX);
            let worker = worker(pool, &a, &b, &heads);
            let mut now = time;
            while now < time + Duration::hours(2) {
                ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                now = next(pool, id).await?;
            }
            a.state.receipt(REFUND_TX, 90, 100);
            b.state.receipt(REFUND_TX, 90, 101);
            while now < time + Duration::days(1) {
                ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                now = next(pool, id).await?;
            }
            ensure!(
                a.state.total() <= 80 && b.state.total() <= 80,
                "read {}, verify {}",
                a.state.total(),
                b.state.total()
            );
            ensure!(counts(&a, &b, "eth_getTransactionByHash") == (4, 4));
            ensure!(refund_status(pool, id).await? == "pending");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn hourly_verify_hint_survives_a_lagging_read_and_reorg_returns_to_checkpoint_wait()
    -> Result<()> {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (_, _, id, time) = attached(pool).await?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            let heads = test_heads(89);
            b.state.receipt(REFUND_TX, 90, 100);
            let worker = worker(pool, &a, &b, &heads);
            let mut now = time;
            while now < time + Duration::hours(1) {
                ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                now = next(pool, id).await?;
            }
            ensure!(b.state.count("eth_getTransactionReceipt") == 0);
            ensure!(worker.check_once_at(now).await? == Verification::Waiting);
            ensure!(
                b.state.count("eth_getTransactionReceipt") == 1,
                "verify did not discover the inclusion"
            );
            let count = (a.state.total(), b.state.total());
            ensure!(worker.check_once_at(now + Duration::minutes(10)).await? == Verification::Idle);
            ensure!(count == (a.state.total(), b.state.total()));
            // Both providers now have the receipt, moved by a reorg beyond the old checkpoint.
            a.state.receipt(REFUND_TX, 110, 100);
            b.state.receipt(REFUND_TX, 110, 100);
            heads.publish(
                1,
                topup_adapters::chain::evm::FinalizedHead { number: 100, time },
            );
            ensure!(
                worker.check_once_at(now + Duration::minutes(10)).await? == Verification::Waiting
            );
            let count = (a.state.total(), b.state.total());
            ensure!(worker.check_once_at(now + Duration::hours(2)).await? == Verification::Idle);
            ensure!(count == (a.state.total(), b.state.total()));
            heads.publish(
                1,
                topup_adapters::chain::evm::FinalizedHead { number: 110, time },
            );
            ensure!(
                worker.check_once_at(now + Duration::hours(2)).await? == Verification::Succeeded
            );
            ensure!(refund_status(pool, id).await? == "succeeded");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn captured_pending_origin_resolves_replacement_after_both_nodes_evict_original()
    -> Result<()> {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (merchant, id, uuid, time) = attached(pool).await?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            let heads = test_heads(100);
            let worker = worker(pool, &a, &b, &heads);
            ensure!(worker.check_once_at(time).await? == Verification::Waiting);
            let origin = recorded_origin(pool, uuid).await?;
            ensure!(origin == (Some(REFUND_SENDER.to_owned()), Some("5".to_owned())));
            for endpoint in [&a, &b] {
                endpoint.state.forget_origin(REFUND_TX);
                endpoint.state.receipt(OTHER_TX, 90, 0);
            }
            replace(&merchant, &id).await?.ok()?;
            ensure!(
                worker.check_once_at(time + Duration::minutes(1)).await? == Verification::Failed
            );
            ensure!(refund_status(pool, uuid).await? == "failed");
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn signed_original_resolves_evicted_transaction_without_origin_rpc() -> Result<()> {
        use alloy_consensus::{SignableTransaction, TxEip7702, TxEnvelope};
        use alloy_eips::eip2718::Encodable2718;
        use alloy_signer::SignerSync;
        use alloy_signer_local::PrivateKeySigner;

        support::with_database(async |database| {
            let pool = &database.app_pool;
            let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(0x55))?;
            let transaction = TxEip7702 {
                chain_id: 1,
                nonce: 5,
                ..Default::default()
            };
            let signature = signer.sign_hash_sync(&transaction.signature_hash())?;
            let envelope: TxEnvelope = transaction.into_signed(signature).into();
            let hash = format!("{:#x}", envelope.tx_hash());
            let raw = format!("0x{}", hex::encode(envelope.encoded_2718()));
            let (merchant, id, uuid, time) = attached_transaction(pool, &hash).await?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            for endpoint in [&a, &b] {
                endpoint.state.forget_origin(&hash);
            }
            let heads = test_heads(100);
            let worker = worker(pool, &a, &b, &heads);
            for minute in [0, 10, 60, 120, 180] {
                ensure!(
                    worker
                        .check_once_at(time + Duration::minutes(minute))
                        .await?
                        == Verification::Waiting
                );
            }
            ensure!(counts(&a, &b, "eth_getTransactionByHash") == (3, 3));
            let origin: Option<String> =
                sql::value_for(pool, "SELECT tx_from FROM refunds WHERE id=$1", uuid).await?;
            ensure!(origin.is_none());
            let path = format!("/v1/refunds/{id}/mark_paid");
            for bad in ["0xzz".to_owned(), format!("{raw}00")] {
                let body = merchant
                    .api
                    .post(
                        &path,
                        &json!({
                            "transaction_hash": hash, "replacement_transaction_hash": OTHER_TX,
                            "original_signed_transaction": bad,
                        }),
                    )
                    .await?
                    .expect(StatusCode::BAD_REQUEST)?
                    .body;
                ensure!(
                    body["error"]["param"] == "original_signed_transaction",
                    "{body}"
                );
            }
            // Raw proof alone cannot declare a drop, and cannot be supplied without a candidate.
            merchant
                .api
                .post(
                    &path,
                    &json!({
                        "transaction_hash": hash, "original_signed_transaction": raw,
                    }),
                )
                .await?
                .expect(StatusCode::BAD_REQUEST)?;
            let calls = (a.state.total(), b.state.total());
            let body = merchant
                .api
                .post(
                    &path,
                    &json!({
                        "transaction_hash": hash, "replacement_transaction_hash": OTHER_TX,
                        "original_signed_transaction": raw,
                    }),
                )
                .await?
                .ok()?;
            ensure!(body["status"] == "pending", "{body}");
            ensure!(
                calls == (a.state.total(), b.state.total()),
                "signed proof made RPC calls"
            );
            let origin = recorded_origin(pool, uuid).await?;
            ensure!(
                origin
                    == (
                        Some(format!("{:#x}", signer.address())),
                        Some("5".to_owned())
                    )
            );
            for endpoint in [&a, &b] {
                endpoint.state.receipt(OTHER_TX, 90, 0);
                endpoint
                    .state
                    .origin(OTHER_TX, &format!("{:#x}", signer.address()), 5);
            }
            ensure!(worker.check_once_at(time + Duration::hours(4)).await? == Verification::Failed);
            // Only the replacement's origin was fetched: the original stays evicted on both.
            ensure!(counts(&a, &b, "eth_getTransactionByHash") == (4, 4));
            let body = merchant.get(&id).await?.ok()?;
            ensure!(
                body["failure_reason"] == "transaction_dropped" && body["transaction_hash"] == hash,
                "{body}"
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn exhausted_replacement_renews_only_on_explicit_post_after_twenty_four_hours()
    -> Result<()> {
        for included in [false, true] {
            support::with_database(async |database| {
                let pool = &database.app_pool;
                let (merchant, id, uuid, time) = attached(pool).await?;
                // Model setup crossing a second boundary before the replacement POST.
                let time = time - Duration::seconds(2);
                sqlx::query("UPDATE refunds SET paid_at=$2,next_check_at=$2 WHERE id=$1")
                    .bind(uuid)
                    .bind(time)
                    .execute(pool)
                    .await?;
                replace(&merchant, &id).await?.ok()?;
                let a = Endpoint::start().await?;
                let b = Endpoint::start().await?;
                let heads = test_heads(100);
                if included {
                    a.state.receipt(OTHER_TX, 90, 0);
                    b.state.receipt(OTHER_TX, 90, 0);
                    b.state.origin(OTHER_TX, REFUND_SENDER, 6);
                }
                let worker = worker(pool, &a, &b, &heads);
                // The POST schedules against database now(), after the original paid_at.
                let mut now = next(pool, uuid).await?;
                for pass in 0..topup::refunds::MAX_REPLACEMENT_ATTEMPTS {
                    ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                    let due = next(pool, uuid).await?;
                    if included {
                        let delay = if pass == 0 {
                            Duration::minutes(10)
                        } else {
                            Duration::hours(1)
                        };
                        ensure!(due - now == delay);
                    }
                    now = due;
                }
                let calls = || (a.state.tx_calls(OTHER_TX), b.state.tx_calls(OTHER_TX));
                let exhausted = calls();
                ensure!(exhausted.0 <= 40 && exhausted.1 <= 40);
                // Newly available or repaired proof cannot refill an exhausted candidate.
                a.state.receipt(OTHER_TX, 90, 0);
                b.state.receipt(OTHER_TX, 90, 0);
                b.state.origins.lock().expect("origins").remove(OTHER_TX);
                replace(&merchant, &id).await?.ok()?;
                for _ in 0..3 {
                    ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                    now = next(pool, uuid).await?;
                }
                ensure!(calls() == exhausted, "candidate retry refilled its budget");
                ensure!(refund_status(pool, uuid).await? == "pending");
                // Even after a day, the worker cannot renew the stored epoch itself.
                sql::execute_for(
                    pool,
                    "UPDATE refunds SET replacement_started_at=now()-interval '25 hours' WHERE \
                        id=$1",
                    uuid,
                )
                .await?;
                ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                ensure!(calls() == exhausted, "automatic epoch renewal");
                let (one, two) =
                    tokio::try_join!(replace(&merchant, &id), replace(&merchant, &id))?;
                one.ok()?;
                two.ok()?;
                let (epoch, attempts, paid_at): (
                    chrono::DateTime<Utc>,
                    i16,
                    chrono::DateTime<Utc>,
                ) = sql::row_for(
                    pool,
                    "SELECT replacement_started_at,replacement_attempts,paid_at FROM refunds WHERE \
                            id=$1",
                    uuid,
                )
                .await?;
                ensure!(attempts == 0 && paid_at == time);
                let epochs: i64 = sql::value(
                    pool,
                    "SELECT count(*) FROM audit WHERE action='refund.attach_replacement'",
                )
                .await?;
                ensure!(
                    epochs == 2,
                    "concurrent POSTs renewed the epoch more than once"
                );
                replace(&merchant, &id).await?.ok()?;
                ensure!(
                    epoch
                        == sql::value_for::<chrono::DateTime<Utc>, _>(
                            pool,
                            "SELECT replacement_started_at FROM refunds WHERE id=$1",
                            uuid
                        )
                        .await?
                );
                ensure!(worker.check_once_at(now).await? == Verification::Failed);
                Ok(())
            })
            .await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn replacement_requires_dual_finalized_receipt_and_same_original_sender_and_nonce()
    -> Result<()> {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (merchant, id, uuid, _) = attached(pool).await?;
            let original: (chrono::DateTime<Utc>, String) = sql::row_for(
                pool,
                "SELECT paid_at,tx_hash FROM refunds WHERE id=$1",
                uuid,
            )
            .await?;
            let attached = replace(&merchant, &id).await?.ok()?;
            ensure!(attached["status"] == "pending", "{attached}");
            replace(&merchant, &id).await?.ok()?;
            ensure!(
                original
                    == sql::row_for::<(chrono::DateTime<Utc>, String), _>(
                        pool,
                        "SELECT paid_at,tx_hash FROM refunds WHERE id=$1",
                        uuid
                    )
                    .await?
            );
            // Attaching the candidate schedules it at database now(), after the original
            // fixture clock. Anchor subsequent checks to the persisted due time.
            let time = next(pool, uuid).await?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            let heads = test_heads(100);
            b.state.forget_origin(REFUND_TX);
            a.state.receipt(OTHER_TX, 90, 0);
            let worker = worker(pool, &a, &b, &heads);
            // Candidate known on only one source cannot release the reservation.
            ensure!(
                worker.check_once_at(time + Duration::seconds(1)).await? == Verification::Waiting
            );
            ensure!(refund_status(pool, uuid).await? == "pending");
            b.state.receipt(OTHER_TX, 90, 0);
            due_at(pool, uuid, time).await?;
            ensure!(
                worker.check_once_at(time + Duration::seconds(2)).await? == Verification::Waiting
            );
            ensure!(
                refund_status(pool, uuid).await? == "pending",
                "an unknown original origin released the reservation"
            );
            b.state.recall_origins();
            // A nonce change alone (including EIP-7702 authorization) is not replacement proof.
            b.state.origin(OTHER_TX, REFUND_SENDER, 6);
            due_at(pool, uuid, time).await?;
            ensure!(
                worker.check_once_at(time + Duration::minutes(1)).await? == Verification::Waiting
            );
            ensure!(refund_status(pool, uuid).await? == "pending");
            b.state.origin(OTHER_TX, REFUND_DESTINATION, 5);
            due_at(pool, uuid, time).await?;
            ensure!(
                worker.check_once_at(time + Duration::minutes(2)).await? == Verification::Waiting
            );
            ensure!(refund_status(pool, uuid).await? == "pending");
            b.state.origin(OTHER_TX, REFUND_SENDER, 5);
            due_at(pool, uuid, time).await?;
            ensure!(
                worker.check_once_at(time + Duration::minutes(3)).await? == Verification::Failed
            );
            let refund = merchant.get(&id).await?.ok()?;
            ensure!(
                refund["failure_reason"] == "transaction_dropped"
                    && refund["transaction_hash"] == REFUND_TX,
                "{refund}"
            );
            let replayed = replace(&merchant, &id).await?.ok()?;
            ensure!(replayed["status"] == "failed", "{replayed}");
            let events: i64 = sql::value(
                pool,
                "SELECT count(*) FROM events WHERE type='refund.failed'",
            )
            .await?;
            ensure!(events == 1 && counts(&a, &b, "eth_getTransactionCount") == (0, 0));
            Ok(())
        })
        .await
    }
}

#[tokio::test]
async fn account_refund_cap_is_atomic_across_modes_and_leaves_capacity_for_other_accounts()
-> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let one_per_account = AppState {
            max_attached_pending_refunds_per_account: NonZeroU32::MIN,
            max_attached_pending_refunds: NonZeroU32::new(3).context("three")?,
            max_refund_attachments_per_day: 10,
            ..refund_state(pool, vec![routes::pha()])
        };
        let test_api = Api::new(AppState {
            routes: api::route_set(vec![sepolia_route()]),
            ..one_per_account.clone()
        });
        let api = Api::new(one_per_account);
        let merchant = Seller::on(&api, pool, "capped-account").await?;
        let test_merchant =
            Seller::in_mode(&test_api, pool, merchant.account.clone(), false).await?;
        let live_deposit = merchant.rejected_deposit(100).await?;
        let test_deposit = test_merchant.rejected_deposit(100).await?;
        let live = merchant.refund(live_deposit, "100").await?;
        let test = test_merchant.refund(test_deposit, "100").await?;
        let (live_answer, test_answer) = tokio::join!(
            merchant.mark_paid(&live, REFUND_TX),
            test_merchant.mark_paid(&test, OTHER_TX)
        );
        let (live_answer, test_answer) = (live_answer?, test_answer?);
        let live_won = live_answer.status == StatusCode::OK;
        let (winner, loser) = if live_won {
            (live_answer, test_answer)
        } else {
            (test_answer, live_answer)
        };
        winner.ok()?;
        loser.expect(StatusCode::UNPROCESSABLE_ENTITY)?;
        let other = Seller::on(&api, pool, "other-account").await?;
        let deposit = other.rejected_deposit(100).await?;
        let id = other.refund(deposit, "100").await?;
        other.mark_paid(&id, REFUND_TX).await?.ok()?;
        let attached =
            "SELECT count(*) FROM refunds WHERE status='pending' AND tx_hash IS NOT NULL";
        ensure!(sql::count(pool, attached).await? == 2);
        // Repeating the admitted attachment needs no further capacity.
        if live_won {
            merchant.mark_paid(&live, REFUND_TX).await?.ok()?;
        } else {
            test_merchant.mark_paid(&test, OTHER_TX).await?.ok()?;
        }
        Ok(())
    })
    .await
}
