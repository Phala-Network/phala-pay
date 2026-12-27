//! The finalized checkpoint both providers agree on.

use super::*;

#[tokio::test]
async fn forward_migration_repairs_existing_dual_cursors_and_n_minus_one_reissue() -> Result<()> {
    with_unmigrated_database(async |d| {
        let pool = &d.app_pool;
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let mut previous = sqlx::migrate::Migrator::new(directory.as_path()).await?;
        previous
            .migrations
            .to_mut()
            .retain(|migration| migration.version < 20261031000000);
        previous.run(&d.owner_pool).await?;
        // Seed the historical schema explicitly: the shared fixture writes today's quote columns.
        let (account, customer) = seed::create_account_and_customer(
            pool,
            &NewAccount::named("legacy coverage"),
            "coverage",
        )
        .await?;
        let address_id = Uuid::new_v4();
        sqlx::query(
            "WITH quote AS (\
                INSERT INTO quotes(id,account_id,livemode,customer_id,route,amount_atomic,\
                price_scaled,credit_minor,expires_at,terms,route_version,settings_revision_id) \
                SELECT $1,$2,true,$3,$4,1,100000000,1,now(),$5,1,current_revision_id \
                FROM payment_settings_state WHERE account_id=$2 AND livemode RETURNING id) \
            INSERT INTO addresses(id,account_id,livemode,chain_id,quote_id,salt,treasury,\
                address,created_block) \
                SELECT $6,$2,true,1,id,$7,$8,$9,100 FROM quote",
        )
        .bind(Uuid::new_v4())
        .bind(account.id)
        .bind(customer.id)
        .bind(route().route)
        .bind(sqlx::types::Json(seed::fixture_terms()))
        .bind(address_id)
        .bind(format!("{:#x}", B256::repeat_byte(0x11)))
        .bind(format!("{:#x}", Address::repeat_byte(0x22)))
        .bind(format!("{:#x}", Address::repeat_byte(0x33)))
        .execute(pool)
        .await?;
        let read = Reader::new(4000);
        scanner::initialize_chain(pool, 1, &read, &read).await?;
        sql::execute(
            pool,
            "UPDATE chain_coverage SET through_block=4000 WHERE \
            chain_id=1",
        )
        .await?;
        sql::execute_for(
            pool,
            "UPDATE addresses SET dual_covered_through=3009 WHERE id=$1",
            address_id,
        )
        .await?;
        sql::execute(
            pool,
            "UPDATE cursors SET scanned_block=9999,\
            scanned_block_time=to_timestamp(9999) WHERE chain_id=1",
        )
        .await?;
        sqlx::query(
            "INSERT INTO chain_coverage(chain_id,through_block,\
            through_hash,through_time) VALUES(2,222,$1,$2)",
        )
        .bind(format!("{:#x}", hash(222)))
        .bind(time(222))
        .execute(pool)
        .await?;
        db::initialize_cursor(pool, 2, 777, time(777)).await?;
        db::migrate(&d.owner_pool).await?;
        ensure!(
            compat(d).await? == (3009, None),
            "forward repair retained a cursor above dual evidence"
        );
        let empty: (i64, Option<DateTime<Utc>>) = sql::row(
            pool,
            "SELECT scanned_block,scanned_block_time FROM cursors WHERE \
            chain_id=2",
        )
        .await?;
        ensure!(
            empty == (222, None),
            "empty-chain cursor was not capped at its agreed boundary"
        );
        // Exactly the UPDATE issued by N-1; it does not know any dual column.
        sql::execute_for(
            pool,
            "UPDATE addresses SET created_block=10 WHERE id=$1",
            address_id,
        )
        .await?;
        ensure!(compat(d).await? == (9, None));
        ensure!(marker(d, address_id).await?.is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn compat_cursor_rebases_and_commits_only_the_common_dual_boundary() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        db::initialize_cursor(pool, 1, 10000, time(10000)).await?;
        let (read, mut verify) = initialized(pool, 40000).await?;
        ensure!(
            compat(d).await? == (99, Some(time(99))),
            "old N-1 cursor was not rebased"
        );
        cover(pool, &read, &verify).await?;
        cover(pool, &read, &verify).await?;
        cover(pool, &read, &verify).await?;
        ensure!(compat(d).await? == (40000, Some(time(40000))));
        let mut reissue = pool.begin().await?;
        sqlx::query("UPDATE addresses SET created_block=10 WHERE id=$1")
            .bind(address.id)
            .execute(&mut *reissue)
            .await?;
        let inside: (i64, Option<DateTime<Utc>>) =
            sqlx::query_as("SELECT scanned_block,scanned_block_time FROM cursors WHERE chain_id=1")
                .fetch_one(&mut *reissue)
                .await?;
        ensure!(
            inside == (9, None),
            "reissue did not atomically clear negative evidence"
        );
        ensure!(
            compat(d).await? == (40000, Some(time(40000))),
            "uncommitted reissue leaked"
        );
        reissue.commit().await?;
        ensure!(compat(d).await? == (9, None));
        // The partial backfill's common header must agree before any markers commit.
        verify.forged_at = Some(19209);
        ensure!(cover(pool, &read, &verify).await.is_err());
        ensure!(marker(d, address.id).await?.is_none());
        ensure!(compat(d).await? == (9, None));
        verify.forged_at = None;
        cover(pool, &read, &verify).await?;
        ensure!(marker(d, address.id).await? == Some(19209));
        ensure!(covered(pool).await? == 40000);
        ensure!(
            compat(d).await? == (19209, Some(time(19209))),
            "partial history authorized the distant chain boundary"
        );
        // N-1 may move its cursor while N is rolled back; startup must repair it again.
        sql::execute(
            pool,
            "UPDATE cursors SET scanned_block=9999,scanned_block_time=to_timestamp(9999)",
        )
        .await?;
        scanner::initialize_chain(pool, 1, &read, &verify).await?;
        ensure!(
            compat(d).await? == (19209, None),
            "existing coverage did not repair an N-1 cursor"
        );
        cover(pool, &read, &verify).await?;
        cover(pool, &read, &verify).await?;
        ensure!(compat(d).await? == (40000, Some(time(40000))));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn checkpoint_loop_advances_independently_of_failed_hourly_coverage() -> Result<()> {
    with_database(async |d| {
        use std::time::Duration;
        use tokio_util::sync::CancellationToken;
        let address = address(d, 100).await?;
        let head = Arc::new(AtomicU64::new(40_000));
        let mut read = Reader::new(40_000);
        read.live_head = Some(head.clone());
        let mut verify = Reader::new(40_000);
        verify.live_head = Some(head.clone());
        verify.error = true;
        scanner::initialize_chain(&d.app_pool, 1, &read, &verify).await?;
        let read = Arc::new(read);
        let verify = Arc::new(verify);
        let heads = scanner::FinalizedHeads::default();
        let cancel = CancellationToken::new();
        // Keep the paused runtime runnable while PostgreSQL completes real I/O; only explicit
        // advance calls below move the controlled clock.
        tokio::time::pause();
        let guard_cancel = cancel.clone();
        let guard = tokio::spawn(async move {
            while !guard_cancel.is_cancelled() {
                tokio::task::yield_now().await;
            }
        });
        let checkpoint = {
            let (pool, read, verify, heads, cancel) = (
                d.app_pool.clone(),
                read.clone(),
                verify.clone(),
                heads.clone(),
                cancel.clone(),
            );
            tokio::spawn(async move {
                scanner::checkpoint_loop(
                    &pool,
                    1,
                    (&*read, &*verify),
                    &heads,
                    || (true, true),
                    &cancel,
                )
                .await;
            })
        };
        let coverage = {
            let (pool, read, verify, cancel) = (
                d.app_pool.clone(),
                read.clone(),
                verify.clone(),
                cancel.clone(),
            );
            tokio::spawn(async move {
                scanner::coverage_loop(
                    &pool,
                    &chain(),
                    (&*read, &*verify),
                    Duration::ZERO,
                    || true,
                    &cancel,
                )
                .await;
            })
        };
        let result = async {
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            tokio::time::advance(Duration::from_millis(1)).await;
            wait_for_condition(|| {
                heads.get(1).is_some_and(|h| h.number == 40_000) && read.log_requests() > 0
            })
            .await
            .with_context(|| {
                format!(
                    "initial tick: head {:?}, requests {}, finalized reads {}",
                    heads.get(1),
                    read.log_requests(),
                    read.finalized_reads()
                )
            })?;
            for tick in 1..=36_u64 {
                tokio::time::advance(Duration::from_secs(599)).await;
                // Every prior checkpoint completed, so neither loop may run early.
                for _ in 0..20 {
                    tokio::task::yield_now().await;
                }
                ensure!(heads.get(1).context("published head")?.number == 40_000 + tick - 1);
                ensure!(read.log_requests() == usize::try_from(1 + (tick - 1) / 6)?);
                head.store(40_000 + tick, Ordering::SeqCst);
                tokio::time::advance(Duration::from_secs(1)).await;
                wait_for_condition(|| heads.get(1).is_some_and(|h| h.number == 40_000 + tick))
                    .await
                    .with_context(|| {
                        format!(
                            "checkpoint tick {tick}: published {:?}, finalized reads {}",
                            heads.get(1),
                            read.finalized_reads()
                        )
                    })?;
                if tick.is_multiple_of(6) {
                    wait_for_condition(|| {
                        read.log_requests() == usize::try_from(1 + tick / 6).unwrap()
                    })
                    .await
                    .with_context(|| {
                        format!("coverage tick {tick}: {} requests", read.log_requests())
                    })?;
                }
            }
            ensure!(
                marker(d, address.id).await?.is_none(),
                "failed coverage published negative evidence"
            );
            ensure!(
                db::chain_reads::coverage(&d.app_pool, 1)
                    .await?
                    .context("coverage")?
                    .number
                    == 99
            );
            ensure!(
                compat(d).await?.0 == 99,
                "checkpoint alone advanced the N-1 cursor"
            );
            Ok(())
        }
        .await;
        cancel.cancel();
        checkpoint.await?;
        coverage.await?;
        guard.await?;
        tokio::time::resume();
        result
    })
    .await
}

async fn wait_for_condition(condition: impl Fn() -> bool) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !condition() {
        ensure!(
            std::time::Instant::now() < deadline,
            "scheduled round did not finish"
        );
        tokio::task::yield_now().await;
    }
    Ok(())
}

#[tokio::test]
async fn ordinary_coverage_uses_the_published_checkpoint_without_advancing_it() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        address(d, 100).await?;
        let (mut read, mut verify) = initialized(pool, 4_000).await?;
        read.head = 10_000;
        verify.head = 10_000;
        let reads = (read.finalized_reads(), verify.finalized_reads());
        let stats = cover(pool, &read, &verify).await?;
        ensure!(stats.finalized == 4_000 && stats.cursor == 4_000);
        ensure!(reads == (read.finalized_reads(), verify.finalized_reads()));
        topup::checkpoint::advance(pool, 1, &read, &verify).await?;
        let stats = cover(pool, &read, &verify).await?;
        ensure!(stats.finalized == 10_000 && stats.cursor == 10_000);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn first_round_caps_future_creation_at_the_agreed_checkpoint() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 10000).await?;
        let mut read = Reader::new(100);
        let mut verify = Reader::new(100);
        let boundary = scanner::initialize_chain(pool, 1, &read, &verify).await?;
        ensure!(boundary.number == 100, "coverage started above finality");
        for reader in [&read, &verify] {
            ensure!(reader.header_reads.lock().unwrap().contains(&100));
            ensure!(!reader.header_reads.lock().unwrap().contains(&9999));
        }
        cover(pool, &read, &verify).await?;
        ensure!(marker(d, address.id).await?.is_none());
        read.head = 10100;
        verify.head = 10100;
        topup::checkpoint::advance(pool, 1, &read, &verify).await?;
        cover(pool, &read, &verify).await?;
        ensure!(
            marker(d, address.id).await? == Some(10100),
            "future address coverage stalled"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn stored_coverage_conflict_with_checkpoint_freezes_before_publication() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let (read, verify) = initialized(pool, 100).await?;
        let address = address(d, 100).await?;
        sql::execute_for(
            &d.owner_pool,
            "UPDATE chain_coverage SET through_hash=$1 WHERE chain_id=1",
            format!("{:#x}", B256::ZERO),
        )
        .await?;
        let before = db::chain_reads::coverage(pool, 1).await?;
        ensure!(matches!(
            cover(pool, &read, &verify).await,
            Err(scanner::ScannerError::Disagreement)
        ));
        ensure!(db::chain_reads::coverage(pool, 1).await? == before);
        ensure!(marker(d, address.id).await?.is_none());
        ensure!(read.log_requests() == 0);
        ensure!(verify.log_requests() == 0);
        ensure!(topup::reconciler::chain_is_blocked(pool, 1).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn checkpoint_pins_the_ahead_endpoint_and_reuses_equal_height_headers() -> Result<()> {
    with_database(async |d| {
        for (chain, a, b) in [(1, 100, 90), (2, 90, 100), (3, 100, 100)] {
            let read = Reader::new(a);
            let verify = Reader::new(b);
            let boundary = topup::checkpoint::advance(&d.app_pool, chain, &read, &verify).await?;
            ensure!(boundary.number == a.min(b) && boundary.hash == hash(a.min(b)));
            ensure!(boundary.time == time(a.min(b)));
            ensure!(read.finalized_reads() == 1);
            ensure!(verify.finalized_reads() == 1);
            ensure!(*read.header_reads.lock().unwrap() == if a > b { vec![b] } else { vec![] });
            ensure!(*verify.header_reads.lock().unwrap() == if b > a { vec![a] } else { vec![] });
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn pinned_finalized_hash_conflict_freezes_in_either_lag_direction() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        for (chain, a, b) in [(1, 100, 90), (2, 90, 100), (3, 100, 100)] {
            let mut read = Reader::new(a);
            let mut verify = Reader::new(b);
            if a > b {
                read.forged_at = Some(b);
            } else {
                verify.forged_at = Some(a);
            }
            ensure!(matches!(
                topup::checkpoint::advance(pool, chain, &read, &verify).await,
                Err(scanner::ScannerError::Disagreement)
            ));
            ensure!(db::chain_reads::checkpoint(pool, chain).await?.is_none());
            ensure!(topup::reconciler::chain_is_blocked(pool, chain).await?);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn coverage_uses_durable_lag_after_restart_and_reuses_the_checkpoint_header() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        address(d, 100).await?;
        let (read, verify) = initialized(pool, 40_000).await?;
        let first = cover(pool, &read, &verify).await?;
        ensure!(first.cursor == 19_299 && first.work_remaining);
        // New reader instances model a process restart; durable lag still selects catch-up.
        let read = Reader::new(40_000);
        let verify = Reader::new(40_000);
        let second = cover(pool, &read, &verify).await?;
        ensure!(second.cursor == 38_499 && second.work_remaining);
        for endpoint in [&read, &verify] {
            ensure!(*endpoint.header_reads.lock().unwrap() == vec![38_499]);
            endpoint.header_reads.lock().unwrap().clear();
        }
        let last = cover(pool, &read, &verify).await?;
        ensure!(last.cursor == 40_000 && !last.work_remaining);
        for endpoint in [&read, &verify] {
            ensure!(
                endpoint.header_reads.lock().unwrap().is_empty(),
                "reread stored checkpoint"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_regressed_finalized_head_is_read_once_more_and_never_freezes() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let read = Reader::new(100);
        topup::checkpoint::advance(pool, 1, &read, &Reader::new(100)).await?;
        let read = Reader::new(200);
        let verify = Reader::new(200);
        *verify.regressions.lock().unwrap() = 1;
        let boundary = topup::checkpoint::advance(pool, 1, &read, &verify).await?;
        ensure!(boundary.number == 200 && verify.finalized_reads() == 2);
        ensure!(read.finalized_reads() == 1);

        let read = Reader::new(300);
        let verify = Reader::new(300);
        *verify.regressions.lock().unwrap() = 2;
        ensure!(matches!(
            topup::checkpoint::advance(pool, 1, &read, &verify).await,
            Err(scanner::ScannerError::Endpoint {
                endpoint: "verify",
                error: ChainError::FinalizedHeadRegressed { .. }
            })
        ));
        ensure!(verify.finalized_reads() == 2);
        let stored = db::chain_reads::checkpoint(pool, 1).await?;
        ensure!(stored.context("checkpoint")?.number == 200);
        ensure!(!topup::reconciler::chain_is_blocked(pool, 1).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn checkpoint_conflict_freezes_instead_of_replacing_durable_hash() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let (read, mut verify) = initialized(pool, 100).await?;
        verify.forged_header = true;
        ensure!(
            topup::checkpoint::advance(pool, 1, &read, &verify)
                .await
                .is_err()
        );
        ensure!(db::chain_reads::checkpoint(pool, 1).await?.unwrap().hash == hash(100));
        let check = freezing_check(pool).await?;
        ensure!(check == "finalized_checkpoint_conflict");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn previous_checkpoint_is_rechecked_on_each_endpoint_before_a_new_checkpoint() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        for (chain, forge_read) in [(1, true), (8453, false)] {
            let initial = Reader::new(100);
            topup::checkpoint::advance(pool, chain, &initial, &initial).await?;
            let mut read = Reader::new(200);
            let mut verify = Reader::new(200);
            if forge_read {
                read.forged_at = Some(100);
            } else {
                verify.forged_at = Some(100);
            }
            // Both agree on the new boundary: only the previous hash re-check can catch this.
            ensure!(matches!(
                topup::checkpoint::advance(pool, chain, &read, &verify).await,
                Err(scanner::ScannerError::Disagreement)
            ));
            ensure!(
                db::chain_reads::checkpoint(pool, chain)
                    .await?
                    .unwrap()
                    .number
                    == 100
            );
            let check: String = sql::value_for(
                pool,
                "SELECT check_name FROM reconciliation_blocks WHERE chain_id=$1",
                i64::try_from(chain)?,
            )
            .await?;
            ensure!(check == "finalized_checkpoint_conflict");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn previous_checkpoint_conflict_freezes_even_when_peer_errors() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        for (chain, conflict_read) in [(1, true), (8453, false)] {
            let initial = Reader::new(100);
            topup::checkpoint::advance(pool, chain, &initial, &initial).await?;
            let mut read = Reader::new(200);
            let mut verify = Reader::new(200);
            read.forged_at = conflict_read.then_some(100);
            verify.forged_at = (!conflict_read).then_some(100);
            read.header_error = !conflict_read;
            verify.header_error = conflict_read;
            ensure!(matches!(
                topup::checkpoint::advance(pool, chain, &read, &verify).await,
                Err(scanner::ScannerError::Disagreement)
            ));
            let previous = db::chain_reads::checkpoint(pool, chain)
                .await?
                .context("checkpoint")?;
            ensure!(previous.number == 100 && previous.hash == hash(100));
            let reason: String = sql::value_for(
                pool,
                "SELECT check_name FROM reconciliation_blocks WHERE chain_id=$1",
                i64::try_from(chain)?,
            )
            .await?;
            ensure!(reason == "finalized_checkpoint_conflict");
            ensure!(*read.header_reads.lock().unwrap() == [100]);
            ensure!(*verify.header_reads.lock().unwrap() == [100]);
            ensure!(read.finalized_reads() == 0 && verify.finalized_reads() == 0);
        }
        Ok(())
    })
    .await
}
