//! PostgreSQL-backed reconciliation checks, repairs, freezes, and cancellation behavior.

use crate::support::server::Server;
use crate::support::sql;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use chrono::{Duration, Utc};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use topup::db::{self, Deposit, NewDeposit};
use topup::pump::{Pump, PumpConfig, RunOnceResult, Step, StepResult, StepSet};
use topup::reconciler::{
    CheckName, Reconciler, ReconciliationChain, ReconciliationError, ReconciliationReport,
    frozen_chains, hold_lease_owner_lock,
};
use topup_adapters::chain::evm::{ChainError, ChainReader, FinalizedHead, TransferLog};
use topup_core::deposit::{DepositState, StepOutcome};
use topup_core::money::AtomicAmount;
use topup_core::route::RouteFile;
use uuid::Uuid;

use crate::support;
use crate::support::routes;
use crate::support::seed::{self, NewAccount, NewAddress};

const CHAIN_ID: u64 = 31_337;

#[derive(Default)]
struct MockChain {
    finalized: AtomicU64,
    opening_header: Mutex<Option<B256>>,
    fail_opening_header: AtomicBool,
    fail_opening_balances: AtomicBool,
    opening_balances: Mutex<BTreeMap<(u64, Address), U256>>,
    opening_reads: Mutex<Vec<(B256, Vec<Address>)>>,
    header_reads: Mutex<Vec<u64>>,
    balance_delay: StdDuration,
    balance_started: Notify,
    fail_balances: AtomicBool,
    balances: Mutex<BTreeMap<Address, U256>>,
    balance_reads: Mutex<Vec<(u64, Vec<Address>)>>,
}

impl MockChain {
    fn at(finalized: u64) -> Self {
        Self {
            finalized: AtomicU64::new(finalized),
            ..Self::default()
        }
    }
}

#[async_trait]
impl ReconciliationChain for MockChain {
    async fn canonical_header(&self, number: u64) -> Result<B256, ReconciliationError> {
        self.header_reads.lock().unwrap().push(number);
        if self.fail_opening_header.load(Ordering::SeqCst) {
            return Err(ReconciliationError::Chain(
                "historical state unavailable".into(),
            ));
        }
        Ok(self
            .opening_header
            .lock()
            .unwrap()
            .unwrap_or(B256::from(U256::from(number))))
    }

    async fn token_balances_pinned(
        &self,
        _token: Address,
        addresses: &[Address],
        hash: B256,
    ) -> Result<Vec<U256>, ReconciliationError> {
        self.balance_started.notify_one();
        tokio::time::sleep(self.balance_delay).await;
        if hash != B256::repeat_byte(24) {
            self.opening_reads
                .lock()
                .unwrap()
                .push((hash, addresses.to_vec()));
            if self.fail_opening_balances.load(Ordering::SeqCst) {
                return Err(ReconciliationError::Chain(
                    "historical state unavailable".into(),
                ));
            }
            let number = u64::try_from(U256::from_be_bytes(hash.0))
                .map_err(|_| ReconciliationError::Invariant("fixture opening pin changed"))?;
            let balances = self.opening_balances.lock().unwrap();
            return Ok(addresses
                .iter()
                .map(|address| {
                    balances
                        .get(&(number, *address))
                        .copied()
                        .unwrap_or(U256::ZERO)
                })
                .collect());
        }
        let block = self.finalized.load(Ordering::SeqCst).min(140);
        self.balance_reads
            .lock()
            .unwrap()
            .push((block, addresses.to_vec()));
        if self.fail_balances.load(Ordering::SeqCst) {
            return Err(ReconciliationError::Chain(
                "balance endpoint unavailable".into(),
            ));
        }
        let balances = self.balances.lock().unwrap();
        Ok(addresses
            .iter()
            .map(|address| balances.get(address).copied().unwrap_or(U256::ZERO))
            .collect())
    }
}

struct Seed {
    address_id: Uuid,
    address: Address,
}

#[tokio::test]
async fn post_restore_refuses_to_preempt_a_running_lease_owner() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 45).await?;
        let deposit_id = seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(45, DepositState::Credited),
        )
        .await?;
        let lease_token = Uuid::new_v4();
        sqlx::query(
            "UPDATE deposits SET lease_token = $2, lease_until = now() + interval '5 \
                minutes' WHERE id = $1",
        )
        .bind(deposit_id)
        .bind(lease_token)
        .execute(&pool)
        .await?;
        let chain = Arc::new(MockChain::at(150));
        let reconciler = reconciler(&pool, route, chain)?;

        let service = hold_lease_owner_lock(&pool).await?;
        let second_service = hold_lease_owner_lock(&pool).await?;
        let refused = reconciler.post_restore_once().await;
        ensure!(matches!(
            refused,
            Err(ReconciliationError::LeaseOwnerLock(_))
        ));
        ensure!(deposit(&pool, deposit_id).await?.lease_token == Some(lease_token));
        second_service.release().await?;
        service.release().await?;

        let report = reconciler.post_restore_once().await?;
        ensure!(!report.incomplete, "restore must complete: {report:?}");
        // The round asks the product nothing and leaves the deposit to its own lease.
        ensure!(deposit(&pool, deposit_id).await?.lease_token == Some(lease_token));
        hold_lease_owner_lock(&pool).await?.release().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn losing_the_lease_owner_connection_stops_guarded_pumps() -> Result<()> {
    with_database(async |pool| {
        let shutdown = CancellationToken::new();
        let lock = hold_lease_owner_lock(&pool).await?;
        let watch = tokio::spawn(lock.watch(StdDuration::from_millis(50), shutdown.clone()));
        let calls = Arc::new(AtomicUsize::new(0));
        let step = || Box::new(AdvanceStep(Arc::clone(&calls))) as Box<dyn Step>;
        let pump = Pump::new(
            pool.clone(),
            Arc::default(),
            Arc::new(StepSet::new(step(), step())),
            PumpConfig::default(),
        )?;
        let pump_shutdown = shutdown.child_token();
        let pump_task = tokio::spawn(async move { pump.run(pump_shutdown).await });

        let terminated: bool = sql::value(
            &pool,
            r#"
            SELECT pg_terminate_backend(pid) FROM pg_locks
            WHERE locktype = 'advisory' AND mode = 'ShareLock'
              AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
            "#,
        )
        .await?;
        ensure!(terminated);
        let watched = tokio::time::timeout(StdDuration::from_secs(10), watch).await??;
        ensure!(watched.is_err());
        ensure!(shutdown.is_cancelled());
        tokio::time::timeout(StdDuration::from_secs(10), pump_task).await??;
        Ok(())
    })
    .await
}

/// Shutdown retains the lock until tasks end, even if its backend dies after cancellation.
#[tokio::test]
async fn losing_the_lock_connection_during_shutdown_does_not_hang_cleanup() -> Result<()> {
    with_database(async |pool| {
        let shutdown = CancellationToken::new();
        let lock = hold_lease_owner_lock(&pool).await?;
        let watch = tokio::spawn(lock.watch(StdDuration::from_millis(50), shutdown.clone()));
        shutdown.cancel();
        let lock = tokio::time::timeout(StdDuration::from_secs(10), watch).await???;
        let terminated: bool = sql::value(
            &pool,
            "SELECT pg_terminate_backend(pid) FROM pg_locks \
             WHERE locktype = 'advisory' AND mode = 'ShareLock' \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .await?;
        ensure!(terminated);
        ensure!(
            tokio::time::timeout(StdDuration::from_secs(10), lock.release())
                .await?
                .is_err()
        );
        tokio::time::timeout(StdDuration::from_secs(10), pool.close()).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn checks_are_independent_and_a_failed_round_recovers() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 61).await?;
        let mispriced_id = seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(61, DepositState::Confirmed).credit(101),
        )
        .await?;
        let historical_id = seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(62, DepositState::Confirmed),
        )
        .await?;
        sql::execute_for(
            &pool,
            "UPDATE deposits SET route_version = 99 WHERE id = $1",
            historical_id,
        )
        .await?;
        scanned_through(&pool, 150).await?;
        let chain = Arc::new(MockChain::at(150));
        chain.fail_balances.store(true, Ordering::SeqCst);
        let reconciler = Reconciler::with_dependencies(
            pool.clone(),
            route_set(route)?,
            BTreeMap::from([(CHAIN_ID, Arc::clone(&chain) as Arc<dyn ReconciliationChain>)]),
        );

        let failed = reconciler.run_once().await?;
        ensure!(failed.failed_checks == [CheckName::CustodyBalance]);
        ensure!(failed.findings.iter().any(|finding| {
            finding.subjects.get("deposit_id") == Some(&mispriced_id.to_string())
                && finding.expected["credit_minor"] == json!("100")
        }));
        ensure!(failed.findings.iter().any(|finding| {
            finding.subjects.get("deposit_id") == Some(&historical_id.to_string())
                && finding.observed["error"] == json!("route_version_unavailable")
        }));
        ensure!(!has_check(&failed, CheckName::AddressDerivation));

        chain.fail_balances.store(false, Ordering::SeqCst);
        let recovered = reconciler.run_once().await?;
        ensure!(recovered.succeeded());
        Ok(())
    })
    .await
}

