//! What one round of coverage reads, records and commits.

use super::*;
use topup_adapters::chain::evm::FactoryOrigin;

/// F10 may put a new address's empty prefix ahead of global coverage. Its first post-issuance
/// transfer belongs to the next forward range, rather than an extra hourly backfill round.
#[tokio::test]
async fn new_issuance_ahead_of_global_coverage_is_scanned_on_the_next_round() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let (mut read, mut verify) = initialized(pool, 10).await?;
        read.head = 100;
        verify.head = 100;
        topup::checkpoint::advance(pool, 1, &read, &verify).await?;
        let address = address(d, 101).await?;
        sql::execute_for(
            pool,
            "UPDATE addresses SET dual_covered_through=100,backfilled=true,\
            backfilled_through=100 WHERE id=$1",
            address.id,
        )
        .await?;
        let post = transfer(&address, 101);
        let mut pre = transfer(&address, 99);
        pre.tx_hash = B256::repeat_byte(0xab);
        for reader in [&mut read, &mut verify] {
            reader.head = 200;
            reader.logs = vec![pre.clone(), post.clone()];
            reader.receipt = Some(post.clone());
        }
        topup::checkpoint::advance(pool, 1, &read, &verify).await?;
        let stats = cover(pool, &read, &verify).await?;
        ensure!(
            stats.inserted == 1,
            "new issuance skipped its first post-start transfer: {stats:?}"
        );
        ensure!(marker(d, address.id).await? == Some(200));
        let deposits: Vec<(i64, bool)> = sqlx::query_as(
            "SELECT block_number,dual_verified_at IS NOT NULL FROM deposits WHERE address_id=$1",
        )
        .bind(address.id)
        .fetch_all(pool)
        .await?;
        ensure!(
            deposits == [(101, true)],
            "pre-issuance transfer entered discovery: {deposits:?}"
        );
        Ok(())
    })
    .await
}

