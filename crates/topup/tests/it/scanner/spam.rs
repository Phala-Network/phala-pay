//! Transfers too small to record.

use super::*;

#[tokio::test]
async fn ignored_spam_is_aggregated_sampled_and_atomic_without_receipt_or_price_work() -> Result<()>
{
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 0).await?;
        let mut r = route();
        r.merchant.min_deposit_atomic.min = atomic(1000);
        let chain =
            scanner::chain_routes(&RouteSet::new(vec![r]).map_err(anyhow::Error::msg)?).remove(0);
        let mut read = Reader::new(140);
        let mut verify = Reader::new(140);
        for i in 0..150_u64 {
            let mut log = transfer(&address, 110);
            log.tx_hash = hash(1000 + i);
            log.log_index = i;
            log.amount = atomic(1);
            if i >= 100 {
                log.token = Address::repeat_byte(0x82);
            }
            read.logs.push(log);
        }
        verify.logs = read.logs.clone();
        scanner::coverage_once(pool, &read, &verify, &chain).await?;
        for reader in [&read, &verify] {
            ensure!(reader.receipt_reads() == 0);
        }
        let counts: (i64, i64, i64, i64) = sql::row(
            pool,
            "SELECT (SELECT count(*) FROM deposits),(SELECT count(*) FROM events), (SELECT \
                count(*) FROM ignored_transfer_totals),(SELECT count(*) FROM \
                ignored_transfer_samples)",
        )
        .await?;
        ensure!(counts == (0, 0, 2, 40), "{counts:?}");
        let totals: (String, i64) = sql::row(
            pool,
            "SELECT sum(amount_atomic)::text,sum(event_count)::bigint FROM \
            ignored_transfer_totals",
        )
        .await?;
        ensure!(totals == ("150".into(), 150));
        // Replay after restore/reissue remains idempotent, even if the former fake token now has a route.
        sql::execute_for(
            pool,
            "UPDATE addresses SET dual_covered_through=NULL,backfilled=false,\
            backfilled_through=NULL WHERE id=$1",
            address.id,
        )
        .await?;
        let mut later = route();
        later.route = "later-token".into();
        later.asset.contract = Address::repeat_byte(0x82);
        let later_chain = scanner::chain_routes(
            &RouteSet::new(vec![route(), later]).map_err(anyhow::Error::msg)?,
        )
        .remove(0);
        // Fast replay and a stale hint cannot promote finalized ignored amounts after a route/floor change.
        sql::execute(
            pool,
            "UPDATE cursors SET confirmed_block=100 WHERE chain_id=1",
        )
        .await?;
        ensure!(
            scanner::fast_once(pool, &read, &later_chain, Default::default())
                .await?
                .inserted
                == 0
        );
        let owner = db::list_scan_addresses(pool, 1).await?.remove(0);
        let mut candidate = read.logs[0].clone();
        candidate.token = route().asset.contract;
        let candidate = seed::scanned_deposit(owner.id, &candidate);
        let mut tx = pool.begin().await?;
        for evidence in [db::Evidence::Confirmed, db::Evidence::Finalized] {
            ensure!(
                db::insert_scanned_deposit_in(&mut tx, &candidate, evidence)
                    .await?
                    .is_none()
            );
        }
        tx.commit().await?;
        ensure!(deposits(pool).await? == 0);
        scanner::coverage_once(pool, &read, &verify, &later_chain).await?;
        let after: (String, i64) = sql::row(
            pool,
            "SELECT sum(amount_atomic)::text,sum(event_count)::bigint FROM \
            ignored_transfer_totals",
        )
        .await?;
        ensure!(after == totals);
        let daily: i64 = sql::value(
            pool,
            "SELECT sum(event_count)::bigint FROM ignored_transfer_daily",
        )
        .await?;
        ensure!(daily == 150);
        ensure!(read.receipt_reads() == 0);
        struct Balances;
        #[async_trait::async_trait]
        impl topup::reconciler::ReconciliationChain for Balances {
            async fn token_balances_pinned(
                &self,
                token: Address,
                addresses: &[Address],
                pin: B256,
            ) -> Result<Vec<U256>, topup::reconciler::ReconciliationError> {
                assert_eq!(pin, hash(140));
                Ok(vec![
                    U256::from(if token == Address::repeat_byte(0x82) {
                        50
                    } else {
                        100
                    });
                    addresses.len()
                ])
            }
        }
        let mut later = route();
        later.route = "later-token".into();
        later.asset.contract = Address::repeat_byte(0x82);
        let reconciler = topup::reconciler::Reconciler::with_dependencies(
            pool.clone(),
            Arc::new(RouteSet::new(vec![route(), later]).map_err(anyhow::Error::msg)?),
            std::collections::BTreeMap::from([(
                1,
                Arc::new(Balances) as Arc<dyn topup::reconciler::ReconciliationChain>,
            )]),
        );
        ensure!(
            reconciler
                .check(topup::reconciler::CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        // Diagnostic retention removes samples, never the accounting that keeps custody exact.
        sql::execute(
            &d.owner_pool,
            "UPDATE ignored_transfer_samples SET created_at=now()-interval '31 days'",
        )
        .await?;
        scanner::coverage_once(pool, &read, &verify, &later_chain).await?;
        let samples: i64 =
            sql::value(pool, "SELECT count(*) FROM ignored_transfer_samples").await?;
        ensure!(samples == 0);
        ensure!(
            reconciler
                .check(topup::reconciler::CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ignored_logs_disagreement_commits_no_accounting_or_coverage() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 0).await?;
        let mut read = Reader::new(140);
        let verify = Reader::new(140);
        let mut log = transfer(&address, 110);
        log.token = Address::repeat_byte(0x82);
        read.logs.push(log);
        ensure!(matches!(
            cover(pool, &read, &verify).await,
            Err(scanner::ScannerError::Disagreement)
        ));
        ensure!(sql::count(pool, "SELECT count(*) FROM ignored_transfer_totals").await? == 0);
        let through: Option<i64> = sql::value_for(
            pool,
            "SELECT dual_covered_through FROM addresses WHERE id=$1",
            address.id,
        )
        .await?;
        ensure!(through.is_none());
        Ok(())
    })
    .await
}