/// Pre-issuance state is an immutable opening, while later unexplained changes still freeze.
#[tokio::test]
async fn custody_opening_accepts_prefunding_and_detects_post_issuance_anomalies() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 121).await?;
        sql::execute_for(
            &pool,
            "UPDATE addresses SET created_block=101 WHERE id=$1",
            seed.address_id,
        )
        .await?;
        // Earlier ledger rows may exist after restore/reissue; the opening already includes them.
        seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(120, DepositState::Credited)
                .block(90)
                .amount(19),
        )
        .await?;
        seed_flushed(&pool, &route, &seed, 95, 120, 2).await?;
        seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(121, DepositState::Credited)
                .block(120)
                .amount(5),
        )
        .await?;
        seed_flushed(&pool, &route, &seed, 130, 121, 3).await?;
        scanned_through(&pool, 140).await?;
        let chain = Arc::new(MockChain::at(150));
        chain
            .opening_balances
            .lock()
            .unwrap()
            .insert((100, seed.address), U256::from(7));
        chain
            .balances
            .lock()
            .unwrap()
            .insert(seed.address, U256::from(9));
        let reconciler = reconciler(&pool, route.clone(), chain.clone())?;
        ensure!(
            reconciler
                .check(CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(!topup::reconciler::chain_is_blocked(&pool, CHAIN_ID).await?);
        let evidence: (i64, String, String) = sql::row_for(
            &pool,
            "SELECT start_block,block_hash,amount_atomic::text FROM \
                custody_opening_balances WHERE address_id=$1",
            seed.address_id,
        )
        .await?;
        ensure!(
            evidence
                == (
                    101,
                    format!("{:#x}", B256::from(U256::from(100))),
                    "7".into()
                )
        );
        ensure!(chain.header_reads.lock().unwrap().as_slice() == [100, 100]);
        ensure!(chain.opening_reads.lock().unwrap().len() == 2);
        // A later-added token captures its state at the same original pin, never at activation.
        let mut later = route.clone();
        later.route = "later-opening-token".into();
        later.asset.contract = Address::repeat_byte(201);
        chain
            .balances
            .lock()
            .unwrap()
            .insert(seed.address, U256::from(7));
        let added = self::reconciler(&pool, later, chain.clone())?;
        ensure!(added.check(CheckName::CustodyBalance).await?.is_empty());
        ensure!(count(&pool, "SELECT count(*) FROM custody_opening_balances").await? == 2);
        ensure!(chain.header_reads.lock().unwrap().as_slice() == [100, 100, 100, 100]);
        // A restart never refreshes the opening to absorb a new anomaly.
        let restarted = self::reconciler(&pool, route, chain.clone())?;
        chain
            .balances
            .lock()
            .unwrap()
            .insert(seed.address, U256::from(10));
        let findings = restarted.check(CheckName::CustodyBalance).await?;
        ensure!(findings.len() == 1 && findings[0].expected["opening_atomic"] == "7");
        ensure!(topup::reconciler::chain_is_blocked(&pool, CHAIN_ID).await?);
        ensure!(chain.opening_reads.lock().unwrap().len() == 4);
        ensure!(
            sqlx::query("UPDATE custody_opening_balances SET amount_atomic=8")
                .execute(&pool)
                .await
                .is_err()
        );
        ensure!(
            sqlx::query("DELETE FROM custody_opening_balances")
                .execute(&pool)
                .await
                .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[tracing_test::traced_test]
async fn custody_opening_disagreement_and_unavailability_fail_closed_without_baselining_today()
-> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 122).await?;
        sql::execute_for(
            &pool,
            "UPDATE addresses SET created_block=101 WHERE id=$1",
            seed.address_id,
        )
        .await?;
        scanned_through(&pool, 140).await?;
        let read = Arc::new(MockChain::at(150));
        let verify = Arc::new(MockChain::at(150));
        let reconciler =
            reconciler(&pool, route, read.clone())?.with_verifiers(BTreeMap::from([(
                CHAIN_ID,
                verify.clone() as Arc<dyn ReconciliationChain>,
            )]));
        read.balances
            .lock()
            .unwrap()
            .insert(seed.address, U256::from(999));
        read.opening_balances
            .lock()
            .unwrap()
            .insert((100, seed.address), U256::from(7));
        verify
            .opening_balances
            .lock()
            .unwrap()
            .insert((100, seed.address), U256::from(8));
        for failure in [
            "balance_disagreement",
            "header_disagreement",
            "header_unavailable",
            "state_unavailable",
        ] {
            *verify.opening_header.lock().unwrap() =
                (failure == "header_disagreement").then_some(B256::ZERO);
            verify
                .fail_opening_header
                .store(failure == "header_unavailable", Ordering::SeqCst);
            verify
                .fail_opening_balances
                .store(failure == "state_unavailable", Ordering::SeqCst);
            ensure!(
                reconciler.check(CheckName::CustodyBalance).await.is_err(),
                "{failure}"
            );
            ensure!(count(&pool, "SELECT count(*) FROM custody_opening_balances").await? == 0);
            ensure!(read.balance_reads.lock().unwrap().is_empty());
            ensure!(!topup::reconciler::chain_is_blocked(&pool, CHAIN_ID).await?);
        }
        ensure!(logs_contain("TopupCustodyOpeningUnavailable"));
        ensure!(logs_contain("excluded_forwarders=1"));
        ensure!(logs_contain("tags.chain_id=31337") && logs_contain("tags.route="));
        // Manual reconciliation retries immediately after a repair, despite the durable backoff.
        verify.fail_opening_balances.store(false, Ordering::SeqCst);
        verify
            .opening_balances
            .lock()
            .unwrap()
            .insert((100, seed.address), U256::from(7));
        read.balances
            .lock()
            .unwrap()
            .insert(seed.address, U256::from(7));
        verify
            .balances
            .lock()
            .unwrap()
            .insert(seed.address, U256::from(7));
        ensure!(
            reconciler
                .check(CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(count(&pool, "SELECT count(*) FROM custody_opening_balances").await? == 1);
        // Lowering discovery start invalidates only this address's old proof, never reuses it.
        sql::execute_for(
            &pool,
            "UPDATE addresses SET created_block=91 WHERE id=$1",
            seed.address_id,
        )
        .await?;
        scanned_through(&pool, 140).await?;
        verify.fail_opening_header.store(true, Ordering::SeqCst);
        ensure!(reconciler.check(CheckName::CustodyBalance).await.is_err());
        ensure!(count(&pool, "SELECT count(*) FROM custody_opening_balances").await? == 1);
        Ok(())
    })
    .await
}

/// Openings of one chain that cannot be captured leave the other chains' openings and custody
/// comparison alone: a frozen chain is not claimed at all, and any other failure is reported.
#[tokio::test]
async fn a_chain_whose_openings_fail_does_not_hide_custody_of_a_healthy_chain() -> Result<()> {
    // Sepolia: a known test network, checked after the local chain.
    const HEALTHY: u64 = 11_155_111;
    with_database(async |pool| {
        seed::initialize_dual_chain(&pool, HEALTHY).await?;
        let (broken, mut healthy) = (route()?, route()?);
        healthy.route = "healthy-chain".into();
        healthy.chain.chain_id = HEALTHY;
        for (route, number) in [(&broken, 125), (&healthy, 126)] {
            let seed = seed_identity(&pool, route, number).await?;
            sql::execute_for(
                &pool,
                "UPDATE addresses SET created_block=101 WHERE id=$1",
                seed.address_id,
            )
            .await?;
            scanned_chain_through(&pool, route.chain.chain_id, 140).await?;
        }
        let routes = Arc::new(
            topup::routes::RouteSet::new(vec![broken, healthy]).map_err(anyhow::Error::msg)?,
        );
        let healthy_chain = Arc::new(MockChain::at(150));
        let chains = BTreeMap::from([
            (
                CHAIN_ID,
                Arc::new(MockChain::at(150)) as Arc<dyn ReconciliationChain>,
            ),
            (HEALTHY, healthy_chain.clone()),
        ]);
        let reconciler = Reconciler::with_dependencies(pool.clone(), routes, chains);
        let captured = "SELECT count(*) FROM custody_opening_balances";
        let claimed = "SELECT count(*) FROM custody_opening_jobs WHERE attempts>0";

        db::chain_reads::freeze(&pool, CHAIN_ID, "custody_balance").await?;
        // The frozen chain's openings are still missing, which the check reports.
        ensure!(reconciler.check(CheckName::CustodyBalance).await.is_err());
        ensure!(
            count(&pool, captured).await? == 1,
            "the healthy chain's opening"
        );
        ensure!(
            count(&pool, claimed).await? == 1,
            "the frozen chain was claimed"
        );

        // Lifted, but without a second endpoint: the capture itself fails, and is reported, after
        // the healthy chain's unexplained balance was found.
        sql::execute(&pool, "DELETE FROM reconciliation_blocks").await?;
        let forwarder: String = sql::value_for(
            &pool,
            "SELECT address FROM addresses WHERE chain_id=$1",
            i64::try_from(HEALTHY)?,
        )
        .await?;
        healthy_chain
            .balances
            .lock()
            .unwrap()
            .insert(forwarder.parse()?, U256::from(1));
        let reconciler = reconciler.with_verifiers(BTreeMap::from([(
            HEALTHY,
            healthy_chain as Arc<dyn ReconciliationChain>,
        )]));
        let report = reconciler.run_once().await?;
        ensure!(report.failed_checks == [CheckName::CustodyBalance]);
        ensure!(report.check_errors.len() == 1, "{:?}", report.check_errors);
        ensure!(has_check(&report, CheckName::CustodyBalance), "{report:?}");
        Ok(())
    })
    .await
}

/// The asynchronous worker groups addresses sharing an issuance checkpoint into one vector.
#[tokio::test]
async fn custody_opening_background_capture_batches_addresses_and_obeys_durable_backoff()
-> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let first = seed_identity(&pool, &route, 123).await?;
        let second = seed_identity(&pool, &route, 124).await?;
        sql::execute_for(
            &pool,
            "UPDATE addresses SET created_block=101 WHERE id=ANY($1)",
            [first.address_id, second.address_id].as_slice(),
        )
        .await?;
        scanned_through(&pool, 140).await?;
        let chain = Arc::new(MockChain::at(150));
        let reconciler = reconciler(&pool, route, chain.clone())?;
        chain.fail_opening_balances.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            let stop = CancellationToken::new();
            let task = reconciler.run_opening_loop(stop.clone());
            let wait = async {
                tokio::time::timeout(StdDuration::from_secs(10), async {
                    while count(
                        &pool,
                        "SELECT count(*) FROM custody_opening_jobs WHERE attempts=1",
                    )
                    .await?
                        != 2
                    {
                        tokio::task::yield_now().await;
                    }
                    Ok::<_, anyhow::Error>(())
                })
                .await??;
                tokio::time::sleep(StdDuration::from_millis(20)).await;
                stop.cancel();
                Ok::<_, anyhow::Error>(())
            };
            let (_, result) = tokio::join!(task, wait);
            result?;
        }
        let reads = chain.opening_reads.lock().unwrap();
        ensure!(
            reads.len() == 1,
            "restart ignored six-hour backoff: {reads:?}"
        );
        for (_, addresses) in reads.iter() {
            ensure!(
                addresses.iter().copied().collect::<BTreeSet<_>>()
                    == BTreeSet::from([first.address, second.address])
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn custody_is_checked_per_forwarder_at_the_indexed_finalized_block() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let token = route.asset.contract;
        let swept = seed_identity(&pool, &route, 71).await?;
        let unsettled = seed_identity(&pool, &route, 72).await?;
        let idle = seed_identity(&pool, &route, 73).await?;
        // Swept to zero by its ledger: still checked for an unexpected balance.
        let emptied = seed_identity(&pool, &route, 74).await?;
        seed_deposit(
            &pool,
            &route,
            &emptied,
            DepositSeed::new(75, DepositState::Swept)
                .block(100)
                .amount(250),
        )
        .await?;
        seed_flushed(&pool, &route, &emptied, 120, 4, 250).await?;
        seed_deposit(
            &pool,
            &route,
            &swept,
            DepositSeed::new(71, DepositState::Swept)
                .block(100)
                .amount(1_000),
        )
        .await?;
        // Above the checked block: neither its balance nor its deposit counts yet.
        seed_deposit(
            &pool,
            &route,
            &swept,
            DepositSeed::new(72, DepositState::Detected)
                .block(145)
                .amount(500),
        )
        .await?;
        seed_flushed(&pool, &route, &swept, 120, 3, 400).await?;
        // A reversed deposit is not in the balance.
        let reversed = seed_deposit(
            &pool,
            &route,
            &swept,
            DepositSeed::new(74, DepositState::Credited)
                .block(110)
                .amount(9),
        )
        .await?;
        sql::execute_for(
            &pool,
            "UPDATE deposits SET state = 'reversed', final_at = NULL WHERE id = $1",
            reversed,
        )
        .await?;
        // The finality watch has not settled this deposit, so its forwarder waits a round.
        let pending = seed_deposit(
            &pool,
            &route,
            &unsettled,
            DepositSeed::new(73, DepositState::Credited)
                .block(100)
                .amount(700),
        )
        .await?;
        sql::execute_for(
            &pool,
            "UPDATE deposits SET final_at = NULL WHERE id = $1",
            pending,
        )
        .await?;

        let chain = Arc::new(MockChain::at(150));
        chain
            .balances
            .lock()
            .unwrap()
            .insert(swept.address, U256::from(600_u64));
        let reconciler = reconciler(&pool, route.clone(), chain.clone())?;

        // Nothing is compared before the scanner has indexed a range.
        ensure!(
            reconciler
                .check(CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(chain.balance_reads.lock().unwrap().is_empty());

        // The scanner lags the finalized head: the check reads at the scanner's block, where every
        // transfer and factory event is indexed, including idle and emptied forwarders.
        // A forwarder with an unsettled deposit is deferred until finality resolves it.
        scanned_through(&pool, 140).await?;
        // Finality advances independently beyond coverage. This distinct hash is deliberately
        // rejected by the chain fixture: custody at it would compare unindexed state.
        db::chain_reads::advance_checkpoint(
            &pool,
            CHAIN_ID,
            db::chain_reads::Boundary {
                number: 150,
                hash: B256::repeat_byte(25),
                time: Utc::now(),
            },
        )
        .await?;
        ensure!(
            reconciler
                .check(CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        let expected = BTreeSet::from([swept.address, idle.address, emptied.address]);
        ensure!(chain.balance_reads.lock().unwrap().len() == 2);
        ensure!(
            chain
                .balance_reads
                .lock()
                .unwrap()
                .iter()
                .all(|(block, addresses)| *block == 140
                    && addresses.iter().copied().collect::<BTreeSet<_>>() == expected)
        );
        // The excluded forwarder joins the next sweep as soon as its deposit settles.
        sql::execute_for(
            &pool,
            "UPDATE deposits SET final_at = now() WHERE id = $1",
            pending,
        )
        .await?;
        chain
            .balances
            .lock()
            .unwrap()
            .insert(unsettled.address, U256::from(700));
        ensure!(
            reconciler
                .check(CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(chain.balance_reads.lock().unwrap().last().unwrap().1.len() == 4);
        ensure!(
            frozen_chains(&pool, &*route_set(route.clone())?)
                .await?
                .is_empty()
        );

        // A forwarder holding more than its deposits minus its sweeps freezes the chain.
        chain
            .balances
            .lock()
            .unwrap()
            .insert(swept.address, U256::from(601_u64));
        let findings = reconciler.check(CheckName::CustodyBalance).await?;
        ensure!(findings.len() == 1, "unexpected findings: {findings:?}");
        ensure!(findings[0].subjects["address_id"] == swept.address_id.to_string());
        ensure!(findings[0].subjects["token"] == format!("{token:#x}"));
        ensure!(findings[0].expected["deposits_atomic"] == json!("1000"));
        ensure!(findings[0].expected["flushed_atomic"] == json!("400"));
        ensure!(findings[0].observed["balance_atomic"] == json!("601"));
        ensure!(frozen_chains(&pool, &*route_set(route)?).await? == BTreeSet::from([CHAIN_ID]));
        let block: String = sql::value(
            &pool,
            "SELECT check_name FROM reconciliation_blocks WHERE block_key = 'chain:31337'",
        )
        .await?;
        ensure!(block == "custody_balance");
        // Both an address with no deposits and one swept to zero must detect missing ledger funds.
        chain.balances.lock().unwrap().extend([
            (swept.address, U256::from(600)),
            (idle.address, U256::from(7)),
            (emptied.address, U256::from(8)),
        ]);
        let findings = reconciler.check(CheckName::CustodyBalance).await?;
        ensure!(findings.len() == 2);
        for (address, deposits, flushed, balance) in [
            (idle.address_id, "0", "0", "7"),
            (emptied.address_id, "250", "250", "8"),
        ] {
            let finding = findings
                .iter()
                .find(|finding| finding.subjects["address_id"] == address.to_string())
                .context("expected-zero forwarder discrepancy was skipped")?;
            ensure!(finding.expected["deposits_atomic"] == deposits);
            ensure!(finding.expected["flushed_atomic"] == flushed);
            ensure!(finding.observed["balance_atomic"] == balance);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn custody_sweep_covers_all_forwarders_and_batches_each_route_on_both_providers() -> Result<()>
{
    use alloy::providers::bindings::IMulticall3::{Result as Call3Result, aggregate3Call};
    use alloy::sol_types::SolCall;
    use alloy_primitives::Bytes;
    use axum::extract::{Path, State};
    use axum::{Json, Router, routing::post};
    use serde_json::Value;
    use topup_adapters::chain::evm::{MULTICALL_CHUNK, MULTICALL3};

    alloy::sol! {
        function balanceOf(address owner) external view returns (uint256);
    }
    type Calls = Arc<Mutex<Vec<(String, Address, Vec<Address>)>>>;

    async fn answer(
        Path(provider): Path<String>,
        State(calls): State<Calls>,
        Json(request): Json<Value>,
    ) -> Json<Value> {
        assert_eq!(request["method"], "eth_call");
        assert_eq!(request["params"][0]["to"], json!(MULTICALL3));
        assert_eq!(
            request["params"][1],
            json!({
                "blockHash": B256::repeat_byte(24), "requireCanonical": true,
            })
        );
        let transaction = &request["params"][0];
        let input: Bytes = transaction
            .get("input")
            .or_else(|| transaction.get("data"))
            .and_then(Value::as_str)
            .unwrap()
            .parse()
            .unwrap();
        let aggregate = aggregate3Call::abi_decode(&input).unwrap();
        let token = aggregate.calls[0].target;
        assert!(
            aggregate
                .calls
                .iter()
                .all(|call| !call.allowFailure && call.target == token)
        );
        let addresses = aggregate
            .calls
            .iter()
            .map(|call| balanceOfCall::abi_decode(&call.callData).unwrap().owner)
            .collect();
        calls.lock().unwrap().push((provider, token, addresses));
        let results = aggregate
            .calls
            .iter()
            .map(|_| Call3Result {
                success: true,
                returnData: Bytes::from(U256::ZERO.to_be_bytes::<32>()),
            })
            .collect::<Vec<_>>();
        Json(json!({"jsonrpc": "2.0", "id": request["id"],
            "result": Bytes::from(aggregate3Call::abi_encode_returns(&results))}))
    }

    with_database(async |pool| {
        let first = route()?;
        let seed = seed_identity(&pool, &first, 1).await?;
        // More than one aggregate, plus an address deliberately left behind coverage.
        let count = MULTICALL_CHUNK + 1;
        sqlx::query(
            "INSERT INTO quotes SELECT copy.* FROM quotes q CROSS JOIN generate_series(1,\
            $1::bigint) g CROSS JOIN LATERAL jsonb_populate_record(NULL::quotes,\
            to_jsonb(q)||jsonb_build_object('id',lpad(to_hex(g),32,'0')::uuid,\
            'idempotency_key',NULL,'client_secret_hash',NULL)) copy WHERE q.id=(SELECT \
            quote_id FROM addresses WHERE id=$2)",
        )
        .bind(i64::try_from(count)?)
        .bind(seed.address_id)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO addresses SELECT copy.* FROM addresses a CROSS JOIN \
            generate_series(1,$1::bigint) g CROSS JOIN LATERAL \
            jsonb_populate_record(NULL::addresses,to_jsonb(a)||jsonb_build_object('id',\
            lpad(to_hex(g),32,'0')::uuid,'quote_id',lpad(to_hex(g),32,'0')::uuid,\
            'address','0x'||lpad(to_hex(g),40,'0'),'salt','0x'||lpad(to_hex(g),64,'0'))) \
            copy WHERE a.id=$2",
        )
        .bind(i64::try_from(count)?)
        .bind(seed.address_id)
        .execute(&pool)
        .await?;
        scanned_through(&pool, 140).await?;
        sql::execute_for(
            &pool,
            "UPDATE addresses SET dual_covered_through=NULL WHERE id=$1",
            seed.address_id,
        )
        .await?;
        // A stale cursor from the old implementation must never skip the first page.
        sqlx::query(
            "INSERT INTO reconciliation_work_cursors(check_name,chain_id,last_id) \
            VALUES($1,$2,$3)",
        )
        .bind(format!("custody:{:#x}", first.asset.contract))
        .bind(i64::try_from(CHAIN_ID)?)
        .bind(Uuid::from_u128(500))
        .execute(&pool)
        .await?;
        let mut second = first.clone();
        second.route = "second-custody-token".into();
        second.asset.contract = Address::repeat_byte(201);
        let tokens = [first.asset.contract, second.asset.contract];
        let routes = Arc::new(
            topup::routes::RouteSet::new(vec![first, second]).map_err(anyhow::Error::msg)?,
        );
        let calls = Calls::default();
        let api = Router::new().route("/{provider}", post(answer));
        let node = Server::start(api.with_state(calls.clone())).await?;
        let read = Arc::new(node.reader("/read")?);
        let verify = Arc::new(node.reader("/verify")?);
        let reconciler = Reconciler::with_dependencies(
            pool.clone(),
            routes,
            BTreeMap::from([(CHAIN_ID, read as Arc<dyn ReconciliationChain>)]),
        )
        .with_verifiers(BTreeMap::from([(
            CHAIN_ID,
            verify as Arc<dyn ReconciliationChain>,
        )]));
        let result = reconciler.check(CheckName::CustodyBalance).await;
        ensure!(result?.is_empty());
        let calls = calls.lock().unwrap();
        ensure!(calls.len() == 2 * tokens.len() * count.div_ceil(MULTICALL_CHUNK));
        let expected = (1..=count)
            .map(|number| Address::from_word(B256::from(U256::from(number).to_be_bytes::<32>())))
            .collect::<BTreeSet<_>>();
        for provider in ["read", "verify"] {
            for token in tokens {
                let batches = calls
                    .iter()
                    .filter(|(role, asset, _)| role == provider && *asset == token)
                    .map(|(_, _, addresses)| addresses)
                    .collect::<Vec<_>>();
                ensure!(
                    batches.iter().map(|batch| batch.len()).collect::<Vec<_>>()
                        == [MULTICALL_CHUNK, 1]
                );
                ensure!(
                    batches
                        .iter()
                        .flat_map(|batch| batch.iter().copied())
                        .collect::<BTreeSet<_>>()
                        == expected
                );
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[tracing_test::traced_test]
async fn custody_alerts_on_overdue_unsettled_exclusions_with_a_route_count() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let first = seed_identity(&pool, &route, 91).await?;
        let second = seed_identity(&pool, &route, 92).await?;
        for (address, number) in [(&first, 91), (&second, 92), (&first, 93)] {
            let deposit = seed_deposit(
                &pool,
                &route,
                address,
                DepositSeed::new(number, DepositState::Credited).block(100),
            )
            .await?;
            sql::execute_for(
                &pool,
                "UPDATE deposits SET final_at=NULL,created_at=now()-interval '2 hours' WHERE id=$1",
                deposit,
            )
            .await?;
        }
        scanned_through(&pool, 140).await?;
        let chain = Arc::new(MockChain::at(150));
        let reconciler = reconciler(&pool, route, chain.clone())?;
        ensure!(
            reconciler
                .check(CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(
            !logs_contain("TopupCustodyCoverageIncomplete"),
            "default 24 h bound alerted too early"
        );
        let reconciler =
            reconciler.with_custody_unsettled_alert_after(StdDuration::from_secs(3_600))?;
        ensure!(
            reconciler
                .check(CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(logs_contain("TopupCustodyCoverageIncomplete"));
        ensure!(
            logs_contain("excluded_forwarders=2"),
            "multiple deposits duplicated a forwarder"
        );
        ensure!(logs_contain("unsettled_after_s=3600"));
        ensure!(logs_contain("tags.chain_id=31337") && logs_contain("tags.route="));
        ensure!(chain.balance_reads.lock().unwrap().is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn custody_requires_full_dual_balance_agreement_even_when_read_matches() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let first = seed_identity(&pool, &route, 81).await?;
        let second = seed_identity(&pool, &route, 82).await?;
        seed_deposit(
            &pool,
            &route,
            &first,
            DepositSeed::new(81, DepositState::Credited)
                .block(100)
                .amount(100),
        )
        .await?;
        seed_deposit(
            &pool,
            &route,
            &second,
            DepositSeed::new(82, DepositState::Credited)
                .block(100)
                .amount(200),
        )
        .await?;
        scanned_through(&pool, 140).await?;
        let read = Arc::new(MockChain::at(150));
        let verify = Arc::new(MockChain::at(150));
        for reader in [&read, &verify] {
            reader.balances.lock().unwrap().extend([
                (first.address, U256::from(100)),
                (second.address, U256::from(200)),
            ]);
        }
        let check = reconciler(&pool, route.clone(), read.clone())?.with_verifiers(BTreeMap::from(
            [(CHAIN_ID, verify.clone() as Arc<dyn ReconciliationChain>)],
        ));
        // The first entry agrees; the second does not. A matching read vector cannot clear it.
        verify
            .balances
            .lock()
            .unwrap()
            .insert(second.address, U256::from(201));
        ensure!(
            check.check(CheckName::CustodyBalance).await.is_err(),
            "read-only agreement reported clean custody"
        );
        ensure!(
            frozen_chains(&pool, &*route_set(route.clone())?)
                .await?
                .is_empty()
        );
        verify.fail_balances.store(true, Ordering::SeqCst);
        ensure!(
            check.check(CheckName::CustodyBalance).await.is_err(),
            "an unavailable verifier reported clean custody"
        );
        ensure!(
            frozen_chains(&pool, &*route_set(route.clone())?)
                .await?
                .is_empty()
        );
        verify.fail_balances.store(false, Ordering::SeqCst);
        verify
            .balances
            .lock()
            .unwrap()
            .insert(second.address, U256::from(200));
        ensure!(check.check(CheckName::CustodyBalance).await?.is_empty());
        ensure!(
            verify.balance_reads.lock().unwrap().len() == 3,
            "a clean ledger skipped independent balances"
        );
        read.balances
            .lock()
            .unwrap()
            .insert(first.address, U256::from(101));
        ensure!(check.check(CheckName::CustodyBalance).await.is_err());
        ensure!(
            frozen_chains(&pool, &*route_set(route.clone())?)
                .await?
                .is_empty()
        );
        verify
            .balances
            .lock()
            .unwrap()
            .insert(first.address, U256::from(101));
        ensure!(check.check(CheckName::CustodyBalance).await?.len() == 1);
        ensure!(frozen_chains(&pool, &*route_set(route)?).await? == BTreeSet::from([CHAIN_ID]));
        Ok(())
    })
    .await
}

/// Local derivations are cached only while the stored inputs remain unchanged.
#[tokio::test]
async fn local_derivation_detects_a_changed_database_address_and_freezes() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 92).await?;
        // No RPC adapter is available: this check must depend only on reviewed contract data.
        let reconciler =
            Reconciler::with_dependencies(pool.clone(), route_set(route.clone())?, BTreeMap::new());
        ensure!(
            reconciler
                .check(CheckName::AddressDerivation)
                .await?
                .is_empty()
        );
        ensure!(
            reconciler
                .check(CheckName::AddressDerivation)
                .await?
                .is_empty()
        );

        // A changed row is locally derived again; the DB mismatch still freezes the chain.
        sqlx::query("UPDATE addresses SET address = $2 WHERE id = $1")
            .bind(seed.address_id)
            .bind(format!("{:#x}", Address::repeat_byte(0x93)))
            .execute(&pool)
            .await?;
        let findings = reconciler.check(CheckName::AddressDerivation).await?;
        ensure!(findings.len() == 1, "unexpected findings: {findings:?}");
        ensure!(frozen_chains(&pool, &*route_set(route)?).await? == BTreeSet::from([CHAIN_ID]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn only_chain_checks_freeze_and_findings_are_idempotent() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 91).await?;
        seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(91, DepositState::Confirmed).credit(101),
        )
        .await?;
        let chain = Arc::new(MockChain::at(0));
        sqlx::query("UPDATE addresses SET address=$2 WHERE id=$1")
            .bind(seed.address_id)
            .bind(format!("{:#x}", Address::repeat_byte(99)))
            .execute(&pool)
            .await?;
        let reconciler = Reconciler::with_dependencies(
            pool.clone(),
            route_set(route)?,
            BTreeMap::from([(CHAIN_ID, Arc::clone(&chain) as Arc<dyn ReconciliationChain>)]),
        );
        let first = reconciler.run_once().await?;
        ensure!(has_check(&first, CheckName::CreditRecomputation));
        ensure!(has_check(&first, CheckName::AddressDerivation));
        ensure!(!first.incomplete);
        let count_after_first =
            count(&pool, "SELECT count(*) FROM reconciliation_findings").await?;
        let audit_after_first = count(
            &pool,
            "SELECT count(*) FROM audit WHERE action = 'reconciliation_mismatch'",
        )
        .await?;
        let _ = reconciler.run_once().await?;
        ensure!(
            count(&pool, "SELECT count(*) FROM reconciliation_findings").await?
                == count_after_first
        );
        ensure!(
            count(
                &pool,
                "SELECT count(*) FROM audit WHERE action = 'reconciliation_mismatch'",
            )
            .await?
                == audit_after_first
        );
        let scopes: Vec<String> =
            sqlx::query_scalar("SELECT scope FROM reconciliation_blocks ORDER BY scope")
                .fetch_all(&pool)
                .await?;
        // A credit mismatch is reported; only a chain check freezes, as nothing is sent.
        ensure!(scopes == ["chain"]);

        // Lifting is manual: a lifted block whose mismatch still reproduces is written again by
        // the next round.
        sql::execute(&pool, "DELETE FROM reconciliation_blocks").await?;
        let _ = reconciler.run_once().await?;
        let scopes: Vec<String> =
            sqlx::query_scalar("SELECT scope FROM reconciliation_blocks ORDER BY scope")
                .fetch_all(&pool)
                .await?;
        // A credit mismatch is reported; only a chain check freezes, as nothing is sent.
        ensure!(scopes == ["chain"]);
        Ok(())
    })
    .await
}

struct AdvanceStep(Arc<AtomicUsize>);

#[async_trait]
impl Step for AdvanceStep {
    async fn run(&self, _deposit: &Deposit) -> StepResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        StepResult::new(StepOutcome::Advance, json!({"outcome": "advance"}))
    }
}

struct UnreachableReader;

impl ChainReader for UnreachableReader {
    async fn factory_logs(
        &self,
        _factory: Address,
        _forwarders: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<topup_adapters::chain::evm::FactoryLog>, ChainError> {
        Err(ChainError::Rpc("unreachable"))
    }

    async fn finalized_head(&self) -> Result<FinalizedHead, ChainError> {
        Err(ChainError::Rpc("unreachable"))
    }

    async fn transfer_logs_to(
        &self,
        _addresses: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<TransferLog>, ChainError> {
        Err(ChainError::Rpc("unreachable"))
    }

    async fn confirmation_heads(
        &self,
        _confirmations: topup_core::route::Confirmations,
    ) -> Result<topup_core::route::ChainHeads, ChainError> {
        Err(ChainError::Rpc("unreachable"))
    }

    async fn receipt_transfer(
        &self,
        _tx_hash: B256,
        _receipt_log_index: u64,
    ) -> Result<topup_adapters::chain::evm::ReceiptLookup, ChainError> {
        Err(ChainError::Rpc("unreachable"))
    }

    async fn nonce_at(&self, _account: Address, _block: u64) -> Result<u64, ChainError> {
        Err(ChainError::Rpc("unreachable"))
    }
}

#[tokio::test]
async fn frozen_chain_gates_startup_pumps_and_scanner() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 101).await?;
        let deposit_id = seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(101, DepositState::Detected),
        )
        .await?;
        // An unfinalized detected row is pump-owned; legacy final markers are watcher-owned.
        sql::execute_for(
            &pool,
            "UPDATE deposits SET final_at=NULL WHERE id=$1",
            deposit_id,
        )
        .await?;
        ensure!(
            frozen_chains(&pool, &*route_set(route.clone())?)
                .await?
                .is_empty()
        );
        sql::execute(
            &pool,
            r#"
            INSERT INTO reconciliation_blocks (block_key, scope, chain_id, check_name, reason)
            VALUES ('chain:31337', 'chain', 31337, 'address_derivation', 'test freeze')
            "#,
        )
        .await?;
        ensure!(
            frozen_chains(&pool, &*route_set(route.clone())?).await? == BTreeSet::from([CHAIN_ID])
        );

        let calls = Arc::new(AtomicUsize::new(0));
        let step = || Box::new(AdvanceStep(Arc::clone(&calls))) as Box<dyn Step>;
        let pump = Pump::new(
            pool.clone(),
            Arc::default(),
            Arc::new(StepSet::new(step(), step())),
            PumpConfig::default(),
        )?;
        ensure!(pump.run_once().await? == RunOnceResult::Applied { deposit_id });
        ensure!(calls.load(Ordering::SeqCst) == 0);
        let waiting = deposit(&pool, deposit_id).await?;
        ensure!(waiting.state == DepositState::Detected);
        ensure!(waiting.next_attempt_at > Utc::now());
        let reason: Option<String> = sql::value_for(
            &pool,
            "SELECT evidence->>'reason' FROM transitions WHERE deposit_id = $1 ORDER BY \
                created_at DESC LIMIT 1",
            deposit_id,
        )
        .await?;
        ensure!(reason.as_deref() == Some("chain_frozen"));

        let scanner_routes = topup::scanner::chain_routes(&*route_set(route)?);
        ensure!(
            topup::scanner::coverage_once(
                &pool,
                &UnreachableReader,
                &UnreachableReader,
                &scanner_routes[0]
            )
            .await
            .is_err()
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn application_role_cannot_rewrite_findings_or_blocks() -> Result<()> {
    with_database(async |pool| {
        let checks = [
            ("reconciliation_findings", "SELECT", true),
            ("reconciliation_findings", "INSERT", true),
            ("reconciliation_findings", "UPDATE", false),
            ("reconciliation_findings", "DELETE", false),
            ("reconciliation_findings", "TRUNCATE", false),
            ("reconciliation_blocks", "INSERT", true),
            ("reconciliation_blocks", "UPDATE", false),
            // The admin lift endpoint deletes a block; nothing may rewrite one.
            ("reconciliation_blocks", "DELETE", true),
            ("reconciliation_blocks", "TRUNCATE", false),
            ("reconciliation_deposit_cursors", "UPDATE", true),
            ("reconciliation_deposit_cursors", "DELETE", false),
            // Finalized chain facts are recorded once and never rewritten.
            ("flushed", "INSERT", true),
            ("flushed", "UPDATE", false),
            ("flushed", "DELETE", false),
            ("flush_failures", "INSERT", true),
            ("flush_failures", "UPDATE", false),
            ("flush_failures", "DELETE", false),
        ];
        for (table, privilege, expected) in checks {
            let granted: bool =
                sqlx::query_scalar("SELECT has_table_privilege('topup_app', $1, $2)")
                    .bind(table)
                    .bind(privilege)
                    .fetch_one(&pool)
                    .await?;
            ensure!(
                granted == expected,
                "topup_app {privilege} on {table} should be {expected}"
            );
        }
        sql::execute(
            &pool,
            r#"
            INSERT INTO reconciliation_blocks (block_key, scope, chain_id, check_name, reason)
            VALUES ('chain:31337', 'chain', 31337, 'address_derivation', 'test freeze')
            "#,
        )
        .await?;
        let denied = sqlx::query("UPDATE reconciliation_blocks SET chain_id = 1")
            .execute(&pool)
            .await
            .err()
            .and_then(|error| {
                error
                    .as_database_error()
                    .and_then(|error| error.code())
                    .map(|code| code.into_owned())
            });
        ensure!(
            denied.as_deref() == Some("42501"),
            "rewriting a block must be denied"
        );
        ensure!(frozen_chains(&pool, &*route_set(route()?)?).await? == BTreeSet::from([CHAIN_ID]));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn loop_respects_cancellation() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 82).await?;
        seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(82, DepositState::Credited)
                .block(100)
                .amount(250),
        )
        .await?;
        scanned_through(&pool, 140).await?;
        let chain = Arc::new(MockChain {
            balance_delay: StdDuration::from_secs(10),
            ..MockChain::default()
        });
        let reconciler = Arc::new(Reconciler::with_dependencies(
            pool.clone(),
            route_set(route)?,
            BTreeMap::from([(CHAIN_ID, Arc::clone(&chain) as Arc<dyn ReconciliationChain>)]),
        ));
        let cancellation = CancellationToken::new();
        let task = tokio::spawn({
            let reconciler = Arc::clone(&reconciler);
            let cancellation = cancellation.clone();
            async move {
                reconciler
                    .run_loop(
                        StdDuration::from_secs(60),
                        topup::scanner::FinalizedHeads::default(),
                        cancellation,
                    )
                    .await;
            }
        });
        tokio::time::timeout(StdDuration::from_secs(1), chain.balance_started.notified()).await?;
        cancellation.cancel();
        tokio::time::timeout(StdDuration::from_secs(1), task).await??;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn stalled_checkpoint_still_runs_full_custody_at_the_configured_interval() -> Result<()> {
    for interval in [
        topup::reconciler::DEFAULT_CUSTODY_INTERVAL,
        StdDuration::from_secs(3_600),
    ] {
        custody_with_stalled_checkpoint(interval).await?;
    }
    Ok(())
}

async fn custody_with_stalled_checkpoint(interval: StdDuration) -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 86).await?;
        seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(86, DepositState::Credited)
                .block(100)
                .amount(250),
        )
        .await?;
        scanned_through(&pool, 140).await?;
        let chain = Arc::new(MockChain::at(150));
        chain
            .balances
            .lock()
            .unwrap()
            .insert(seed.address, U256::from(250));
        let reconciler =
            Arc::new(reconciler(&pool, route, chain.clone())?.with_custody_interval(interval)?);
        let heads = topup::scanner::FinalizedHeads::default();
        heads.publish(
            CHAIN_ID,
            FinalizedHead {
                number: 140,
                time: Utc::now(),
            },
        );
        let cancellation = CancellationToken::new();
        tokio::time::pause();
        // Keep PostgreSQL I/O from advancing the paused clock automatically.
        let clock_guard = tokio::spawn({
            let cancellation = cancellation.clone();
            async move {
                while !cancellation.is_cancelled() {
                    tokio::task::yield_now().await;
                }
            }
        });
        let task = tokio::spawn({
            let reconciler = reconciler.clone();
            let cancellation = cancellation.clone();
            async move {
                reconciler.run_loop(interval * 2, heads, cancellation).await;
            }
        });
        tokio::time::advance(StdDuration::from_millis(1)).await;
        let result = async {
            for sweep in 0..=2 {
                let expected = (sweep + 1) * 2;
                let deadline = std::time::Instant::now() + StdDuration::from_secs(5);
                loop {
                    let reads = chain.balance_reads.lock().unwrap().len();
                    let complete: bool = sql::value(
                        &pool,
                        "SELECT NOT EXISTS(SELECT 1 FROM reconciliation_work_cursors \
                            WHERE last_id IS NOT NULL)",
                    )
                    .await?;
                    if reads == expected && complete {
                        break;
                    }
                    ensure!(
                        std::time::Instant::now() < deadline,
                        "stalled checkpoint skipped dual custody sweep {sweep}: {reads} reads, \
                            expected {expected}"
                    );
                    // Poll Tokio's millisecond timer driver without allowing DB I/O to
                    // auto-advance the paused clock to the next scheduled sweep.
                    tokio::time::advance(StdDuration::from_millis(1)).await;
                    tokio::task::yield_now().await;
                }
                // Let the completed report reach the loop's checkpoint cache before the next tick.
                tokio::task::yield_now().await;
                ensure!(
                    chain
                        .balance_reads
                        .lock()
                        .unwrap()
                        .iter()
                        .all(|(block, _)| *block == 140),
                    "custody required the checkpoint to advance"
                );
                if sweep < 2 {
                    tokio::time::advance(interval + StdDuration::from_millis(1)).await;
                }
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        cancellation.cancel();
        tokio::time::resume();
        task.await?;
        clock_guard.await?;
        result
    })
    .await
}

#[tokio::test]
async fn loop_publishes_failed_checks_for_the_daily_report() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        let seed = seed_identity(&pool, &route, 81).await?;
        let chain = Arc::new(MockChain::at(150));
        seed_deposit(&pool, &route, &seed,
            DepositSeed::new(81, DepositState::Credited).block(100).amount(250)).await?;
        scanned_through(&pool, 140).await?;
        chain.fail_balances.store(true, Ordering::SeqCst);
        let reconciler = Reconciler::with_dependencies(
            pool.clone(),
            route_set(route)?,
            BTreeMap::from([(CHAIN_ID, Arc::clone(&chain) as Arc<dyn ReconciliationChain>)]),
        );
        let cancellation = CancellationToken::new();
        // The first tick is immediate; no other test completes a loop round in this binary.
        let round = async {
            while !topup::observability::reconciliation().is_some_and(|status| status.failed_checks.iter().any(|(check, _)| check == "custody_balance")) {
                tokio::time::sleep(StdDuration::from_millis(20)).await;
            }
        };
        tokio::select! {
            () = reconciler.run_loop(StdDuration::from_secs(3_600), topup::scanner::FinalizedHeads::default(), cancellation.clone()) => {}
            result = tokio::time::timeout(StdDuration::from_secs(10), round) => result?,
        }
        cancellation.cancel();
        let status = topup::observability::reconciliation().context("round status")?;
        ensure!(
            status.failed_checks
                == [(
                    "custody_balance".to_owned(),
                    "balance endpoint unavailable".to_owned()
                )],
            "{status:?}"
        );
        Ok(())
    })
    .await
}

async fn with_database(test: impl AsyncFnOnce(PgPool) -> Result<()>) -> Result<()> {
    support::with_database(async |database| {
        seed::initialize_dual_chain(&database.app_pool, CHAIN_ID).await?;
        test(database.app_pool.clone()).await
    })
    .await
}

fn route() -> Result<RouteFile> {
    let mut route = routes::pha();
    route.chain.chain_id = CHAIN_ID;
    route.livemode = false;
    route.chain.rpc_providers = vec![
        "http://127.0.0.1:8546".to_owned(),
        "http://localhost:8546".to_owned(),
    ];
    route.asset.contract = Address::from([200; 20]);
    Ok(route)
}

fn reconciler(pool: &PgPool, route: RouteFile, chain: Arc<MockChain>) -> Result<Reconciler> {
    Ok(Reconciler::with_dependencies(
        pool.clone(),
        route_set(route)?,
        BTreeMap::from([(CHAIN_ID, chain as Arc<dyn ReconciliationChain>)]),
    ))
}

fn has_check(report: &ReconciliationReport, check: CheckName) -> bool {
    report
        .findings
        .iter()
        .any(|finding| finding.check == check && !finding.repair_applied && !finding.incomplete)
}

/// Records that the scanner has backfilled every address and committed through `block`.
async fn scanned_through(pool: &PgPool, block: u64) -> Result<()> {
    scanned_chain_through(pool, CHAIN_ID, block).await
}

async fn scanned_chain_through(pool: &PgPool, chain_id: u64, block: u64) -> Result<()> {
    let ids = db::list_scan_addresses(pool, chain_id)
        .await?
        .into_iter()
        .map(|address| address.id)
        .collect::<Vec<_>>();
    let boundary = topup::db::chain_reads::Boundary {
        number: block,
        hash: B256::repeat_byte(24),
        time: Utc::now(),
    };
    topup::db::chain_reads::advance_checkpoint(pool, chain_id, boundary).await?;
    topup::db::chain_reads::initialize_coverage(pool, chain_id, boundary).await?;
    sqlx::query(
        "UPDATE chain_coverage SET through_block=$2,through_hash=$3,through_time=$4 \
        WHERE chain_id=$1",
    )
    .bind(i64::try_from(chain_id)?)
    .bind(i64::try_from(block)?)
    .bind(format!("{:#x}", boundary.hash))
    .bind(boundary.time)
    .execute(pool)
    .await?;
    sqlx::query("UPDATE addresses SET backfilled=true,dual_covered_through=$2 WHERE id=ANY($1)")
        .bind(ids)
        .bind(i64::try_from(block)?)
        .execute(pool)
        .await?;
    Ok(())
}

async fn count(pool: &PgPool, query: &'static str) -> Result<i64> {
    Ok(sqlx::query_scalar(query).fetch_one(pool).await?)
}

async fn deposit(pool: &PgPool, id: Uuid) -> Result<Deposit> {
    db::get_deposit(pool, id)
        .await?
        .context("deposit must exist")
}

async fn seed_account(pool: &PgPool) -> Result<Uuid> {
    let existing =
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM accounts WHERE name = 'reconciler'")
            .fetch_optional(pool)
            .await?;
    if let Some(id) = existing {
        return Ok(id);
    }
    let account = seed::create_account(
        pool,
        &NewAccount::named("reconciler")
            .in_test_mode()
            .with_webhook("http://product.test/webhooks"),
    )
    .await?;
    Ok(account.id)
}

async fn seed_identity(pool: &PgPool, route: &RouteFile, number: u8) -> Result<Seed> {
    let account_id = seed_account(pool).await?;
    let customer = seed::customer(pool, account_id, false, &format!("workspace-{number}")).await?;
    let address_id = Uuid::new_v4();
    let salt = B256::from([number; 32]);
    let address = topup_core::address::forwarder_address(
        route.chain.contracts.forwarder_factory,
        route.chain.contracts.implementation,
        support::seed::FIXTURE_TREASURY,
        salt,
    );
    seed::insert_address(
        pool,
        &NewAddress {
            id: address_id,
            chain_id: route.chain.chain_id,
            route: route.route.clone(),
            salt,
            address,
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;
    Ok(Seed {
        address_id,
        address,
    })
}

struct DepositSeed {
    number: u8,
    state: DepositState,
    block_number: u64,
    amount: U256,
    credit_minor: u64,
}

impl DepositSeed {
    fn new(number: u8, state: DepositState) -> Self {
        Self {
            number,
            state,
            block_number: 100,
            amount: U256::from(10_u64).pow(U256::from(18_u8)),
            credit_minor: 100,
        }
    }

    fn block(self, block_number: u64) -> Self {
        Self {
            block_number,
            ..self
        }
    }

    fn amount(self, amount: u64) -> Self {
        Self {
            amount: U256::from(amount),
            ..self
        }
    }

    fn credit(self, credit_minor: u64) -> Self {
        Self {
            credit_minor,
            ..self
        }
    }
}

async fn seed_deposit(
    pool: &PgPool,
    route: &RouteFile,
    seed: &Seed,
    fixture: DepositSeed,
) -> Result<Uuid> {
    let number = fixture.number;
    let deposit = NewDeposit {
        chain_id: route.chain.chain_id,
        tx_hash: B256::from([number; 32]),
        log_index: u64::from(number),
        receipt_log_index: u64::from(number),
        block_number: fixture.block_number,
        block_hash: B256::from([number.wrapping_add(1); 32]),
        route: Some(route.route.clone()),
        route_version: Some(route.version),
        asset_contract: route.asset.contract,
        from_address: Address::from([201; 20]),
        amount_atomic: AtomicAmount::new(fixture.amount),
        state: fixture.state,
        next_attempt_at: Utc::now() - Duration::seconds(1),
        ..seed::new_deposit(seed.address_id, 1)
    };
    let id = seed::insert_deposit(pool, &deposit).await?;
    sqlx::query(
        r#"
        UPDATE deposits
        SET valuation_at = $2, price_scaled = 100000000,
            price_source = 'spot', credit_minor = $3::text::numeric
        WHERE id = $1
        "#,
    )
    .bind(id)
    .bind(Utc::now())
    .bind(fixture.credit_minor.to_string())
    .execute(pool)
    .await?;
    Ok(id)
}

/// Records a finalized `Flushed` event for the seed's forwarder, as the scanner indexes one.
async fn seed_flushed(
    pool: &PgPool,
    route: &RouteFile,
    seed: &Seed,
    block_number: u64,
    log_index: u64,
    amount: u64,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO flushed
            (chain_id, tx_hash, log_index, address_id, token, treasury, amount_atomic,
             block_number, block_hash)
        SELECT chain_id, $2, $3, id, $4, treasury, $5::text::numeric, $6, $7
        FROM addresses WHERE id = $1
        "#,
    )
    .bind(seed.address_id)
    .bind(format!("{:#x}", B256::from([23; 32])))
    .bind(i64::try_from(log_index)?)
    .bind(format!("{:#x}", route.asset.contract))
    .bind(amount.to_string())
    .bind(i64::try_from(block_number)?)
    .bind(format!("{:#x}", B256::from([24; 32])))
    .execute(pool)
    .await?;
    Ok(())
}

fn route_set(route: RouteFile) -> Result<Arc<topup::routes::RouteSet>> {
    topup::routes::RouteSet::new(vec![route])
        .map(Arc::new)
        .map_err(anyhow::Error::msg)
}

/// Production queries and entry points on 200k addresses and 200k valued deposits. Only a
/// bounded page is resident per round, progress survives new Reconciler instances, and a
/// payment to the old cancelled quote on the final page is still recorded.
#[tokio::test]
async fn scale_rounds_are_bounded_and_eventually_cover_old_addresses_and_deposits() -> Result<()> {
    support::with_database(async |database| {
        let pool = database.app_pool.clone();
        seed::initialize_dual_chain(&pool, CHAIN_ID).await?;
        let route = route()?;
        let seed = seed_identity(&pool, &route, 1).await?;
        let original = seed_deposit(
            &pool,
            &route,
            &seed,
            DepositSeed::new(2, DepositState::Credited)
                .block(3)
                .credit(101),
        )
        .await?;
        // Clone valid fixture rows in 10k-row transactions, preserving all current constraints.
        // Deterministic IDs put the old fixture last, so coverage requires every keyset page.
        for start in (1..200_000_i64).step_by(10_000) {
            let end = (start + 9_999).min(199_999);
            sqlx::query(
                "INSERT INTO quotes SELECT copy.* FROM quotes q CROSS JOIN \
                generate_series($1::bigint,$2::bigint) g CROSS JOIN LATERAL \
                jsonb_populate_record(NULL::quotes,to_jsonb(q)||jsonb_build_object('id',\
                lpad(to_hex(g),32,'0')::uuid,'idempotency_key',NULL,'client_secret_hash',\
                NULL)) copy WHERE q.id=(SELECT quote_id FROM addresses WHERE id=$3)",
            )
            .bind(start)
            .bind(end)
            .bind(seed.address_id)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO addresses SELECT copy.* FROM addresses a CROSS JOIN \
                generate_series($1::bigint,$2::bigint) g CROSS JOIN LATERAL \
                jsonb_populate_record(NULL::addresses,to_jsonb(a)||jsonb_build_object('id',\
                lpad(to_hex(g),32,'0')::uuid,'quote_id',lpad(to_hex(g),32,'0')::uuid,\
                'address','0x'||lpad(to_hex(g),40,'0'),'salt','0x'||lpad(to_hex(g),64,'0'),\
                'backfilled',true)) copy WHERE a.id=$3",
            )
            .bind(start)
            .bind(end)
            .bind(seed.address_id)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO deposits SELECT copy.* FROM deposits d CROSS JOIN \
                generate_series($1::bigint,$2::bigint) g CROSS JOIN LATERAL \
                jsonb_populate_record(NULL::deposits,to_jsonb(d)||jsonb_build_object('id',\
                lpad(to_hex(g),32,'0')::uuid,'address_id',lpad(to_hex(g),32,'0')::uuid,\
                'tx_hash','0x'||lpad(to_hex(g),64,'0'),'credit_minor',100)) copy WHERE d.id=$3",
            )
            .bind(start)
            .bind(end)
            .bind(original)
            .execute(&pool)
            .await?;
        }
        sql::execute_for(
            &pool,
            "UPDATE addresses SET backfilled=true WHERE id=$1",
            seed.address_id,
        )
        .await?;
        sql::execute(&database.owner_pool, "ANALYZE addresses").await?;
        sql::execute(&database.owner_pool, "ANALYZE deposits").await?;
        let before = std::time::Instant::now();
        let all = db::list_scan_addresses(&pool, CHAIN_ID).await?;
        let old_time = before.elapsed();
        let old_bytes = all.len() * std::mem::size_of::<db::ScanAddress>();
        ensure!(all.len() == 200_000);
        drop(all);
        let after = std::time::Instant::now();
        let (page, more) = db::scan_address_page(&pool, CHAIN_ID, None).await?;
        let page_time = after.elapsed();
        let page_bytes = page.len() * std::mem::size_of::<db::ScanAddress>();
        ensure!(page.len() == 1_000 && more);
        ensure!(page_bytes * 200 == old_bytes);
        let address_plan = sqlx::query_scalar::<_, String>(
            "EXPLAIN (ANALYZE,BUFFERS) SELECT id,address,created_block,backfilled,\
            backfilled_through FROM addresses WHERE chain_id=$1 AND id >= $2 ORDER BY id \
            LIMIT 1001",
        )
        .bind(i64::try_from(CHAIN_ID)?)
        .bind(Uuid::from_u128(100_000))
        .fetch_all(&pool)
        .await?
        .join("\n");
        let credit_plan = sqlx::query_scalar::<_, String>(
            "EXPLAIN (ANALYZE,BUFFERS) SELECT id FROM deposits WHERE credit_minor IS NOT \
            NULL AND price_scaled IS NOT NULL AND route IS NOT NULL AND route_version IS \
            NOT NULL AND id > $1 ORDER BY id LIMIT 1001",
        )
        .bind(Uuid::from_u128(100_000))
        .fetch_all(&pool)
        .await?
        .join("\n");
        ensure!(
            (address_plan.contains("addresses_chain_page_idx")
                || address_plan.contains("addresses_pkey"))
                && !address_plan.contains("Sort"),
            "{address_plan}"
        );
        ensure!(
            (credit_plan.contains("deposits_credit_page_idx")
                || credit_plan.contains("deposits_pkey"))
                && !credit_plan.contains("Sort"),
            "{credit_plan}"
        );
        println!(
            "SCALE addresses=200000 deposits=200000 old_address_load={old_time:?} \
            page_load={page_time:?} old_address_bytes={old_bytes} \
            page_bytes={page_bytes}\nADDRESS PLAN\n{address_plan}\nCREDIT \
            PLAN\n{credit_plan}"
        );

        let chain = Arc::new(MockChain::at(5));
        let mut max_credit_round = StdDuration::ZERO;
        let mut findings = Vec::new();
        for round in 0..200 {
            // New instances exercise durable progress rather than in-process indices.
            let reconciler = reconciler(&pool, route.clone(), chain.clone())?;
            let started = std::time::Instant::now();
            findings.extend(reconciler.check(CheckName::CreditRecomputation).await?);
            max_credit_round = max_credit_round.max(started.elapsed());
            ensure!(
                started.elapsed() < StdDuration::from_secs(10),
                "unbounded credit round {round}"
            );
            let position: Option<Uuid> = sql::value(
                &pool,
                "SELECT last_id FROM reconciliation_work_cursors WHERE check_name='credit' AND \
                chain_id=0",
            )
            .await?;
            ensure!(
                position.is_some() == (round < 199),
                "credit cursor failed to wrap on round {round}"
            );
        }
        ensure!(
            findings.len() == 1 && findings[0].subjects["deposit_id"] == original.to_string(),
            "old credit was skipped: {findings:?}"
        );
        println!(
            "SCALE credit_round_max={max_credit_round:?} old_work_per_round=200000 \
            new_work_per_round=1000"
        );

        let (first_page, _) = db::scan_address_page(&pool, CHAIN_ID, None).await?;
        for address in first_page {
            chain
                .balances
                .lock()
                .unwrap()
                .insert(address.address, U256::from(10_u64).pow(U256::from(18_u8)));
        }
        let custody_started = std::time::Instant::now();
        ensure!(
            reconciler(&pool, route.clone(), chain.clone())?
                .check(CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(
            chain
                .balance_reads
                .lock()
                .unwrap()
                .iter()
                .all(|(_, a)| a.len() <= 1_000)
        );
        ensure!(custody_started.elapsed() < StdDuration::from_secs(5));
        println!("SCALE custody_round={:?}", custody_started.elapsed());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn post_restore_ignores_the_legacy_deposit_cursor() -> Result<()> {
    with_database(async |pool| {
        let route = route()?;
        seed_identity(&pool, &route, 1).await?;
        scanned_through(&pool, 5).await?;
        let chain = Arc::new(MockChain::at(5));
        sql::execute_for(
            &pool,
            "INSERT INTO reconciliation_deposit_cursors(chain_id,next_block) VALUES($1,6)",
            i64::try_from(CHAIN_ID)?,
        )
        .await?;
        let reconciler = reconciler(&pool, route, chain)?;
        let report =
            tokio::time::timeout(StdDuration::from_secs(5), reconciler.post_restore_once())
                .await??;
        ensure!(report.succeeded() && !report.incomplete, "{report:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[tracing_test::traced_test]
async fn custody_at_fifty_thousand_addresses_keeps_set_based_sql_and_round_duration() -> Result<()>
{
    use tracing::instrument::WithSubscriber as _;
    let counts = Arc::new(Mutex::new(Vec::new()));
    for count in [1_000, 50_000] {
        let counts = counts.clone();
        support::with_database(async |d| {
            let pool = &d.app_pool;
            seed::initialize_dual_chain(pool, CHAIN_ID).await?;
            let route = route()?;
            let template = seed_identity(pool, &route, 1).await?;
            seed::clone_addresses(pool, template.address_id, count - 1).await?;
            scanned_through(pool, 140).await?;
            let read = Arc::new(MockChain::at(150));
            let verify = Arc::new(MockChain::at(150));
            let reconciler = reconciler(pool, route, read.clone())?.with_verifiers(BTreeMap::from(
                [(CHAIN_ID, verify.clone() as Arc<dyn ReconciliationChain>)],
            ));
            let queries = support::queries::Queries::default();
            let start = std::time::Instant::now();
            let findings = tokio::time::timeout(
                StdDuration::from_secs(30),
                reconciler
                    .check(CheckName::CustodyBalance)
                    .with_subscriber(queries.subscriber()),
            )
            .await
            .context("50k custody exceeded 30 seconds")??;
            ensure!(findings.is_empty());
            for chain in [&read, &verify] {
                let reads = chain.balance_reads.lock().unwrap();
                ensure!(
                    reads.len() == 1 && reads[0].1.len() == count,
                    "custody did not inspect the complete vector"
                );
            }
            eprintln!(
                "custody addresses={count} statements={} elapsed_ms={}",
                queries.count(),
                start.elapsed().as_millis()
            );
            counts.lock().unwrap().push(queries.count());
            Ok(())
        })
        .await?;
    }
    let counts = counts.lock().unwrap();
    if counts.is_empty() {
        return Ok(());
    }
    ensure!(
        counts.len() == 2 && counts[0] > 0 && counts[1] <= counts[0] + 2 && counts[1] <= 20,
        "custody query count scaled with addresses: {counts:?}"
    );
    Ok(())
}
