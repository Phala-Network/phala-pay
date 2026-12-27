//! R1–R5 and F1–F3: complete dual evidence and atomic per-address coverage.

use crate::support;
use crate::support::atomic;
use crate::support::routes;
use crate::support::sql;
use crate::support::{
    TestDatabase,
    seed::{self, NewAccount, NewAddress},
    with_database, with_unmigrated_database,
};
use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use std::collections::BTreeSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::Notify;
use topup::{db, finality::FinalityWatch, routes::RouteSet, scanner};
use topup_adapters::chain::evm::{
    ChainError, ChainReader, FactoryLog, FactoryReceipt, FinalizedHead, ReceiptLookup, TransferLog,
};
use topup_core::{
    money::AtomicAmount,
    route::{ChainHeads, Confirmations, RouteFile},
};
use uuid::Uuid;

fn time(number: u64) -> DateTime<Utc> {
    DateTime::from_timestamp(i64::try_from(number).unwrap(), 0).unwrap()
}
fn hash(number: u64) -> B256 {
    B256::from(U256::from(number))
}
#[derive(Default)]
struct Reader {
    head: u64,
    live_head: Option<Arc<AtomicU64>>,
    finalized_reads: Mutex<usize>,
    /// Finalized reads still to be refused as a stale gateway node's.
    regressions: Mutex<usize>,
    logs: Vec<TransferLog>,
    receipt: Option<TransferLog>,
    error: bool,
    fail_recipient: Option<Address>,
    header_error: bool,
    forged_header: bool,
    forged_at: Option<u64>,
    requests: Mutex<Vec<(Vec<Address>, u64, u64)>>,
    factory: Option<FactoryReceipt>,
    factory_events: Vec<FactoryLog>,
    exclusions: Mutex<Vec<BTreeSet<(B256, B256, u64)>>>,
    receipt_reads: Mutex<usize>,
    factory_reads: Mutex<usize>,
    header_reads: Mutex<Vec<u64>>,
    logs_gate: Option<(Arc<Notify>, Arc<Notify>)>,
    receipt_gate: Option<(Arc<Notify>, Arc<Notify>)>,
    header_gate: Option<(u64, Arc<Notify>, Arc<Notify>)>,
}
impl Reader {
    fn new(head: u64) -> Self {
        Self {
            head,
            ..Self::default()
        }
    }
    fn receipt_reads(&self) -> usize {
        *self.receipt_reads.lock().unwrap()
    }
    fn factory_reads(&self) -> usize {
        *self.factory_reads.lock().unwrap()
    }
    fn finalized_reads(&self) -> usize {
        *self.finalized_reads.lock().unwrap()
    }
    /// The log requests answered so far.
    fn log_requests(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}
impl ChainReader for Reader {
    async fn finalized_head(&self) -> Result<FinalizedHead, ChainError> {
        *self.finalized_reads.lock().unwrap() += 1;
        let mut regressions = self.regressions.lock().unwrap();
        if let Some(left) = regressions.checked_sub(1) {
            *regressions = left;
            return Err(ChainError::FinalizedHeadRegressed {
                previous: self.head,
                current: self.head - 1,
            });
        }
        let head = self
            .live_head
            .as_ref()
            .map_or(self.head, |head| head.load(Ordering::SeqCst));
        Ok(FinalizedHead {
            number: head,
            time: time(head),
        })
    }
    async fn finalized_header(&self) -> Result<(FinalizedHead, B256), ChainError> {
        let head = self.finalized_head().await?;
        let hash = if self.forged_header || self.forged_at == Some(head.number) {
            B256::ZERO
        } else {
            hash(head.number)
        };
        Ok((head, hash))
    }
    async fn latest_header(&self) -> Result<FinalizedHead, ChainError> {
        self.finalized_head().await
    }
    async fn header(&self, number: u64) -> Result<(B256, DateTime<Utc>), ChainError> {
        if let Some((at, started, resume)) = &self.header_gate
            && *at == number
        {
            started.notify_one();
            resume.notified().await;
        }
        self.header_reads.lock().unwrap().push(number);
        if self.header_error {
            return Err(ChainError::Rpc("header"));
        }
        Ok((
            if self.forged_header || self.forged_at == Some(number) {
                B256::ZERO
            } else {
                hash(number)
            },
            time(number),
        ))
    }
    async fn confirmation_heads(&self, _: Confirmations) -> Result<ChainHeads, ChainError> {
        Ok(ChainHeads {
            latest: Some(self.head),
            safe: Some(self.head),
            finalized: self.head,
        })
    }
    async fn transfer_logs_to(
        &self,
        addresses: &[Address],
        from: u64,
        to: u64,
    ) -> Result<Vec<TransferLog>, ChainError> {
        if !addresses.is_empty()
            && let Some((started, resume)) = &self.logs_gate
        {
            started.notify_one();
            resume.notified().await;
        }
        self.requests
            .lock()
            .unwrap()
            .push((addresses.to_vec(), from, to));
        if self.error
            || self
                .fail_recipient
                .is_some_and(|address| addresses.contains(&address))
        {
            return Err(ChainError::Rpc("logs"));
        }
        Ok(self
            .logs
            .iter()
            .filter(|l| addresses.contains(&l.to) && (from..=to).contains(&l.block_number))
            .cloned()
            .collect())
    }
    async fn factory_logs(
        &self,
        _: Address,
        addresses: &[Address],
        from: u64,
        to: u64,
    ) -> Result<Vec<FactoryLog>, ChainError> {
        Ok(self
            .factory_events
            .iter()
            .filter(|log| {
                addresses.contains(&log.event.forwarder())
                    && (from..=to).contains(&log.block_number)
            })
            .cloned()
            .collect())
    }
    async fn transfer_logs_to_excluding(
        &self,
        addresses: &[Address],
        from: u64,
        to: u64,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> Result<Vec<TransferLog>, ChainError> {
        self.exclusions.lock().unwrap().push(proven.clone());
        Ok(self
            .transfer_logs_to(addresses, from, to)
            .await?
            .into_iter()
            .filter(|log| !proven.contains(&(log.tx_hash, log.block_hash, log.log_index)))
            .collect())
    }
    async fn factory_receipt(
        &self,
        _: B256,
        _: Address,
    ) -> Result<Option<FactoryReceipt>, ChainError> {
        *self.factory_reads.lock().unwrap() += 1;
        Ok(self.factory.clone())
    }
    async fn receipt_transfer(&self, tx: B256, position: u64) -> Result<ReceiptLookup, ChainError> {
        if let Some((started, resume)) = &self.receipt_gate {
            started.notify_one();
            resume.notified().await;
        }
        *self.receipt_reads.lock().unwrap() += 1;
        Ok(match &self.receipt {
            Some(log) if log.tx_hash == tx && log.receipt_log_index == position => {
                ReceiptLookup::Included {
                    block_number: log.block_number,
                    block_hash: log.block_hash,
                    block_time: log.block_time,
                    status: true,
                    tx_from: log.tx_from,
                    tx_nonce: log.tx_nonce,
                    transfer: Some(Box::new(log.clone())),
                }
            }
            _ => ReceiptLookup::Missing,
        })
    }
    async fn nonce_at(&self, _: Address, _: u64) -> Result<u64, ChainError> {
        panic!("coverage never searches nonces")
    }
}
fn route() -> RouteFile {
    let mut route = routes::pha();
    // Most scanner fixtures use tiny synthetic amounts; dedicated dust tests set a floor.
    route.merchant.min_deposit_atomic.min = AtomicAmount::default();
    route
}
fn routes() -> RouteSet {
    RouteSet::new(vec![route()]).unwrap()
}
fn chain() -> scanner::ChainRoutes {
    scanner::chain_routes(&routes()).remove(0)
}
/// The chain when it records a deposit after `depth` confirmations.
fn chain_at_depth(depth: u64) -> scanner::ChainRoutes {
    let mut chain = chain();
    chain.chain.confirmations = Confirmations::Depth(depth);
    chain
}
async fn address(database: &TestDatabase, created: u64) -> Result<db::Address> {
    let pool = &database.app_pool;
    let account = NewAccount::named("dual coverage");
    let (_, customer) = seed::create_account_and_customer(pool, &account, "coverage").await?;
    seed::accept_routes(pool, account.id, true, &[&route()]).await?;
    let address = seed::insert_address(
        pool,
        &NewAddress {
            salt: alloy_primitives::keccak256(Uuid::new_v4().as_bytes()),
            address: Address::from_slice(
                &alloy_primitives::keccak256(Uuid::new_v4().as_bytes()).as_slice()[12..],
            ),
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;
    sqlx::query("UPDATE addresses SET created_block=$2 WHERE id=$1")
        .bind(address.id)
        .bind(i64::try_from(created)?)
        .execute(pool)
        .await?;
    Ok(address)
}
fn transfer(address: &db::Address, number: u64) -> TransferLog {
    TransferLog {
        tx_hash: B256::repeat_byte(0xaa),
        receipt_log_index: 0,
        log_index: 2,
        block_number: number,
        block_hash: hash(number),
        block_time: time(number),
        tx_from: Address::repeat_byte(0x44),
        tx_nonce: 9,
        token: route().asset.contract,
        from: Address::repeat_byte(0x44),
        to: address.address,
        amount: atomic(1000),
    }
}
fn provisional(log: TransferLog, address: &db::Address) -> db::NewDeposit {
    seed::scanned_deposit(address.id, &log)
}
/// Coverage of the chain from both endpoints, once.
async fn cover(
    pool: &PgPool,
    read: &Reader,
    verify: &Reader,
) -> Result<scanner::ScanStats, scanner::ScannerError> {
    scanner::coverage_once(pool, read, verify, &chain()).await
}
/// Two endpoints at `head` from which the chain has been initialized.
async fn initialized(pool: &PgPool, head: u64) -> Result<(Reader, Reader)> {
    let (read, verify) = (Reader::new(head), Reader::new(head));
    scanner::initialize_chain(pool, 1, &read, &verify).await?;
    Ok((read, verify))
}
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
/// The block of the only deposit, and whether both endpoints proved it.
async fn only_deposit(pool: &PgPool) -> Result<(i64, bool)> {
    Ok(sql::row(
        pool,
        "SELECT block_number,dual_verified_at IS NOT NULL FROM deposits",
    )
    .await?)
}
/// The state of the only deposit, and whether both endpoints proved it.
async fn only_state(pool: &PgPool) -> Result<(String, bool)> {
    Ok(sql::row(
        pool,
        "SELECT state,dual_verified_at IS NOT NULL FROM deposits",
    )
    .await?)
}
async fn deposits(pool: &PgPool) -> Result<i64> {
    sql::count(pool, "SELECT count(*) FROM deposits").await
}
/// The block through which both endpoints cover the chain.
async fn covered(pool: &PgPool) -> Result<u64> {
    let coverage = db::chain_reads::coverage(pool, 1).await?;
    Ok(coverage.context("chain coverage")?.number)
}
/// The check that froze the chain.
async fn freezing_check(pool: &PgPool) -> Result<String> {
    let check = "SELECT check_name FROM reconciliation_blocks WHERE chain_id=1";
    sql::value(pool, check).await
}
async fn marker(database: &TestDatabase, id: Uuid) -> Result<Option<i64>> {
    Ok(sql::value_for(
        &database.app_pool,
        "SELECT dual_covered_through FROM addresses WHERE id=$1",
        id,
    )
    .await?)
}

async fn compat(database: &TestDatabase) -> Result<(i64, Option<DateTime<Utc>>)> {
    Ok(sql::row(
        &database.app_pool,
        "SELECT scanned_block,scanned_block_time FROM cursors WHERE chain_id=1",
    )
    .await?)
}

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
async fn fresh_quotes_use_the_entire_validity_window_and_skip_empty_rpc() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let now = time(2_000_000_000);
        let fresh = address(d, 100).await?;
        let expired = address(d, 100).await?;
        let complete = address(d, 100).await?;
        let old = address(d, 100).await?;
        let future = address(d, 100).await?;
        db::insert_deposit(pool, &provisional(transfer(&complete, 150), &complete)).await?;
        let consumed_by: Uuid = sql::value_for(
            pool,
            "SELECT id FROM deposits WHERE address_id=$1",
            complete.id,
        )
        .await?;
        // All unexpired open quotes qualify, irrespective of their creation time.
        sql::execute_for(pool, "UPDATE quotes SET created_at=$1", now).await?;
        for (a, created, expires, status) in [
            (
                &fresh,
                now - Duration::minutes(15),
                now + Duration::minutes(1),
                "open",
            ),
            (&expired, now, now, "open"),
            (&complete, now, now + Duration::minutes(1), "consumed"),
            (
                &old,
                now - Duration::minutes(15) - Duration::microseconds(1),
                now + Duration::minutes(1),
                "open",
            ),
            (
                &future,
                now + Duration::microseconds(1),
                now + Duration::minutes(1),
                "open",
            ),
        ] {
            sqlx::query(
                "UPDATE quotes SET created_at=$1,expires_at=$2,status=$3,consumed_by=CASE WHEN \
                $3='consumed' THEN $5::uuid ELSE NULL END,closed_at=CASE WHEN $3='open' THEN \
                NULL ELSE $1 END WHERE address_id=$4",
            )
            .bind(created)
            .bind(expires)
            .bind(status)
            .bind(a.id)
            .bind(consumed_by)
            .execute(pool)
            .await?;
        }
        let (page, more) = db::fresh_quote_address_page(pool, 1, None, now).await?;
        ensure!(
            !more
                && page.iter().map(|a| a.id).collect::<BTreeSet<_>>()
                    == BTreeSet::from([fresh.id, old.id, future.id])
        );
        ensure!(
            db::fresh_quote_address_page(pool, 8453, None, now)
                .await?
                .0
                .is_empty()
        );
        sql::execute_for(
            pool,
            "UPDATE quotes SET status='cancelled',closed_at=$1,consumed_by=NULL",
            now,
        )
        .await?;
        let read = Reader::new(200);
        let config = scanner::ScanConfig {
            fresh_quote_rounds_per_day: 1,
            ..Default::default()
        };
        ensure!(matches!(
            scanner::fresh_quote_once_at(
                pool,
                &read,
                &chain(),
                config,
                scanner::FreshPace::Minute,
                now
            )
            .await?,
            scanner::FreshQuoteRound::Empty
        ));
        ensure!(read.finalized_reads() == 0 && read.log_requests() == 0);
        ensure!(sql::count(pool, "SELECT count(*) FROM daily_budgets").await? == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn fresh_budget_survives_restart_falls_back_and_keeps_dual_evidence_required() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        // Use a current but fixed logical clock: normal discovery uses Utc::now, while all
        // fresh admission/rollover timestamps below are explicitly anchored to this instant.
        let now = Utc::now();
        let fresh = address(d, 100).await?;
        let other_hot = address(d, 100).await?;
        sqlx::query(
            "UPDATE quotes SET created_at=$1,expires_at=$2,status='open',closed_at=NULL \
            WHERE address_id=$3",
        )
        .bind(now)
        .bind(now + Duration::minutes(15))
        .bind(fresh.id)
        .execute(pool)
        .await?;
        let (mut read, mut verify) = initialized(pool, 200).await?;
        let chain = chain_at_depth(2);
        read.logs.push(transfer(&fresh, 150));
        let mut other = transfer(&other_hot, 160);
        other.tx_hash = B256::repeat_byte(0xcc);
        read.logs.push(other);
        let before = db::get_confirmed_cursor(pool, 1).await?;
        let config = scanner::ScanConfig {
            fresh_quote_rounds_per_day: 1,
            ..Default::default()
        };
        let scanner::FreshQuoteRound::Scanned(commit) = scanner::fresh_quote_once_at(
            pool,
            &read,
            &chain,
            config,
            scanner::FreshPace::Minute,
            now,
        )
        .await?
        else {
            anyhow::bail!("missing fresh scan")
        };
        ensure!(commit.inserted == 1);
        ensure!(
            db::get_confirmed_cursor(pool, 1).await? == before,
            "fresh subset skipped normal recipients"
        );
        let provisional = only_state(pool).await?;
        ensure!(
            provisional == ("detected".into(), false),
            "single-source discovery bypassed dual confirmation"
        );
        ensure!(marker(d, fresh.id).await?.is_none());
        let requests = read.log_requests();
        let heads = read.finalized_reads();
        // A fresh pool has no process-local scanner state and must still see the spent claim.
        let restarted = topup::db::connect(&d.app_url, "run", 2).await?;
        ensure!(matches!(
            scanner::fresh_quote_once_at(
                &restarted,
                &read,
                &chain,
                config,
                scanner::FreshPace::Minute,
                now
            )
            .await?,
            scanner::FreshQuoteRound::BudgetExhausted
        ));
        restarted.close().await;
        ensure!(read.log_requests() == requests && read.finalized_reads() == heads);
        ensure!(
            scanner::fast_once(pool, &read, &chain, config)
                .await?
                .inserted
                == 1,
            "exhaustion blocked normal hot discovery"
        );
        // Existing coverage proof code must reject disagreement before publishing dual evidence.
        read.receipt = Some(transfer(&fresh, 150));
        verify.receipt = read.receipt.clone();
        verify.receipt.as_mut().unwrap().amount = atomic(999);
        ensure!(
            scanner::coverage_once(pool, &read, &verify, &chain)
                .await
                .is_err()
        );
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM deposits WHERE dual_verified_at IS NOT NULL"
            )
            .await?
                == 0
        );
        verify.receipt = read.receipt.clone();
        // The other provisional transfer is outside this proof round; avoid asking the fixture
        // for two different receipts, while retaining the assertion that normal discovery saw it.
        sql::execute_for(
            pool,
            "UPDATE deposits SET state='reversed' WHERE address_id=$1",
            other_hot.id,
        )
        .await?;
        scanner::coverage_once(pool, &read, &verify, &chain).await?;
        ensure!(
            sql::value_for::<bool, _>(
                pool,
                "SELECT dual_verified_at IS NOT NULL FROM deposits WHERE address_id=$1",
                fresh.id
            )
            .await?
        );
        // A failed round also spends admission, with a distinct persisted UTC-day claim.
        sqlx::query("UPDATE quotes SET created_at=$1,expires_at=$2 WHERE address_id=$3")
            .bind(now + Duration::days(1))
            .bind(now + Duration::days(1) + Duration::minutes(15))
            .bind(fresh.id)
            .execute(pool)
            .await?;
        let tomorrow = now + Duration::days(1);
        read.head = 300;
        read.error = true;
        ensure!(
            scanner::fresh_quote_once_at(
                pool,
                &read,
                &chain,
                config,
                scanner::FreshPace::Minute,
                tomorrow
            )
            .await
            .is_err()
        );
        ensure!(matches!(
            scanner::fresh_quote_once_at(
                pool,
                &read,
                &chain,
                config,
                scanner::FreshPace::Minute,
                tomorrow
            )
            .await?,
            scanner::FreshQuoteRound::BudgetExhausted
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn fast_ticks_spend_half_the_budget_and_leave_the_rest_to_minute_ticks() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        use scanner::{FreshPace, FreshQuoteRound};
        let now = Utc::now();
        let fresh = address(d, 100).await?;
        sqlx::query("UPDATE quotes SET created_at=$1,expires_at=$2,status='open',closed_at=NULL")
            .bind(now)
            .bind(now + Duration::minutes(15))
            .execute(pool)
            .await?;
        let read = Reader::new(200);
        scanner::initialize_chain(pool, 1, &read, &Reader::new(200)).await?;
        let config = scanner::ScanConfig {
            fresh_quote_rounds_per_day: 5,
            ..Default::default()
        };
        let routes = chain();
        let round = |pace| scanner::fresh_quote_once_at(pool, &read, &routes, config, pace, now);
        for _ in 0..2 {
            ensure!(matches!(
                round(FreshPace::Fast).await?,
                FreshQuoteRound::Scanned(_)
            ));
        }
        let requests = read.log_requests();
        ensure!(matches!(
            round(FreshPace::Fast).await?,
            FreshQuoteRound::FastBudgetSpent
        ));
        ensure!(read.log_requests() == requests);
        for _ in 0..3 {
            ensure!(matches!(
                round(FreshPace::Minute).await?,
                FreshQuoteRound::Scanned(_)
            ));
        }
        ensure!(matches!(
            round(FreshPace::Minute).await?,
            FreshQuoteRound::BudgetExhausted
        ));
        let used: i32 = sql::value(pool, "SELECT used FROM daily_budgets").await?;
        ensure!(used == 5, "{used} claims for {}", fresh.id);

        // Half spent again. The regular round at 0 s serves that minute; the round started at
        // 15 s returns at 65 s, so its overdue tick runs the minute scan of 60 s.
        sql::execute(pool, "UPDATE daily_budgets SET used=2").await?;
        let start = tokio::time::Instant::now();
        let mut next_minute = start;
        scanner::fresh_pace(&mut next_minute, start);
        for (second, scans) in [
            (15, false),
            (65, true),
            (75, false),
            (105, false),
            (120, true),
        ] {
            let now = start + std::time::Duration::from_secs(second);
            let scanned = matches!(
                round(scanner::fresh_pace(&mut next_minute, now)).await?,
                FreshQuoteRound::Scanned(_)
            );
            ensure!(scanned == scans, "at {second} s");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn quote_checks_enforce_rolling_limits_spacing_daily_cap_and_restart_without_rpc()
-> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let now = time(2_000_000_000);
        let address = address(d, 100).await?;
        let quote = address.quote_id.context("quote")?;
        sqlx::query("UPDATE quotes SET status='open',closed_at=NULL,expires_at=$1 WHERE id=$2")
            .bind(now + Duration::days(2))
            .bind(quote)
            .execute(pool)
            .await?;
        let (mut read, _) = initialized(pool, 200).await?;
        let chain = chain_at_depth(2);
        let config = scanner::ScanConfig {
            quote_checks_per_day: 100,
            ..Default::default()
        };
        let cursor = db::get_confirmed_cursor(pool, 1).await?;
        read.logs.push(transfer(&address, 150));
        ensure!(
            scanner::check_quote_once_at(pool, &read, &chain, config, quote, now)
                .await?
                .context("check")?
                .inserted
                == 1
        );
        let row = only_state(pool).await?;
        ensure!(
            row == ("detected".into(), false),
            "check bypassed dual confirmation"
        );
        ensure!(db::get_confirmed_cursor(pool, 1).await? == cursor);
        for offset in [14, 15, 29, 30, 45] {
            let heads = read.finalized_reads();
            let admitted = scanner::check_quote_once_at(
                pool,
                &read,
                &chain,
                config,
                quote,
                now + Duration::seconds(offset),
            )
            .await?
            .is_some();
            ensure!(admitted == matches!(offset, 15 | 30));
            if !admitted {
                ensure!(read.finalized_reads() == heads);
            }
        }
        let restarted = topup::db::connect(&d.app_url, "run", 2).await?;
        ensure!(
            scanner::check_quote_once_at(
                &restarted,
                &read,
                &chain,
                config,
                quote,
                now + Duration::seconds(60)
            )
            .await?
            .is_none()
        );
        restarted.close().await;
        // At exactly 24 hours the oldest claim leaves the rolling window, and UTC-day usage is new.
        let tomorrow = now + Duration::days(1);
        let one = scanner::ScanConfig {
            quote_checks_per_day: 1,
            ..config
        };
        ensure!(
            scanner::check_quote_once_at(pool, &read, &chain, one, quote, tomorrow)
                .await?
                .is_some()
        );
        let heads = read.finalized_reads();
        // Rolling slots are available 15 seconds later, but the durable daily cap blocks RPC.
        ensure!(
            scanner::check_quote_once_at(
                pool,
                &read,
                &chain,
                one,
                quote,
                tomorrow + Duration::seconds(15)
            )
            .await?
            .is_none()
        );
        ensure!(read.finalized_reads() == heads);
        sqlx::query("UPDATE quotes SET status='cancelled',closed_at=$1 WHERE id=$2")
            .bind(now)
            .bind(quote)
            .execute(pool)
            .await?;
        ensure!(
            scanner::check_quote_once_at(
                pool,
                &read,
                &chain,
                config,
                quote,
                tomorrow + Duration::days(1)
            )
            .await?
            .is_none()
        );
        ensure!(read.finalized_reads() == heads);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hot_discovery_uses_any_recent_quote_and_seven_days_of_chain_deposit_activity() -> Result<()>
{
    with_database(async |d| {
        let pool = &d.app_pool;
        let now = Utc::now();
        let quote_cutoff = now - Duration::hours(24);
        let deposit_cutoff = now - Duration::days(7);
        let hot_quote = address(d, 100).await?;
        let cold = address(d, 100).await?;
        let hot_deposit = address(d, 100).await?;
        let old_deposit = address(d, 100).await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET created_at=$1",
            quote_cutoff - Duration::seconds(1),
        )
        .await?;
        // The cancelled quote fixture qualifies, including at the exact time boundary.
        sqlx::query("UPDATE quotes SET created_at=$1 WHERE address_id=$2")
            .bind(quote_cutoff)
            .bind(hot_quote.id)
            .execute(pool)
            .await?;
        for (a, block_time) in [
            (&hot_deposit, deposit_cutoff),
            (&old_deposit, deposit_cutoff - Duration::seconds(1)),
        ] {
            let mut log = transfer(a, 150);
            log.tx_hash = B256::from_slice(a.id.as_bytes().repeat(2).as_slice());
            log.block_time = block_time;
            db::insert_deposit(pool, &provisional(log, a)).await?;
        }
        let (page, more) =
            db::hot_address_page(pool, 1, None, quote_cutoff, deposit_cutoff).await?;
        let ids: BTreeSet<_> = page.iter().map(|a| a.id).collect();
        ensure!(ids == BTreeSet::from([hot_quote.id, hot_deposit.id]) && !more);
        // Ingestion happened today for both deposits; only the recent chain timestamp qualifies.
        let later = db::hot_address_page(
            pool,
            1,
            None,
            quote_cutoff,
            deposit_cutoff + Duration::microseconds(1),
        )
        .await?
        .0;
        ensure!(later.iter().all(|a| a.id != hot_deposit.id));
        // A new quote on the same address is visible immediately without a cache refresh.
        sqlx::query(
            "INSERT INTO quotes(id,account_id,livemode,customer_id,route,amount_atomic,\
                price_scaled,credit_minor,expires_at,status,closed_at,route_version,\
                settings_revision_id,terms,address_id,window_start) SELECT $1,account_id,\
                livemode,customer_id,route,amount_atomic,price_scaled,credit_minor,expires_at,\
                status,closed_at,route_version,settings_revision_id,terms,address_id,\
                window_start FROM quotes WHERE address_id=$2",
        )
        .bind(Uuid::new_v4())
        .bind(cold.id)
        .execute(pool)
        .await?;
        let page = db::hot_address_page(pool, 1, None, quote_cutoff, deposit_cutoff)
            .await?
            .0;
        ensure!(page.iter().any(|a| a.id == cold.id));
        let mut read = Reader::new(200);
        read.logs.push(transfer(&cold, 150));
        scanner::initialize_chain(pool, 1, &read, &read).await?;
        let chain = chain_at_depth(2);
        ensure!(
            scanner::fast_once(pool, &read, &chain, Default::default())
                .await?
                .inserted
                == 1
        );
        ensure!(
            read.requests
                .lock()
                .unwrap()
                .iter()
                .all(|(recipients, _, _)| !recipients.contains(&old_deposit.address))
        );
        ensure!(
            marker(d, cold.id).await?.is_none(),
            "fast discovery published negative evidence"
        );
        let mut wider_read = Reader::new(300);
        let mut log = transfer(&old_deposit, 250);
        log.tx_hash = B256::repeat_byte(0xbb);
        wider_read.logs.push(log);
        let config = scanner::ScanConfig {
            quote_window_hours: 48,
            ..Default::default()
        };
        ensure!(
            scanner::fast_once(pool, &wider_read, &chain, config)
                .await?
                .inserted
                == 1
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hot_discovery_pages_are_bounded_and_a_failed_page_does_not_advance_the_cursor()
-> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let cold = address(d, 100).await?;
        sql::execute(pool, "UPDATE quotes SET created_at=now()-interval '2 days'").await?;
        let customer_id = sql::value_for(
            pool,
            "SELECT customer_id FROM quotes WHERE address_id=$1",
            cold.id,
        )
        .await?;
        for i in 1..=1001_u64 {
            seed::insert_address(
                pool,
                &NewAddress {
                    salt: B256::from(U256::from(i)),
                    address: Address::from_word(U256::from(i).into()),
                    ..NewAddress::of(customer_id, 0)
                },
            )
            .await?;
        }
        let last: String = sql::value_for(
            pool,
            "SELECT address FROM addresses WHERE id<>$1 ORDER BY id DESC LIMIT 1",
            cold.id,
        )
        .await?;
        let mut read = Reader::new(200);
        scanner::initialize_chain(pool, 1, &read, &read).await?;
        let first: Uuid = sql::value_for(
            pool,
            "SELECT id FROM addresses WHERE id<>$1 ORDER BY id LIMIT 1",
            cold.id,
        )
        .await?;
        let first = db::get_address(pool, first)
            .await?
            .context("first hot address")?;
        read.logs.push(transfer(&first, 150));
        db::commit_head_scan(
            pool,
            1,
            100,
            200,
            &[db::NewPendingTransfer {
                chain_id: 1,
                tx_hash: B256::repeat_byte(0xbb),
                receipt_log_index: 0,
                log_index: 0,
                block_number: 200,
                block_hash: hash(200),
                block_time: time(200),
                address_id: cold.id,
                asset_contract: route().asset.contract,
                from_address: Address::repeat_byte(0x44),
                amount_atomic: atomic(1000),
            }],
        )
        .await?;
        read.fail_recipient = Some(last.parse()?);
        let chain = chain_at_depth(2);
        ensure!(
            scanner::fast_once(pool, &read, &chain, Default::default())
                .await
                .is_err()
        );
        ensure!(db::get_confirmed_cursor(pool, 1).await?.is_none());
        let count = deposits(pool).await?;
        ensure!(
            count == 1,
            "the completed page did not record its candidate"
        );
        read.requests.lock().unwrap().clear();
        read.fail_recipient = None;
        scanner::fast_once(pool, &read, &chain, Default::default()).await?;
        {
            let requests = read.requests.lock().unwrap();
            ensure!(requests.len() == 2 && requests[0].0.len() == 1000 && requests[1].0.len() == 1);
            ensure!(
                requests
                    .iter()
                    .all(|(recipients, _, _)| !recipients.contains(&cold.address))
            );
        }
        ensure!(db::get_confirmed_cursor(pool, 1).await? == Some(199));
        let pending: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM pending_transfers WHERE address_id=$1",
            cold.id,
        )
        .await?;
        ensure!(
            pending == 1,
            "hot discovery removed an unqueried cold pending view"
        );
        ensure!(
            deposits(pool).await? == 1,
            "retry duplicated the committed page candidate"
        );
        Ok(())
    })
    .await
}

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
                    let admitted = db::chain_reads::admit_address(&mut tx, 1, 1000).await?;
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
            db::chain_reads::admit_address(&mut tx, 1, 1000).await?
                == db::chain_reads::AddressAdmission::NotReady
        );
        tx.rollback().await?;
        let reader = Reader::new(10000);
        scanner::initialize_chain(pool, 1, &reader, &reader).await?;
        let mut tx = pool.begin().await?;
        ensure!(
            db::chain_reads::admit_address(&mut tx, 1, 1000).await?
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
            db::chain_reads::admit_address(&mut tx, 1, 1000).await?
                == db::chain_reads::AddressAdmission::CapacityReached
        );
        tx.rollback().await?;
        let mut tx = pool.begin().await?;
        ensure!(
            db::chain_reads::admit_address(&mut tx, 1, 1001).await?
                == db::chain_reads::AddressAdmission::CapacityReached
        );
        ensure!(
            db::chain_reads::admit_address(&mut tx, 1, 1002).await?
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
            origin: (Address::repeat_byte(4), 9),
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
        verify.factory.as_mut().unwrap().origin.1 += 1;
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
            origin: (Address::repeat_byte(4), 9),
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
