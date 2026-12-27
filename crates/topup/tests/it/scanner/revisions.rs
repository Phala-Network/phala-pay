//! Coverage of transfers whose deposits were recorded, changed or reversed meanwhile.

use super::*;

/// An endpoint at `head` that answers for the receipt of `log`.
fn seeing(head: u64, log: &TransferLog) -> Reader {
    Reader {
        receipt: Some(log.clone()),
        ..Reader::new(head)
    }
}

fn finality_watch(pool: &PgPool, read: Reader, verify: Reader) -> FinalityWatch {
    FinalityWatch::single(pool.clone(), Arc::new(routes()), 1, read, verify)
}

/// Moves `log` to block `number`.
fn include_in(log: &mut TransferLog, number: u64) {
    log.block_number = number;
    log.block_hash = hash(number);
    log.block_time = time(number);
}

#[tokio::test]
async fn coverage_requeries_fast_inserts_after_taking_the_chain_lock() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let (mut read, mut verify) = initialized(pool, 200).await?;
        read.receipt = Some(transfer(&address, 100));
        verify.receipt = read.receipt.clone();
        read.logs_gate = Some((started.clone(), resume.clone()));
        let stale = provisional(transfer(&address, 101), &address);
        let chain = chain();
        let coverage = scanner::coverage_once(pool, &read, &verify, &chain);
        let fast = async {
            started.notified().await;
            let mut tx = pool.begin().await?;
            // The same lock the fast scanner holds for its insertion commit.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('chain:1',704202))")
                .execute(&mut *tx)
                .await?;
            resume.notify_one();
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let waiting: bool = sql::value(
                        &d.owner_pool,
                        "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype='advisory' AND NOT \
                        granted AND database=(SELECT oid FROM pg_database WHERE \
                        datname=current_database()))",
                    )
                    .await?;
                    if waiting {
                        break Ok::<_, anyhow::Error>(());
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await??;
            db::insert_scanned_deposit_in(&mut tx, &stale, db::Evidence::Confirmed).await?;
            tx.commit().await?;
            Ok::<_, anyhow::Error>(())
        };
        let (outcome, fast) = tokio::join!(coverage, fast);
        fast?;
        ensure!(
            matches!(outcome, Err(scanner::ScannerError::SnapshotChanged)),
            "concurrent fast insertion did not invalidate the RPC snapshot"
        );
        let row = only_deposit(pool).await?;
        ensure!(
            row == (101, false),
            "invalidated round changed the concurrent fast insert"
        );
        ensure!(
            marker(d, address.id).await?.is_none(),
            "invalidated round published coverage"
        );
        read.logs_gate = None;
        scanner::coverage_once(pool, &read, &verify, &chain).await?;
        let row = only_deposit(pool).await?;
        ensure!(
            row == (100, true),
            "concurrent fast insertion escaped dual verification"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn reversal_during_coverage_rpc_discards_the_snapshot_without_reinserting() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let (mut read, mut verify) = initialized(pool, 200).await?;
        let old = transfer(&address, 100);
        let id = topup_core::identity::deposit_id(1, old.tx_hash, old.receipt_log_index);
        db::commit_confirmed_scan(pool, 1, &[provisional(old.clone(), &address)], 100).await?;
        // The unresolved confirmation is owned by the watcher while coverage is in flight.
        sql::execute_for(
            pool,
            "UPDATE deposits SET first_unresolved_at=now() WHERE id=$1",
            id,
        )
        .await?;
        let before = db::chain_reads::coverage(pool, 1).await?;
        let compat_before = compat(d).await?;
        // Coverage cached the old payment, but finality sees an untracked recipient.
        read.receipt = Some(old.clone());
        verify.receipt = Some(old.clone());
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        read.receipt_gate = Some((started.clone(), resume.clone()));
        let mut canonical = old;
        canonical.to = Address::repeat_byte(0x99);
        let watch = finality_watch(pool, seeing(200, &canonical), seeing(200, &canonical));
        let chain = chain();
        let coverage = scanner::coverage_once(pool, &read, &verify, &chain);
        let reversal = async {
            started.notified().await;
            let result = watch.watch_once(1).await;
            resume.notify_one();
            ensure!(
                result?.reversed == 1,
                "concurrent finality did not reverse the payment"
            );
            Ok::<_, anyhow::Error>(())
        };
        let (outcome, reversal) = tokio::join!(coverage, reversal);
        reversal?;
        ensure!(
            matches!(outcome, Err(scanner::ScannerError::SnapshotChanged)),
            "a reversal during RPC did not discard cached evidence"
        );
        let records = deposits(pool).await?;
        ensure!(
            records == 1,
            "cached evidence reinserted a reversed payment"
        );
        ensure!(
            seed::deposit(pool, id).await?.state == topup_core::deposit::DepositState::Reversed
        );
        ensure!(
            db::chain_reads::coverage(pool, 1).await? == before,
            "invalidated round advanced coverage"
        );
        ensure!(marker(d, address.id).await?.is_none());
        let compat_after = compat(d).await?;
        ensure!(
            compat_after == compat_before,
            "invalidated round advanced the compat cursor"
        );
        // The next full round must read the now-absent receipt again on both endpoints.
        read.receipt_gate = None;
        read.receipt = None;
        verify.receipt = None;
        read.logs.clear();
        read.logs.push(transfer(&address, 100));
        scanner::coverage_once(pool, &read, &verify, &chain).await?;
        ensure!(
            read.receipt_reads() == 2 && verify.receipt_reads() == 2,
            "the next round reused invalidated receipt evidence"
        );
        ensure!(
            deposits(pool).await? == 1,
            "fresh absence reinserted a reversed payment"
        );
        ensure!(marker(d, address.id).await? == Some(200));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn fast_insert_then_reversal_during_rpc_cannot_resurrect_cached_payment() -> Result<()> {
    coverage_with_transient_reversed_history(None).await
}

#[tokio::test]
async fn fast_insert_then_reversal_during_rpc_links_changed_evidence_as_successor() -> Result<()> {
    for field in [
        "recipient",
        "block_number",
        "block_hash",
        "block_time",
        "log_index",
        "token",
        "from",
        "amount",
        "tx_from",
        "tx_nonce",
    ] {
        coverage_with_transient_reversed_history(Some(field)).await?;
    }
    Ok(())
}

async fn coverage_with_transient_reversed_history(changed: Option<&'static str>) -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let old = transfer(&address, 100);
        let id = topup_core::identity::deposit_id(1, old.tx_hash, old.receipt_log_index);
        let mut cached = old.clone();
        let recipient = if changed == Some("recipient") {
            let customer_id: Uuid = sql::value_for(
                pool,
                "SELECT customer_id FROM quotes WHERE id=$1",
                address.quote_id,
            )
            .await?;
            let recipient = seed::insert_address(pool, &NewAddress::of(customer_id, 0x88)).await?;
            sql::execute_for(
                pool,
                "UPDATE addresses SET created_block=100 WHERE id=$1",
                recipient.id,
            )
            .await?;
            recipient
        } else {
            address.clone()
        };
        match changed {
            Some("recipient") => cached.to = recipient.address,
            Some("block_number") => {
                include_in(&mut cached, 101);
            }
            Some("block_hash") => cached.block_hash = B256::repeat_byte(0xbb),
            Some("block_time") => cached.block_time = time(101),
            Some("log_index") => cached.log_index = 3,
            Some("token") => cached.token = Address::repeat_byte(0x55),
            Some("from") => cached.from = Address::repeat_byte(0x55),
            Some("amount") => cached.amount = atomic(1001),
            Some("tx_from") => cached.tx_from = Address::repeat_byte(0x55),
            Some("tx_nonce") => cached.tx_nonce = 10,
            None => {}
            _ => unreachable!("unknown evidence fixture"),
        }
        let (mut read, mut verify) = initialized(pool, 200).await?;
        // No row exists in the pre-RPC active-id snapshot.
        read.logs.push(cached.clone());
        read.receipt = Some(cached.clone());
        verify.receipt = Some(cached.clone());
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        if changed == Some("token") {
            verify.logs.push(cached.clone());
            read.logs_gate = Some((started.clone(), resume.clone()));
        } else {
            read.receipt_gate = Some((started.clone(), resume.clone()));
        }
        let mut fast_read = Reader::new(200);
        fast_read.logs.push(old.clone());
        let fast_chain = chain_at_depth(2);
        let mut removed = old;
        removed.to = Address::repeat_byte(0x99);
        let watch = finality_watch(pool, seeing(200, &removed), seeing(200, &removed));
        let chain = chain();
        let coverage = scanner::coverage_once(pool, &read, &verify, &chain);
        let concurrent = async {
            started.notified().await;
            let result = async {
                let fast =
                    scanner::fast_once(pool, &fast_read, &fast_chain, Default::default()).await?;
                ensure!(fast.inserted == 1, "fast scanner did not insert during RPC");
                // A confirmation anomaly makes this transient detected row watcher-owned S.
                sql::execute_for(
                    pool,
                    "UPDATE deposits SET first_unresolved_at=now() WHERE id=$1",
                    id,
                )
                .await?;
                ensure!(
                    watch.watch_once(1).await?.reversed == 1,
                    "finality did not reverse the transient fast insert"
                );
                Ok::<_, anyhow::Error>(())
            }
            .await;
            resume.notify_one();
            result
        };
        let (outcome, concurrent) =
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                tokio::join!(coverage, concurrent)
            })
            .await
            .context("coverage/fast/finality concurrency timed out")?;
        concurrent?;
        let stats = outcome?;
        ensure!(stats.cursor == 200 && marker(d, address.id).await? == Some(200));
        let history: Vec<(Uuid, String, i64, Option<Uuid>, bool)> = sqlx::query_as(
            "SELECT id,state,revision,replaces,dual_verified_at IS NOT NULL FROM deposits \
                    ORDER BY revision",
        )
        .fetch_all(pool)
        .await?;
        ensure!(history[0] == (id, "reversed".into(), 0, None, true));
        if changed == Some("token") {
            ensure!(
                history.len() == 1 && stats.inserted == 0,
                "unsupported successor must stay outside merchant deposits"
            );
            let amount: String = sql::value_for(
                pool,
                "SELECT amount_atomic::text FROM ignored_transfer_totals WHERE token=$1",
                format!("{:#x}", cached.token),
            )
            .await?;
            ensure!(
                amount == cached.amount.value().to_string(),
                "reversed old evidence hid the canonical token balance"
            );
            ensure!(
                read.receipt_reads() == 0,
                "unsupported successor triggered a receipt read"
            );
        } else if changed.is_none() {
            ensure!(
                history.len() == 1 && stats.inserted == 0,
                "cached evidence resurrected the already reversed payment"
            );
            ensure!(
                db::claim_deposit(pool, Uuid::new_v4()).await?.is_none(),
                "reversed evidence re-entered the credit flow"
            );
        } else {
            ensure!(history.len() == 2 && stats.inserted == 1);
            let successor = topup_core::identity::deposit_revision_id(1, cached.tx_hash, 0, 1);
            ensure!(
                history[1].0 == successor
                    && history[1].2 == 1
                    && history[1].3 == Some(id)
                    && history[1].4,
                "changed {changed:?} evidence was inserted without the reversal link"
            );
            let recorded = seed::deposit(pool, successor).await?;
            ensure!(
                recorded.address_id == recipient.id
                    && recorded.block_number == cached.block_number
                    && recorded.block_hash == cached.block_hash
                    && recorded.block_time == cached.block_time
                    && recorded.log_index == cached.log_index
                    && recorded.asset_contract == cached.token
                    && recorded.from_address == cached.from
                    && recorded.amount_atomic == cached.amount
                    && recorded.tx_from == Some(cached.tx_from)
                    && recorded.tx_nonce == Some(cached.tx_nonce)
            );
        }
        ensure!(covered(pool).await? == 200);
        ensure!(compat(d).await? == (200, Some(time(200))));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn changed_provisional_recipient_reverses_before_successor_coverage() -> Result<()> {
    for (tracked, permanent) in [(true, false), (false, false), (true, true), (false, true)] {
        with_database(async |d| {
            let pool = &d.app_pool;
            let original = address(d, 100).await?;
            let other = address(d, 100).await?;
            let (mut read, mut verify) = initialized(pool, 200).await?;
            let mut old = transfer(&original, 100);
            old.tx_hash = original.salt;
            db::commit_confirmed_scan(pool, 1, &[provisional(old.clone(), &original)], 100).await?;
            let mut canonical = old.clone();
            canonical.to = if tracked {
                other.address
            } else {
                Address::repeat_byte(0x99)
            };
            include_in(&mut canonical, 101);
            read.logs.push(canonical.clone());
            read.receipt = Some(canonical.clone());
            verify.receipt = Some(canonical.clone());
            if permanent {
                sql::execute(
                    pool,
                    "UPDATE deposits SET state='rejected',reason='out_of_bounds'",
                )
                .await?;
                ensure!(cover(pool, &read, &verify).await.is_err());
                let check = freezing_check(pool).await?;
                ensure!(
                    check == "unverified_evidence_mismatch",
                    "permanent recipient contradiction did not freeze"
                );
                return Ok(());
            }
            cover(pool, &read, &verify).await?;
            let id = topup_core::identity::deposit_id(1, old.tx_hash, 0);
            let original_row = seed::deposit(pool, id).await?;
            ensure!(original_row.state == topup_core::deposit::DepositState::Reversed);
            ensure!(marker(d, other.id).await? == Some(200));
            let watch = finality_watch(pool, read, verify);
            ensure!(watch.watch_once(1).await?.reversed == 0);
            let mut read = Reader::new(201);
            let mut verify = Reader::new(201);
            read.receipt = Some(canonical.clone());
            verify.receipt = Some(canonical);
            cover(pool, &read, &verify).await?;
            let marked: bool = sql::value_for(
                pool,
                "SELECT dual_verified_at IS NOT NULL FROM deposits WHERE id=$1",
                id,
            )
            .await?;
            ensure!(marked, "dual reversal left an unverified old revision");
            let count: i64 = sql::value_for(
                pool,
                "SELECT count(*) FROM deposits WHERE tx_hash=$1",
                format!("{:#x}", old.tx_hash),
            )
            .await?;
            ensure!(count == if tracked { 2 } else { 1 });
            let frozen = sql::count(pool, "SELECT count(*) FROM reconciliation_blocks").await? > 0;
            ensure!(!frozen, "successor falsely froze its reversed predecessor");
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn recipient_successor_and_coverage_commit_atomically_before_expiry_or_cancel() -> Result<()>
{
    for cancelled in [false, true] {
        with_database(async |d| {
            let pool = &d.app_pool;
            let original = address(d, 100).await?;
            let recipient = address(d, 100).await?;
            sqlx::query(
                "UPDATE quotes SET status='open',exposure_reserved=true,closed_at=NULL,\
                    created_at=$2,expires_at=$3,cancel_requested_at=CASE WHEN $4 THEN $3 END \
                    WHERE id=$1",
            )
            .bind(recipient.quote_id)
            .bind(time(90))
            .bind(time(150))
            .bind(cancelled)
            .execute(pool)
            .await?;
            let (mut read, mut verify) = initialized(pool, 200).await?;
            let old = transfer(&original, 100);
            db::commit_confirmed_scan(pool, 1, &[provisional(old.clone(), &original)], 100).await?;
            let mut canonical = old.clone();
            canonical.to = recipient.address;
            include_in(&mut canonical, 101);
            read.logs.push(canonical.clone());
            read.receipt = Some(canonical.clone());
            verify.receipt = Some(canonical.clone());

            let started = Arc::new(Notify::new());
            let resume = Arc::new(Notify::new());
            read.receipt_gate = Some((started.clone(), resume.clone()));
            let chain = chain();
            let coverage = scanner::coverage_once(pool, &read, &verify, &chain);
            let during_rpc = async {
                started.notified().await;
                let closed = topup::locks::expire_once(pool, &routes()).await;
                resume.notify_one();
                ensure!(
                    closed? == 0,
                    "pending RPC allowed a recipient quote to close"
                );
                Ok::<_, anyhow::Error>(())
            };
            tokio::try_join!(
                async { Ok::<_, anyhow::Error>(coverage.await?) },
                during_rpc
            )?;
            // Run expiry immediately after coverage, before the finality worker can run.
            // B's successor must already protect both expiry and cancellation here.
            ensure!(marker(d, original.id).await? == Some(200));
            ensure!(marker(d, recipient.id).await? == Some(200));
            ensure!(compat(d).await? == (200, Some(time(200))));
            ensure!(topup::locks::expire_once(pool, &routes()).await? == 0);
            let successor: (String, DateTime<Utc>, bool) = sql::row_for(
                pool,
                "SELECT state,block_time,dual_verified_at IS NOT NULL FROM deposits WHERE \
                        address_id=$1 AND state <> 'reversed'",
                recipient.id,
            )
            .await?;
            ensure!(successor == ("detected".into(), time(101), true));
            let held: bool = sql::value_for(
                pool,
                "SELECT status='open' AND exposure_reserved FROM quotes WHERE id=$1",
                recipient.quote_id,
            )
            .await?;
            ensure!(
                held,
                "recorded in-window successor lost locked-price eligibility"
            );
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn n_minus_one_unmarked_reversed_revision_does_not_freeze_its_successor() -> Result<()> {
    for marked_successor in [false, true] {
        with_database(async |d| {
            let pool = &d.app_pool;
            let original = address(d, 100).await?;
            let recipient = address(d, 100).await?;
            let (mut read, mut verify) = initialized(pool, 200).await?;
            let old = transfer(&original, 100);
            db::commit_confirmed_scan(pool, 1, &[provisional(old.clone(), &original)], 100).await?;
            // N-1 reverses without knowing the new dual marker column.
            sql::execute_for(
                pool,
                "UPDATE deposits SET state='reversed',reason=NULL WHERE tx_hash=$1",
                format!("{:#x}", old.tx_hash),
            )
            .await?;
            let mut canonical = old.clone();
            canonical.to = recipient.address;
            include_in(&mut canonical, 101);
            let mut tx = pool.begin().await?;
            let successor = db::insert_scanned_deposit_in(
                &mut tx,
                &provisional(canonical.clone(), &recipient),
                db::Evidence::Finalized,
            )
            .await?
            .unwrap();
            if marked_successor {
                sqlx::query("UPDATE deposits SET dual_verified_at=now() WHERE id=$1")
                    .bind(successor)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            read.logs.push(canonical.clone());
            read.receipt = Some(canonical.clone());
            verify.receipt = Some(canonical);
            cover(pool, &read, &verify).await?;
            let frozen = sql::count(pool, "SELECT count(*) FROM reconciliation_blocks").await? > 0;
            ensure!(!frozen, "N-1 reversed history froze the current successor");
            let old_untouched: bool = sql::value_for(
                pool,
                "SELECT state='reversed' AND dual_verified_at IS NULL FROM deposits WHERE id=$1",
                topup_core::identity::deposit_id(1, old.tx_hash, 0),
            )
            .await?;
            ensure!(old_untouched, "coverage rewrote historical N-1 evidence");
            let current: (String, bool) = sql::row_for(
                pool,
                "SELECT state,dual_verified_at IS NOT NULL FROM deposits WHERE id=$1",
                successor,
            )
            .await?;
            ensure!(current == ("detected".into(), true));
            ensure!(covered(pool).await? == 200);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn fast_and_n_minus_one_rows_are_reverified_even_if_both_logs_omit_them() -> Result<()> {
    for omitted in [true, false] {
        with_database(async |d| {
            let pool = &d.app_pool;
            let address = address(d, 100).await?;
            let log = transfer(&address, 100);
            let (mut read, mut verify) = initialized(pool, 200).await?;
            read.logs.push(log.clone());
            read.receipt = Some(log.clone());
            verify.receipt = Some(log.clone());
            let fast_chain = chain_at_depth(2);
            scanner::fast_once(pool, &read, &fast_chain, Default::default()).await?;
            let marked: bool =
                sql::value(pool, "SELECT dual_verified_at IS NOT NULL FROM deposits").await?;
            ensure!(!marked);
            // N-1 writes no new marker and may have provisional fields to correct.
            sql::execute_for(
                &d.owner_pool,
                "UPDATE deposits SET block_number=$1,block_time=to_timestamp(101),tx_nonce=10",
                if omitted { 101_i64 } else { 5000_i64 },
            )
            .await?;
            if omitted {
                read.logs.clear();
            }
            cover(pool, &read, &verify).await?;
            let row: (i64, DateTime<Utc>, String, bool) = sql::row(
                pool,
                "SELECT block_number,block_time,tx_nonce::text,dual_verified_at IS NOT NULL \
                    FROM deposits",
            )
            .await?;
            ensure!(row == (100, time(100), "9".into(), true));
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn progressed_unverified_mismatch_freezes_and_prevents_coverage_advance() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let log = transfer(&address, 100);
        let (mut read, mut verify) = initialized(pool, 200).await?;
        read.logs.push(log.clone());
        read.receipt = Some(log.clone());
        verify.receipt = Some(log);
        let fast_chain = chain_at_depth(2);
        scanner::fast_once(pool, &read, &fast_chain, Default::default()).await?;
        sql::execute(
            &d.owner_pool,
            "UPDATE deposits SET state='rejected',reason='out_of_bounds',\
            block_time=to_timestamp(101)",
        )
        .await?;
        read.logs.clear();
        ensure!(cover(pool, &read, &verify).await.is_err());
        let check = freezing_check(pool).await?;
        ensure!(check == "unverified_evidence_mismatch");
        ensure!(covered(pool).await? == 99);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn marked_reversed_revision_cannot_hide_an_unverified_current_revision() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let log = transfer(&address, 100);
        let (mut read, mut verify) = initialized(pool, 200).await?;
        read.logs.push(log.clone());
        read.receipt = Some(log.clone());
        verify.receipt = Some(log.clone());
        let fast_chain = chain_at_depth(2);
        scanner::fast_once(pool, &read, &fast_chain, Default::default()).await?;
        sql::execute(
            &d.owner_pool,
            "UPDATE deposits SET state='reversed',reason=NULL,dual_verified_at=now()",
        )
        .await?;
        let mut tx = pool.begin().await?;
        let successor = db::insert_scanned_deposit_in(
            &mut tx,
            &db::NewDeposit {
                block_time: time(101),
                is_final: true,
                ..seed::scanned_deposit(address.id, &log)
            },
            db::Evidence::Finalized,
        )
        .await?;
        ensure!(successor.is_some());
        tx.commit().await?;
        sql::execute_for(
            &d.owner_pool,
            "UPDATE deposits SET state='rejected',reason='out_of_bounds' WHERE id=$1",
            successor.unwrap(),
        )
        .await?;
        ensure!(cover(pool, &read, &verify).await.is_err());
        let check = freezing_check(pool).await?;
        ensure!(check == "unverified_evidence_mismatch");
        ensure!(covered(pool).await? == 99);
        Ok(())
    })
    .await
}
