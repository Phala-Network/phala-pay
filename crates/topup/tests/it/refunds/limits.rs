//! Caps on attached refund transactions, for the operator and per account.

use super::*;

/// The error code of a refund that a cap on attached transactions refuses.
const CAP: &str = "refund_attachment_limit_exceeded";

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

/// The route fixture in test mode on Sepolia.
fn sepolia_route() -> RouteFile {
    routes::named("phala-cloud-ethereum-pha-usd", SEPOLIA, false)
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