/// Unsupported tokens are still covered from issuance. Route activation must not erase that
/// history or mistake a previously recorded transfer for an unexplained custody balance.
#[tokio::test]
async fn custody_new_token_route_includes_transfers_recorded_before_route_activation() -> Result<()>
{
    struct Balance;
    #[async_trait::async_trait]
    impl topup::reconciler::ReconciliationChain for Balance {
        async fn token_balances_pinned(
            &self,
            _: Address,
            addresses: &[Address],
            pin: B256,
        ) -> Result<Vec<U256>, topup::reconciler::ReconciliationError> {
            assert_eq!(pin, hash(140));
            Ok(vec![U256::from(1_000); addresses.len()])
        }
    }
    with_database(async |d| {
        let pool = &d.app_pool;
        // Genesis discovery needs no opening snapshot; this regression also runs on #588 alone.
        let address = address(d, 0).await?;
        let mut log = transfer(&address, 110);
        log.token = Address::repeat_byte(0x82);
        let mut read = Reader::new(140);
        let mut verify = Reader::new(140);
        for reader in [&mut read, &mut verify] {
            reader.logs = vec![log.clone()];
            reader.receipt = Some(log.clone());
        }
        cover(pool, &read, &verify).await?;
        let recorded: (String, i64) = sql::row_for(
            pool,
            "SELECT amount_atomic::text,event_count FROM ignored_transfer_totals WHERE \
                    address_id=$1",
            address.id,
        )
        .await?;
        ensure!(recorded == ("1000".into(), 1));
        ensure!(read.receipt_reads() == 0 && verify.receipt_reads() == 0);
        ensure!(deposits(pool).await? == 0);
        let mut later = route();
        later.route = "later-token".into();
        later.asset.contract = log.token;
        let routes = Arc::new(RouteSet::new(vec![later]).map_err(anyhow::Error::msg)?);
        let reconciler = topup::reconciler::Reconciler::with_dependencies(
            pool.clone(),
            routes,
            std::collections::BTreeMap::from([(
                1,
                Arc::new(Balance) as Arc<dyn topup::reconciler::ReconciliationChain>,
            )]),
        );
        ensure!(
            reconciler
                .check(topup::reconciler::CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(!topup::reconciler::chain_is_blocked(pool, 1).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn canonical_records_beyond_the_round_are_deferred_then_updated() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let (mut read, mut verify) = initialized(pool, 40_000).await?;
        let old = transfer(&address, 100);
        db::commit_confirmed_scan(pool, 1, &[provisional(old, &address)], 100).await?;
        read.receipt = Some(transfer(&address, 25000));
        verify.receipt = read.receipt.clone();
        cover(pool, &read, &verify).await?;
        let row = only_deposit(pool).await?;
        ensure!(
            row == (100, false),
            "a future canonical receipt was not deferred"
        );
        // The stored block is now below the next range. Rediscovery in that range
        // admits the identity as a union candidate; coverage must not rescan old rows.
        read.logs.push(transfer(&address, 25000));
        cover(pool, &read, &verify).await?;
        let row = only_deposit(pool).await?;
        ensure!(
            row == (25000, true),
            "existing identity kept stale evidence"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn changed_address_snapshot_retries_once_immediately_with_fresh_logs() -> Result<()> {
    for changes in [1, 2] {
        with_database(async |d| {
            let pool = &d.app_pool;
            let original = address(d, 100).await?;
            let started = Arc::new(Notify::new());
            let resume = Arc::new(Notify::new());
            let (mut read, verify) = initialized(pool, 200).await?;
            read.logs_gate = Some((started.clone(), resume.clone()));
            let chain = chain();
            let coverage = scanner::coverage_round(pool, &read, &verify, &chain);
            let issuance = async {
                for attempt in 0..2 {
                    started.notified().await;
                    let changed = if attempt < changes {
                        sqlx::query("UPDATE addresses SET created_block=$2 WHERE id=$1")
                            .bind(original.id)
                            .bind(99 - i64::from(attempt))
                            .execute(pool)
                            .await
                            .map(|_| ())
                            .map_err(anyhow::Error::from)
                    } else {
                        Ok(())
                    };
                    resume.notify_one();
                    changed?;
                }
                Ok::<_, anyhow::Error>(())
            };
            let (outcome, issuance) =
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    tokio::join!(coverage, issuance)
                })
                .await
                .context("immediate snapshot retry did not finish")?;
            issuance?;
            ensure!(
                read.requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(addresses, _, _)| !addresses.is_empty())
                    .count()
                    == 2
                    && verify
                        .requests
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(addresses, _, _)| !addresses.is_empty())
                        .count()
                        == 2,
                "snapshot retry must repeat both endpoints' recipient log RPCs exactly once"
            );
            if changes == 1 {
                ensure!(
                    outcome?.cursor == 200,
                    "fresh retry did not commit immediately"
                );
                ensure!(marker(d, original.id).await? == Some(200));
            } else {
                ensure!(
                    matches!(outcome, Err(scanner::ScannerError::SnapshotChanged)),
                    "coverage retries must stop after one fresh retry"
                );
                ensure!(marker(d, original.id).await?.is_none());
            }
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn slow_rpc_does_not_hold_chain_lock_during_initialization_or_coverage() -> Result<()> {
    for initializing in [true, false] {
        with_database(async |d| {
            let pool = &d.app_pool;
            let address = address(d, 100).await?;
            let started = Arc::new(Notify::new());
            let resume = Arc::new(Notify::new());
            let (mut read, mut verify) = (Reader::new(200), Reader::new(200));
            if initializing {
                read.header_gate = Some((99, started.clone(), resume.clone()));
            } else {
                scanner::initialize_chain(pool, 1, &read, &verify).await?;
                read.logs.push(transfer(&address, 100));
                read.receipt = Some(transfer(&address, 100));
                verify.receipt = read.receipt.clone();
                read.receipt_gate = Some((started.clone(), resume.clone()));
            }
            let chain = chain();
            let scanner = async {
                if initializing {
                    scanner::initialize_chain(pool, 1, &read, &verify).await?;
                } else {
                    scanner::coverage_once(pool, &read, &verify, &chain).await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            let issuance = async {
                started.notified().await;
                let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), async {
                    let mut tx = pool.begin().await?;
                    let admitted = db::chain_reads::admit_addresses(&mut tx, 1, 1, 1000).await?;
                    tx.rollback().await?;
                    Ok::<_, sqlx::Error>(admitted)
                })
                .await;
                // Release even when a mutation causes a timeout, so DB cleanup can finish.
                resume.notify_one();
                outcome
            };
            let (scan, admission) = tokio::join!(scanner, issuance);
            scan?;
            let admitted = admission.context("slow RPC blocked the chain issuance lock")??;
            ensure!(
                admitted
                    == if initializing {
                        db::chain_reads::AddressAdmission::NotReady
                    } else {
                        db::chain_reads::AddressAdmission::Admitted
                    }
            );
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn first_scan_includes_creation_and_all_boundaries_end_at_scanned_e() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let read = Reader::new(30000);
        let verify = Reader::new(30000);
        let start = scanner::initialize_chain(pool, 1, &read, &verify).await?;
        ensure!(start.number == 99);
        let pending: Vec<_> = [19299, 19300]
            .into_iter()
            .map(|number| {
                let log = transfer(&address, number);
                db::NewPendingTransfer {
                    chain_id: 1,
                    tx_hash: hash(number),
                    receipt_log_index: 0,
                    log_index: log.log_index,
                    block_number: number,
                    block_hash: log.block_hash,
                    block_time: log.block_time,
                    address_id: address.id,
                    asset_contract: log.token,
                    from_address: log.from,
                    amount_atomic: log.amount,
                }
            })
            .collect();
        db::commit_head_scan(pool, 1, 100, 30000, &pending).await?;
        let result = cover(pool, &read, &verify).await?;
        ensure!(result.cursor == 19299 && result.finalized == 30000);
        let coverage = db::chain_reads::coverage(pool, 1).await?.unwrap();
        ensure!(
            coverage.number == 19299
                && coverage.hash == hash(19299)
                && coverage.time == time(19299)
        );
        let compat = compat(d).await?;
        ensure!(compat == (19299, Some(time(19299))));
        ensure!(marker(d, address.id).await? == Some(19299));
        let pending_blocks: Vec<i64> =
            sqlx::query_scalar("SELECT block_number FROM pending_transfers ORDER BY block_number")
                .fetch_all(pool)
                .await?;
        ensure!(pending_blocks == vec![19300]);
        for reader in [&read, &verify] {
            ensure!(
                reader
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(_, from, to)| *from == 100 && *to == 19299)
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn empty_chain_is_initialized_before_issuance_and_legacy_state_refuses_start() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let mut tx = pool.begin().await?;
        ensure!(
            db::chain_reads::admit_addresses(&mut tx, 1, 1, 1000).await?
                == db::chain_reads::AddressAdmission::NotReady
        );
        tx.rollback().await?;
        let reader = Reader::new(10000);
        scanner::initialize_chain(pool, 1, &reader, &reader).await?;
        let mut tx = pool.begin().await?;
        ensure!(
            db::chain_reads::admit_addresses(&mut tx, 1, 1, 1000).await?
                == db::chain_reads::AddressAdmission::Admitted
        );
        tx.rollback().await?;
        ensure!(covered(pool).await? == 10000);
        // N-1's recovery metadata is only read, never silently repaired by N.
        sql::execute(
            &d.owner_pool,
            "INSERT INTO rpc_chain_state(chain_id,awaiting_anchor) VALUES(1,true)",
        )
        .await?;
        ensure!(scanner::initialize_cursors(pool, &routes()).await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn union_records_an_omitted_log_once_and_marks_complete_evidence() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let log = transfer(&address, 100);
        let (mut read, mut verify) = initialized(pool, 200).await?;
        read.receipt = Some(log.clone());
        verify.receipt = Some(log.clone());
        verify.logs.push(log);
        ensure!(cover(pool, &read, &verify).await?.inserted == 1);
        ensure!(cover(pool, &read, &verify).await?.inserted == 0);
        let state = only_state(pool).await?;
        ensure!(state == ("detected".into(), true));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn request_error_or_evidence_disagreement_never_commits_coverage() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let log = transfer(&address, 100);
        let (mut read, mut verify) = initialized(pool, 200).await?;
        read.logs.push(log.clone());
        read.receipt = Some(log.clone());
        verify.receipt = Some(log.clone());
        for fault in ["request", "nonce", "time"] {
            verify.error = fault == "request";
            verify.receipt.as_mut().unwrap().tx_nonce = if fault == "nonce" { 10 } else { 9 };
            verify.receipt.as_mut().unwrap().block_time = if fault == "time" {
                time(101)
            } else {
                time(100)
            };
            ensure!(cover(pool, &read, &verify).await.is_err());
            ensure!(covered(pool).await? == 99);
            ensure!(marker(d, address.id).await?.is_none());
            ensure!(deposits(pool).await? == 0);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn coverage_leaves_out_of_range_s_and_l_deposits_to_their_claim_schedule() -> Result<()> {
    for lane in ["S", "L"] {
        with_database(async |d| {
            let pool = &d.app_pool;
            let address = address(d, 100).await?;
            let mut read = Reader::new(200);
            let mut verify = Reader::new(200);
            let log = transfer(&address, 5000);
            db::insert_deposit(pool, &provisional(log.clone(), &address)).await?;
            sql::execute_for(
                &d.owner_pool,
                "UPDATE deposits SET first_unresolved_at=CASE WHEN $1='S' THEN now() END, \
                first_slow_at=CASE WHEN $1='L' THEN now() END, \
                finality_check_at=now()+interval '1 hour'",
                lane,
            )
            .await?;
            // Even an available receipt must not tempt coverage to bypass that schedule.
            read.receipt = Some(log.clone());
            verify.receipt = Some(log.clone());
            scanner::initialize_chain(pool, 1, &read, &verify).await?;
            let before: (Option<DateTime<Utc>>, Option<DateTime<Utc>>, DateTime<Utc>) = sql::row(
                pool,
                "SELECT first_unresolved_at,first_slow_at,finality_check_at FROM deposits",
            )
            .await?;
            for _ in 0..2 {
                cover(pool, &read, &verify).await?;
            }
            for endpoint in [&read, &verify] {
                ensure!(
                    endpoint.receipt_reads() == 0,
                    "coverage read an out-of-range {lane} deposit"
                );
            }
            let after: (Option<DateTime<Utc>>, Option<DateTime<Utc>>, DateTime<Utc>) = sql::row(
                pool,
                "SELECT first_unresolved_at,first_slow_at,finality_check_at FROM deposits",
            )
            .await?;
            ensure!(
                before == after,
                "coverage changed the {lane} claim schedule"
            );
            let marked: bool =
                sql::value(pool, "SELECT dual_verified_at IS NOT NULL FROM deposits").await?;
            ensure!(!marked);
            ensure!(covered(pool).await? == 200);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn lowered_creation_clears_marker_and_backfills_before_quote_expiry() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let (read, verify) = initialized(pool, 40000).await?;
        cover(pool, &read, &verify).await?;
        cover(pool, &read, &verify).await?;
        cover(pool, &read, &verify).await?;
        sql::execute_for(
            pool,
            "UPDATE addresses SET created_block=10 WHERE id=$1",
            address.id,
        )
        .await?;
        ensure!(marker(d, address.id).await?.is_none());
        sql::execute_for(
            pool,
            "UPDATE quotes SET status='open',closed_at=NULL,exposure_reserved=true,\
            expires_at=to_timestamp(200) WHERE id=(SELECT quote_id FROM addresses WHERE \
            id=$1)",
            address.id,
        )
        .await?;
        ensure!(topup::locks::expire_once(pool, &routes()).await? == 0);
        let partial = cover(pool, &read, &verify).await?;
        ensure!(partial.backfilled_addresses == 0 && marker(d, address.id).await? == Some(19209));
        ensure!(topup::locks::expire_once(pool, &routes()).await? == 0);
        cover(pool, &read, &verify).await?;
        cover(pool, &read, &verify).await?;
        ensure!(marker(d, address.id).await? == Some(40000));
        ensure!(topup::locks::expire_once(pool, &routes()).await? == 1);
        ensure!(
            read.requests
                .lock()
                .unwrap()
                .iter()
                .any(|(_, from, to)| *from == 10 && *to == 19209)
        );
        ensure!(
            verify
                .requests
                .lock()
                .unwrap()
                .iter()
                .any(|(_, from, to)| *from == 10 && *to == 19209)
        );
        Ok(())
    })
    .await
}

/// Base makes 18,000 blocks an hour, so an hourly round of Ethereum's 19,200 could not catch up.
#[tokio::test]
async fn base_catches_up_three_hours_of_blocks_a_round() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        const BASE: u64 = 8_453;
        seed::initialize_dual_chain(pool, BASE).await?;
        let read = Reader::new(75_000);
        let verify = Reader::new(75_000);
        seed::checkpoint(pool, BASE, 75_000, time(75_000)).await?;
        let mut routes = chain();
        routes.chain.chain_id = BASE;
        let first = scanner::coverage_once(pool, &read, &verify, &routes).await?;
        ensure!(first.cursor == 57_600 && first.work_remaining);
        // One ordinary hour is above the normal limit and still completes in one round.
        let second = scanner::coverage_once(pool, &read, &verify, &routes).await?;
        ensure!(second.cursor == 75_000 && !second.work_remaining);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn caught_up_cursor_does_not_throttle_reissued_address_catch_up() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let (read, verify) = initialized(pool, 50_000).await?;
        let address = address(d, 40_000).await?;
        cover(pool, &read, &verify).await?;
        sql::execute_for(
            pool,
            "UPDATE addresses SET created_block=100 WHERE id=$1",
            address.id,
        )
        .await?;
        for endpoint in [&read, &verify] {
            endpoint.requests.lock().unwrap().clear();
        }
        let stats = cover(pool, &read, &verify).await?;
        ensure!(stats.cursor == 50_000 && marker(d, address.id).await? == Some(19_299));
        ensure!(compat(d).await? == (19_299, Some(time(19_299))));
        for endpoint in [&read, &verify] {
            ensure!(
                *endpoint.requests.lock().unwrap() == vec![(vec![address.address], 100, 19_299)]
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn intermediate_coverage_header_disagreement_does_not_commit() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let (read, mut verify) = initialized(pool, 40_000).await?;
        verify.forged_at = Some(19_299);
        ensure!(matches!(
            cover(pool, &read, &verify).await,
            Err(scanner::ScannerError::Disagreement)
        ));
        ensure!(covered(pool).await? == 99);
        ensure!(marker(d, address.id).await?.is_none());
        ensure!(read.log_requests() == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn lagging_chunk_is_bounded_and_never_bulk_marks_unscanned_addresses() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let first = address(d, 100).await?;
        let customer: Uuid = sql::value_for(
            pool,
            "SELECT customer_id FROM quotes WHERE id=(SELECT quote_id FROM addresses WHERE id=$1)",
            first.id,
        )
        .await?;
        for n in 1..=1000_u64 {
            seed::insert_address(
                pool,
                &NewAddress {
                    salt: hash(n),
                    address: Address::from_word(hash(n)),
                    ..NewAddress::of(customer, 0)
                },
            )
            .await?;
        }
        let (read, verify) = initialized(pool, 4000).await?;
        cover(pool, &read, &verify).await?;
        let marked: i64 = sql::value(
            pool,
            "SELECT count(*) FROM addresses WHERE dual_covered_through IS NOT NULL",
        )
        .await?;
        ensure!(marked == 1000);
        ensure!(
            read.requests
                .lock()
                .unwrap()
                .iter()
                .all(|(addresses, _, _)| addresses.len() <= 1000)
        );
        ensure!(
            verify
                .requests
                .lock()
                .unwrap()
                .iter()
                .all(|(addresses, _, _)| addresses.len() <= 1000)
        );
        let mut tx = pool.begin().await?;
        ensure!(
            db::chain_reads::admit_addresses(&mut tx, 1, 1, 1000).await?
                == db::chain_reads::AddressAdmission::CapacityReached
        );
        tx.rollback().await?;
        let mut tx = pool.begin().await?;
        ensure!(
            db::chain_reads::admit_addresses(&mut tx, 1, 1, 1001).await?
                == db::chain_reads::AddressAdmission::CapacityReached
        );
        ensure!(
            db::chain_reads::admit_addresses(&mut tx, 1, 1, 1002).await?
                == db::chain_reads::AddressAdmission::Admitted
        );
        ensure!(
            db::chain_reads::admit_addresses(&mut tx, 1, 2, 1002).await?
                == db::chain_reads::AddressAdmission::CapacityReached
        );
        tx.rollback().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn marked_deposits_are_skipped_but_existing_factory_records_are_always_reverified()
-> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let log = transfer(&address, 100);
        let (mut read, mut verify) = initialized(pool, 200).await?;
        read.logs.push(log.clone());
        read.receipt = Some(log.clone());
        verify.receipt = Some(log.clone());
        cover(pool, &read, &verify).await?;
        let event = FactoryLog {
            tx_hash: B256::repeat_byte(0xbb),
            log_index: 3,
            block_number: 100,
            block_hash: hash(100),
            event: topup_adapters::chain::flush::FactoryEvent::Flushed(
                topup_adapters::chain::flush::DecodedFlushed {
                    salt: address.salt,
                    forwarder: address.address,
                    treasury: address.treasury,
                    token: route().asset.contract,
                    amount: U256::from(1000),
                },
            ),
        };
        db::commit_factory_logs(pool, 1, std::slice::from_ref(&event)).await?;
        let receipt = FactoryReceipt {
            status: true,
            block_number: 100,
            block_hash: hash(100),
            block_time: time(100),
            origin: FactoryOrigin::Attributed(Address::repeat_byte(4), 9),
            logs: vec![event],
        };
        read.factory = Some(receipt.clone());
        verify.factory = Some(receipt);
        // Reissue resets the per-address marker; a verified deposit still needs no receipt call.
        sql::execute_for(
            pool,
            "UPDATE addresses SET created_block=99 WHERE id=$1",
            address.id,
        )
        .await?;
        read.receipt = None;
        verify.receipt = None;
        let before = read.receipt_reads();
        verify.factory.as_mut().unwrap().origin =
            FactoryOrigin::Attributed(Address::repeat_byte(4), 10);
        ensure!(cover(pool, &read, &verify).await.is_err());
        ensure!(marker(d, address.id).await?.is_none());
        ensure!(read.factory_reads() == 1 && verify.factory_reads() == 1);
        verify.factory = read.factory.clone();
        cover(pool, &read, &verify).await?;
        ensure!(read.receipt_reads() == before);
        let expected = BTreeSet::from([(log.tx_hash, log.block_hash, log.log_index)]);
        ensure!(read.exclusions.lock().unwrap().last() == Some(&expected));
        ensure!(verify.exclusions.lock().unwrap().last() == Some(&expected));
        ensure!(read.factory_reads() == 2 && verify.factory_reads() == 2);
        ensure!(marker(d, address.id).await? == Some(200));
        // Both endpoints agreeing on a contradiction of insert-only evidence freezes the chain.
        sql::execute_for(
            pool,
            "UPDATE addresses SET created_block=98 WHERE id=$1",
            address.id,
        )
        .await?;
        read.factory.as_mut().unwrap().logs.clear();
        verify.factory = read.factory.clone();
        ensure!(cover(pool, &read, &verify).await.is_err());
        ensure!(topup::reconciler::chain_is_blocked(pool, 1).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn identical_dual_factory_logs_skip_receipts_and_disagreement_falls_back() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let address = address(d, 100).await?;
        let event = FactoryLog {
            tx_hash: B256::repeat_byte(0xbb),
            log_index: 3,
            block_number: 100,
            block_hash: hash(100),
            event: topup_adapters::chain::flush::FactoryEvent::Flushed(
                topup_adapters::chain::flush::DecodedFlushed {
                    salt: address.salt,
                    forwarder: address.address,
                    treasury: address.treasury,
                    token: route().asset.contract,
                    amount: U256::from(1000),
                },
            ),
        };
        let (mut read, mut verify) = initialized(pool, 200).await?;
        read.factory_events = vec![event.clone()];
        verify.factory_events = read.factory_events.clone();
        cover(pool, &read, &verify).await?;
        ensure!(read.factory_reads() == 0);
        ensure!(verify.factory_reads() == 0);
        ensure!(sql::count(pool, "SELECT count(*) FROM flushed").await? == 1);
        // A changed dual response must be reconciled by independent full receipts.
        sql::execute_for(
            pool,
            "UPDATE addresses SET created_block=99 WHERE id=$1",
            address.id,
        )
        .await?;
        verify.factory_events[0].block_hash = B256::ZERO;
        let receipt = FactoryReceipt {
            status: true,
            block_number: 100,
            block_hash: hash(100),
            block_time: time(100),
            origin: FactoryOrigin::Attributed(Address::repeat_byte(4), 9),
            logs: vec![event],
        };
        read.factory = Some(receipt.clone());
        verify.factory = Some(receipt);
        cover(pool, &read, &verify).await?;
        ensure!(read.factory_reads() == 1);
        ensure!(verify.factory_reads() == 1);
        ensure!(marker(d, address.id).await? == Some(200));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn issuance_during_rpc_preserves_covered_evidence_and_defers_negative_evidence() -> Result<()>
{
    with_database(async |d| {
        let pool = &d.app_pool;
        let original = address(d, 100).await?;
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let (mut read, verify) = initialized(pool, 200).await?;
        read.logs_gate = Some((started.clone(), resume.clone()));
        let chain = chain();
        let coverage = scanner::coverage_round(pool, &read, &verify, &chain);
        let issuance = async {
            started.notified().await;
            let inserted = address(d, 100).await;
            resume.notify_one();
            let inserted = inserted?;
            sql::execute_for(
                pool,
                "UPDATE quotes SET status='open',closed_at=NULL,exposure_reserved=true,\
                expires_at=to_timestamp(150) WHERE id=(SELECT quote_id FROM addresses WHERE \
                id=$1)",
                inserted.id,
            )
            .await?;
            Ok::<_, anyhow::Error>(inserted)
        };
        let (coverage, inserted) =
            tokio::time::timeout(std::time::Duration::from_secs(15), async {
                tokio::join!(coverage, issuance)
            })
            .await
            .context("issuance discarded the covered round")?;
        coverage?;
        let inserted = inserted?;
        ensure!(marker(d, original.id).await? == Some(200));
        ensure!(marker(d, inserted.id).await?.is_none());
        ensure!(compat(d).await? == (99, None));
        ensure!(topup::locks::expire_once(pool, &routes()).await? == 0);
        ensure!(
            read.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(addresses, _, _)| !addresses.is_empty())
                .count()
                == 1,
            "uncovered issuance repeated covered RPC evidence"
        );
        read.logs_gate = None;
        scanner::coverage_once(pool, &read, &verify, &chain).await?;
        ensure!(marker(d, inserted.id).await? == Some(200));
        ensure!(compat(d).await? == (200, Some(time(200))));
        ensure!(topup::locks::expire_once(pool, &routes()).await? == 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[tracing_test::traced_test]
async fn coverage_of_fifty_thousand_addresses_has_bounded_statement_count_and_duration()
-> Result<()> {
    let mut counts = Vec::new();
    for count in [1_000, 50_000] {
        let Some((queries, elapsed)) = with_database_counted(count).await? else {
            return Ok(());
        };
        counts.push(queries);
        eprintln!(
            "coverage addresses={count} statements={queries} elapsed_ms={}",
            elapsed.as_millis()
        );
    }
    ensure!(
        counts[0] > 0 && counts[1] <= counts[0] + 4 && counts[1] <= 40,
        "coverage query count scaled with addresses: {counts:?}"
    );
    Ok(())
}

async fn with_database_counted(count: usize) -> Result<Option<(usize, std::time::Duration)>> {
    use tracing::instrument::WithSubscriber as _;
    let output = Arc::new(Mutex::new(None));
    let measured = output.clone();
    with_database(async |d| {
        let pool = &d.app_pool;
        let template = address(d, 100).await?;
        seed::clone_addresses(pool, template.id, count - 1).await?;
        let (read, verify) = initialized(pool, 200).await?;
        sql::execute(pool, "UPDATE addresses SET dual_covered_through=99").await?;
        let queries = support::queries::Queries::default();
        let start = std::time::Instant::now();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            cover(pool, &read, &verify).with_subscriber(queries.subscriber()),
        )
        .await
        .context("50k coverage exceeded 30 seconds")??;
        let elapsed = start.elapsed();
        ensure!(usize::try_from(result.backfilled_addresses)? == count);
        let marked: i64 = sql::value(
            pool,
            "SELECT count(*) FROM addresses WHERE dual_covered_through=200",
        )
        .await?;
        ensure!(usize::try_from(marked)? == count);
        *measured.lock().unwrap() = Some((queries.count(), elapsed));
        Ok(())
    })
    .await?;
    let result = output.lock().unwrap().take();
    Ok(result)
}
