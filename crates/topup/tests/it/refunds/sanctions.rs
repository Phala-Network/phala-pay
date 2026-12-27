//! Refunds of deposits and to destinations a sanctions list names.

use super::*;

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
