//! Read-only fast discovery and atomic dual-source finalized coverage (§2.1–2.2).
use crate::{db, routes::RouteSet};
use alloy_primitives::{Address, U256};
use chrono::{DateTime, Utc};
use db::chain_reads::{self, Boundary};
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use topup_adapters::chain::evm::{
    ChainError, ChainReader, FinalizedHead, FinalizedReader, TransferLog, TransferRules,
};
use topup_core::deposit::{DepositState, RejectReason};
use topup_core::route::{ChainConfig, Confirmations};

mod coverage;
pub use coverage::{coverage_once, coverage_round};

/// Read discovery cadence; coverage is independent of fast cursor advances.
pub const FAST_INTERVAL: Duration = Duration::from_secs(300);
/// Additional read-only rounds for fresh open quotes, sharing every twentieth tick with fast
/// discovery. Ticks between minute scans stop at half the daily budget, so a busy day keeps
/// one-minute rounds for its later quotes.
pub const FRESH_QUOTE_INTERVAL: Duration = Duration::from_secs(15);
/// Cadence that may spend the whole daily fresh-quote budget.
const FRESH_MINUTE_INTERVAL: Duration = Duration::from_secs(60);
/// Validate and publish finalized checkpoints independently of log coverage.
pub const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(600);
/// Complete negative evidence cadence, staggered across configured chains.
pub const COVERAGE_INTERVAL: Duration = Duration::from_secs(3_600);
/// Observation-only chains retain their contract recovery cadence.
pub const CONTRACT_RECOVERY_INTERVAL: Duration = Duration::from_secs(60);
/// Inclusive normal round limit.
pub const COVERAGE_LIMIT: u64 = 3_000;
/// Backlogs above the normal limit catch up at this inclusive limit, 64 hours of 12 s blocks.
pub const CATCHUP_LIMIT: u64 = 19_200;
/// Base's and Base Sepolia's catch-up limit, 3.2 hours of 200 ms blocks. They make 18,000 blocks
/// an hour, so [`CATCHUP_LIMIT`] would only just keep up with the hourly rounds.
pub const BASE_CATCHUP_LIMIT: u64 = 57_600;

/// Activity windows for single-provider discovery; dual coverage always includes every address.
#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScanConfig {
    /// Any quote created within this many hours makes its address hot, regardless of state.
    pub quote_window_hours: u32,
    /// A deposit's chain block time keeps its address hot for this many days.
    pub deposit_window_days: u32,
    /// Extra fresh-quote rounds per payment chain and UTC day; zero disables them.
    #[serde(skip_serializing_if = "is_zero")]
    pub fresh_quote_rounds_per_day: u32,
    /// On-demand quote checks per payment chain and UTC day; zero disables them.
    #[serde(skip_serializing_if = "is_zero")]
    pub quote_checks_per_day: u32,
}
impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            quote_window_hours: 24,
            deposit_window_days: 7,
            fresh_quote_rounds_per_day: 0,
            quote_checks_per_day: 0,
        }
    }
}
fn is_zero(value: &u32) -> bool {
    *value == 0
}
impl ScanConfig {
    pub(crate) fn validate(self) -> Result<(), String> {
        if !(1..=8_760).contains(&self.quote_window_hours) {
            return Err("discovery.quote_window_hours must be an integer from 1 to 8760".into());
        }
        if !(1..=365).contains(&self.deposit_window_days) {
            return Err("discovery.deposit_window_days must be an integer from 1 to 365".into());
        }
        if self.fresh_quote_rounds_per_day > 1_440 {
            return Err(
                "discovery.fresh_quote_rounds_per_day must be an integer from 0 to 1440".into(),
            );
        }
        if self.quote_checks_per_day > 1_440 {
            return Err("discovery.quote_checks_per_day must be an integer from 0 to 1440".into());
        }
        Ok(())
    }
}
// Preserve a deadline's phase even if its tick was skipped during a slow RPC round.
fn round_due(
    next: &mut tokio::time::Instant,
    now: tokio::time::Instant,
    interval: Duration,
) -> bool {
    if now < *next {
        return false;
    }
    let periods = now
        .duration_since(*next)
        .as_secs()
        .checked_div(interval.as_secs())
        .unwrap_or(0)
        .saturating_add(1);
    *next += interval.saturating_mul(u32::try_from(periods).unwrap_or(u32::MAX));
    true
}
/// Which share of the daily budget a fresh-quote round may claim: a minute scan once one is due,
/// however late its tick, and otherwise a fast one.
pub fn fresh_pace(next_minute: &mut tokio::time::Instant, now: tokio::time::Instant) -> FreshPace {
    if round_due(next_minute, now, FRESH_MINUTE_INTERVAL) {
        FreshPace::Minute
    } else {
        FreshPace::Fast
    }
}
/// Per-chain checkpoint announcements used by finality and reconciliation.
#[derive(Clone, Debug)]
pub struct FinalizedHeads(Arc<tokio::sync::watch::Sender<BTreeMap<u64, FinalizedHead>>>);
impl Default for FinalizedHeads {
    fn default() -> Self {
        Self(Arc::new(tokio::sync::watch::Sender::new(BTreeMap::new())))
    }
}
impl FinalizedHeads {
    /// Publish an agreed checkpoint advance.
    pub fn publish(&self, chain: u64, head: FinalizedHead) -> bool {
        self.0.send_if_modified(|heads| {
            if heads
                .get(&chain)
                .is_some_and(|old| old.number >= head.number)
            {
                return false;
            }
            heads.insert(chain, head);
            true
        })
    }
    /// Last announced checkpoint.
    pub fn get(&self, chain: u64) -> Option<FinalizedHead> {
        self.0.borrow().get(&chain).copied()
    }
    /// Subscribe to checkpoint advances.
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<BTreeMap<u64, FinalizedHead>> {
        self.0.subscribe()
    }
}
/// A failed round commits no ledger, coverage, address, compatibility cursor or cleanup writes.
#[derive(Debug, thiserror::Error)]
pub enum ScannerError {
    /// Invalid route settings.
    #[error("invalid scanner configuration: {0}")]
    Configuration(String),
    /// One endpoint could not supply complete evidence.
    #[error("{0}")]
    Chain(#[from] ChainError),
    /// One named endpoint failed a checkpoint read.
    #[error("{endpoint} endpoint: {error}")]
    Endpoint {
        /// `read` or `verify`.
        endpoint: &'static str,
        /// The failed read.
        error: ChainError,
    },
    /// Persistence failed.
    #[error("{0}")]
    Database(#[from] sqlx::Error),
    /// Independently derived evidence disagreed.
    #[error("dual-source chain evidence disagreed")]
    Disagreement,
    /// Addresses, coverage or the unverified deposit set changed during the read round.
    #[error("coverage snapshot changed; retry the round")]
    SnapshotChanged,
    /// A transfer did not pay a snapshotted address.
    #[error("transfer recipient {0:#x} is not tracked")]
    UnknownRecipient(Address),
    /// A supervised task stopped.
    #[error("scanner task failed: {0}")]
    Task(String),
}
impl ScannerError {
    /// The failing endpoint and bounded reason of a checkpoint round, for logs and metrics.
    fn checkpoint_failure(&self) -> (&'static str, &'static str) {
        let (endpoint, error) = match self {
            Self::Endpoint { endpoint, error } => (*endpoint, error),
            Self::Disagreement => return ("both", "disagreement"),
            Self::Database(_) => return ("none", "database"),
            _ => return ("none", "other"),
        };
        let reason = match error {
            ChainError::FinalizedHeadRegressed { .. } => "finalized_regressed",
            ChainError::MissingField(_) => "missing_header",
            ChainError::Transport(error) if error.is_timeout() => "timeout",
            ChainError::Transport(_) | ChainError::Rpc(_) => "transport",
            _ => "other",
        };
        (endpoint, reason)
    }
}
/// Current token routing of a single payment chain.
#[derive(Clone, Debug)]
pub struct ChainRoutes {
    /// Attested chain configuration.
    pub chain: ChainConfig,
    pub(crate) routes: BTreeMap<Address, (String, u64)>,
    pub(crate) rules: TransferRules,
}
/// A conservative floor, independent of live prices or customer settings. Stablecoins are
/// valued at $1; using the upper peg-band price is deliberately more permissive. Quote locks
/// bypass the spot credit minimum, so lower this bound by the largest allowed tolerance too.
fn guaranteed_floor(route: &topup_core::route::RouteFile) -> topup_core::money::AtomicAmount {
    use topup_core::{money::AtomicAmount, route::PricingMode};
    let atomic = route.merchant.min_deposit_atomic.min;
    if route.pricing.mode != PricingMode::Stablecoin {
        return atomic;
    }
    let derived = (|| {
        let ceil_div = |n: U256, d: U256| {
            n.checked_div(d)?
                .checked_add(U256::from(!n.checked_rem(d)?.is_zero()))
        };
        let scale = U256::from(10).checked_pow(U256::from(route.asset.decimals))?;
        let numerator = U256::from(route.merchant.min_amount.min)
            .checked_mul(scale)?
            .checked_mul(U256::from(10_000_u16))?;
        let denominator = U256::from(100_u16).checked_mul(U256::from(
            10_000_u32.checked_add(u32::from(route.pricing.peg_band_bps.value()))?,
        ))?;
        let smallest_quote = ceil_div(numerator, denominator)?;
        ceil_div(
            smallest_quote.checked_mul(U256::from(
                10_000_u16.checked_sub(route.merchant.quote_tolerance_bps.max.value())?,
            ))?,
            U256::from(10_000_u16),
        )
    })()
    .map(AtomicAmount::new)
    .unwrap_or_default();
    atomic.max(derived)
}

/// Group current token routes by payment chain.
pub fn chain_routes(routes: &RouteSet) -> Vec<ChainRoutes> {
    routes
        .chain_ids()
        .filter_map(|chain| {
            Some(ChainRoutes {
                chain: routes.chain(chain)?.clone(),
                rules: TransferRules {
                    minimums: routes
                        .routes()
                        .iter()
                        .filter(|r| r.chain.chain_id == chain)
                        .fold(BTreeMap::new(), |mut floors, r| {
                            floors
                                .entry(r.asset.contract)
                                .and_modify(|floor: &mut topup_core::money::AtomicAmount| {
                                    *floor = (*floor).min(guaranteed_floor(r))
                                })
                                .or_insert(guaranteed_floor(r));
                            floors
                        }),
                    ignored_blocks: BTreeSet::new(),
                },
                routes: routes
                    .current()
                    .filter(|r| r.chain.chain_id == chain)
                    .map(|r| (r.asset.contract, (r.route.clone(), r.version)))
                    .collect(),
            })
        })
        .collect()
}
/// Counts from one committed coverage round.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanStats {
    /// Newly inserted receipt positions.
    pub inserted: u64,
    /// Actually covered end, never the distant checkpoint.
    pub cursor: u64,
    /// Agreed checkpoint height.
    pub finalized: u64,
    /// Addresses whose own dual backfill reached the cursor.
    pub backfilled_addresses: u64,
    /// Additional history remains for later scheduled rounds.
    pub work_remaining: bool,
    /// Independently reverified factory events.
    pub factory: db::FactoryCommit,
}
/// Initialize every healthy chain before the API can issue on it. Failed chains retry in their loop.
pub async fn initialize_cursors(pool: &PgPool, routes: &RouteSet) -> Result<(), ScannerError> {
    db::rpc::check_start(pool, &routes.chain_ids().collect::<Vec<_>>()).await?;
    for chain in routes.chain_ids() {
        let a = routes
            .provider(chain, 0)
            .map_err(|e| ScannerError::Configuration(e.to_string()))?;
        let b = routes
            .provider(chain, 1)
            .map_err(|e| ScannerError::Configuration(e.to_string()))?;
        if (!a.contract_ready() || !b.contract_ready())
            && !crate::contracts::check_and_enforce(pool, a, b, chain, routes.routes()).await?
        {
            continue;
        }
        let read = FinalizedReader::new(
            routes
                .provider(chain, 0)
                .map_err(|e| ScannerError::Configuration(e.to_string()))?
                .clone(),
        );
        let verify = FinalizedReader::new(
            routes
                .provider(chain, 1)
                .map_err(|e| ScannerError::Configuration(e.to_string()))?
                .clone(),
        );
        if let Err(error) = initialize_chain(pool, chain, &read, &verify).await {
            tracing::warn!(chain_id=chain,%error,"chain initialization waits for both endpoints");
        }
    }
    Ok(())
}
/// New chains start at the agreed checkpoint; upgrades include the oldest address's creation block.
pub async fn initialize_chain<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    chain: u64,
    read: &R,
    verify: &V,
) -> Result<Boundary, ScannerError> {
    let checkpoint = crate::checkpoint::advance(pool, chain, read, verify).await?;
    let chain_key = i64::try_from(chain).map_err(|_| ScannerError::SnapshotChanged)?;
    for _ in 0..3 {
        let existing = chain_reads::coverage(pool, chain).await?;
        let first: Option<i64> =
            sqlx::query_scalar("SELECT min(created_block) FROM addresses WHERE chain_id=$1")
                .bind(chain_key)
                .fetch_one(pool)
                .await?;
        let boundary = if let Some(existing) = existing {
            existing
        } else {
            let start = first
                .map(|n| u64::try_from(n).map(|n| n.saturating_sub(1)))
                .transpose()
                .map_err(|_| ScannerError::SnapshotChanged)?
                .unwrap_or(checkpoint.number)
                .min(checkpoint.number);
            let (a, b) = tokio::try_join!(read.header(start), verify.header(start))?;
            if a != b {
                return Err(ScannerError::Disagreement);
            }
            Boundary {
                number: start,
                hash: a.0,
                time: a.1,
            }
        };
        let mut tx = pool.begin().await?;
        db::rpc::guard_in(&mut tx, chain).await?;
        let durable: Option<i64> =
            sqlx::query_scalar("SELECT through_block FROM chain_coverage WHERE chain_id=$1")
                .bind(chain_key)
                .fetch_optional(&mut *tx)
                .await?;
        let current_first: Option<i64> =
            sqlx::query_scalar("SELECT min(created_block) FROM addresses WHERE chain_id=$1")
                .bind(chain_key)
                .fetch_one(&mut *tx)
                .await?;
        if durable.and_then(|n| u64::try_from(n).ok()) != existing.map(|b| b.number)
            || current_first != first
        {
            tx.rollback().await?;
            continue;
        }
        chain_reads::initialize_coverage_in(&mut tx, chain, boundary).await?;
        tx.commit().await?;
        return Ok(boundary);
    }
    Err(ScannerError::SnapshotChanged)
}
/// Discover hot recipients in bounded pages; candidates remain provisional until dual agreement.
pub async fn fast_once<R: ChainReader>(
    pool: &PgPool,
    read: &R,
    routes: &ChainRoutes,
    config: ScanConfig,
) -> Result<db::ScanCommit, ScannerError> {
    config.validate().map_err(ScannerError::Configuration)?;
    discover_once(pool, read, routes, Discovery::Hot(config), Utc::now()).await
}

/// The budget share of a fresh-quote tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshPace {
    /// A minute scan is due, which may claim the entire daily budget.
    Minute,
    /// A tick between minute scans, which claims only while under half of it.
    Fast,
}

/// Result of an optional fresh-quote discovery tick; exhaustion leaves normal discovery running.
#[derive(Debug)]
pub enum FreshQuoteRound {
    /// No eligible quotes, so no budget claim or RPC call was made.
    Empty,
    /// Disabled or today's persisted budget is exhausted; no RPC call was made.
    BudgetExhausted,
    /// Half of today's budget is spent, so only minute scans still run; no RPC call was made.
    FastBudgetSpent,
    /// Candidates went through the same provisional ingestion as normal fast discovery.
    Scanned(db::ScanCommit),
}

/// Read-only fresh-quote discovery with an explicit clock for deterministic admission and selection.
/// It re-reads from the normal fast cursor without advancing it: other hot recipients must still
/// be scanned by the five-minute round. Duplicate candidates retain the existing insert semantics.
pub async fn fresh_quote_once_at<R: ChainReader>(
    pool: &PgPool,
    read: &R,
    routes: &ChainRoutes,
    config: ScanConfig,
    pace: FreshPace,
    now: DateTime<Utc>,
) -> Result<FreshQuoteRound, ScannerError> {
    config.validate().map_err(ScannerError::Configuration)?;
    let chain = routes.chain.chain_id;
    let outcome = async {
        let first = Discovery::Fresh.page(pool, chain, None, now).await?;
        if first.0.is_empty() {
            return Ok(FreshQuoteRound::Empty);
        }
        let (limit, refused) = match pace {
            FreshPace::Minute => (
                config.fresh_quote_rounds_per_day,
                FreshQuoteRound::BudgetExhausted,
            ),
            FreshPace::Fast => (
                config.fresh_quote_rounds_per_day / 2,
                FreshQuoteRound::FastBudgetSpent,
            ),
        };
        if limit == 0
            || !db::daily_budgets::claim_on(
                pool,
                now.date_naive(),
                &format!("fresh_quote:{chain}"),
                i32::try_from(limit).map_err(|_| ScannerError::SnapshotChanged)?,
            )
            .await?
        {
            return Ok(refused);
        }
        // Claim before the first network call; failures/cancellation also spend this round.
        topup_adapters::chain::evm::metrics::fresh_quote_workload(discover_pages(
            pool,
            read,
            routes,
            Discovery::Fresh,
            now,
            first,
        ))
        .await
        .map(FreshQuoteRound::Scanned)
    }
    .await;
    crate::observability::metrics::fresh_quote_round(
        chain,
        match &outcome {
            Ok(FreshQuoteRound::Empty) => "empty",
            Ok(FreshQuoteRound::BudgetExhausted) => "budget_exhausted",
            Ok(FreshQuoteRound::FastBudgetSpent) => "fast_budget_spent",
            Ok(FreshQuoteRound::Scanned(_)) => "scanned",
            Err(_) => "failed",
        },
    );
    outcome
}

/// Discover one admitted quote address without advancing the normal fast cursor.
/// Admission and its rolling/day limits are durable; non-open and expired quotes cost no RPC.
pub async fn check_quote_once_at<R: ChainReader>(
    pool: &PgPool,
    read: &R,
    routes: &ChainRoutes,
    config: ScanConfig,
    quote: uuid::Uuid,
    now: DateTime<Utc>,
) -> Result<Option<db::ScanCommit>, ScannerError> {
    config.validate().map_err(ScannerError::Configuration)?;
    let Some(address) = crate::quote_checks::claim_at(
        pool,
        quote,
        routes.chain.chain_id,
        config.quote_checks_per_day,
        now,
    )
    .await?
    else {
        return Ok(None);
    };
    let first = Discovery::Address(address)
        .page(pool, routes.chain.chain_id, None, now)
        .await?;
    if first.0.is_empty() {
        return Ok(None);
    }
    topup_adapters::chain::evm::metrics::quote_check_workload(discover_pages(
        pool,
        read,
        routes,
        Discovery::Address(address),
        now,
        first,
    ))
    .await
    .map(Some)
}

#[derive(Clone, Copy)]
enum Discovery {
    Hot(ScanConfig),
    Fresh,
    Address(uuid::Uuid),
}
impl Discovery {
    async fn page(
        self,
        pool: &PgPool,
        chain: u64,
        after: Option<uuid::Uuid>,
        now: DateTime<Utc>,
    ) -> Result<(Vec<db::ScanAddress>, bool), sqlx::Error> {
        match self {
            Self::Fresh => db::scanner::fresh_quote_address_page(pool, chain, after, now).await,
            Self::Address(id) => {
                if after.is_some() {
                    return Ok((Vec::new(), false));
                }
                Ok((
                    db::scanner::scan_single_address(pool, chain, id)
                        .await?
                        .into_iter()
                        .collect(),
                    false,
                ))
            }
            Self::Hot(config) => {
                db::scanner::hot_address_page(
                    pool,
                    chain,
                    after,
                    now - chrono::Duration::hours(i64::from(config.quote_window_hours)),
                    now - chrono::Duration::days(i64::from(config.deposit_window_days)),
                )
                .await
            }
        }
    }
}
async fn discover_once<R: ChainReader>(
    pool: &PgPool,
    read: &R,
    routes: &ChainRoutes,
    selection: Discovery,
    now: DateTime<Utc>,
) -> Result<db::ScanCommit, ScannerError> {
    let first = selection
        .page(pool, routes.chain.chain_id, None, now)
        .await?;
    discover_pages(pool, read, routes, selection, now, first).await
}
async fn discover_pages<R: ChainReader>(
    pool: &PgPool,
    read: &R,
    routes: &ChainRoutes,
    selection: Discovery,
    now: DateTime<Utc>,
    first: (Vec<db::ScanAddress>, bool),
) -> Result<db::ScanCommit, ScannerError> {
    let chain = routes.chain.chain_id;
    let coverage = chain_reads::coverage(pool, chain)
        .await?
        .ok_or(ScannerError::SnapshotChanged)?;
    let latest = read.latest_header().await?.number;
    let heads = match routes.chain.confirmations {
        Confirmations::Depth(_) => topup_core::route::ChainHeads {
            latest: Some(latest),
            safe: None,
            finalized: coverage.number,
        },
        Confirmations::Finalized => topup_core::route::ChainHeads {
            latest: Some(latest),
            safe: None,
            finalized: coverage.number,
        },
        Confirmations::Safe => read.confirmation_heads(routes.chain.confirmations).await?,
    };
    let cursor = db::get_confirmed_cursor(pool, chain)
        .await?
        .unwrap_or(coverage.number);
    let from = cursor.saturating_add(1);
    let mut commit = db::ScanCommit {
        inserted: 0,
        unsupported_inserted: 0,
        inserted_positions: Vec::new(),
    };
    if from <= latest {
        let mut page = first;
        loop {
            let (addresses, more) = page;
            if addresses.is_empty() {
                break;
            }
            let after = addresses.last().map(|address| address.id);
            let ids: Vec<_> = addresses.iter().map(|address| address.id).collect();
            let index: BTreeMap<_, _> = addresses.into_iter().map(|a| (a.address, a)).collect();
            tracing::debug!(
                chain_id = chain,
                from,
                latest,
                addresses = index.len(),
                "fast discovery hot page"
            );
            let recipients: Vec<_> = index.keys().copied().collect();
            let mut deposits = Vec::new();
            let mut pending = Vec::new();
            let proven = db::scanner::proven_log_positions(pool, chain, &ids, from, latest).await?;
            let mut rules = routes.rules.clone();
            rules.ignored_blocks =
                db::ignored::historical_groups(pool, chain, &ids, from, latest).await?;
            for log in read
                .discovery_logs(&recipients, from, latest, &rules, &proven)
                .await?
            {
                let Some(address) = index.get(&log.to) else {
                    return Err(ScannerError::UnknownRecipient(log.to));
                };
                if !routes.routes.contains_key(&log.token)
                    || log.block_number < address.created_block
                    || log.amount.value().is_zero()
                {
                    continue;
                }
                if routes.chain.confirmations.reached(log.block_number, heads) {
                    deposits.push(resolve_log(log, address, routes, Utc::now()));
                } else if log.block_number > coverage.number {
                    pending.push(db::NewPendingTransfer {
                        chain_id: chain,
                        tx_hash: log.tx_hash,
                        receipt_log_index: log.receipt_log_index,
                        log_index: log.log_index,
                        block_number: log.block_number,
                        block_hash: log.block_hash,
                        block_time: log.block_time,
                        address_id: address.id,
                        asset_contract: log.token,
                        from_address: log.from,
                        amount_atomic: log.amount,
                    });
                }
            }
            let mut tx = pool.begin().await?;
            db::rpc::guard_in(&mut tx, chain).await?;
            let committed =
                db::scanner::insert_deposits_in(&mut tx, &deposits, db::Evidence::Confirmed)
                    .await?;
            db::pending::commit_head_page_in(&mut tx, chain, from, latest, &pending, Some(&ids))
                .await?;
            tx.commit().await?;
            commit.inserted += committed.inserted;
            commit.unsupported_inserted += committed.unsupported_inserted;
            commit
                .inserted_positions
                .extend(committed.inserted_positions);
            if !more {
                break;
            }
            page = selection.page(pool, chain, after, now).await?;
        }
    }
    // A failed page leaves the cursor unchanged, so retrying also revisits committed pages.
    if matches!(selection, Discovery::Hot(_)) {
        db::commit_confirmed_scan(pool, chain, &[], routes.chain.confirmations.horizon(heads))
            .await?;
    }
    Ok(commit)
}

/// Validate and publish checkpoints even while coverage fails or has not yet run.
pub async fn checkpoint_loop<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    chain: u64,
    readers: (&R, &V),
    heads: &FinalizedHeads,
    ready: impl Fn() -> (bool, bool),
    cancellation: &CancellationToken,
) {
    let monitor = crate::observability::CronMonitor::checkpoint_scanner(chain);
    let mut interval = tokio::time::interval(CHECKPOINT_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! { _ = cancellation.cancelled() => break, _ = interval.tick() => {} }
        let not_ready = match ready() {
            (true, true) => None,
            (false, true) => Some("read"),
            (true, false) => Some("verify"),
            (false, false) => Some("both"),
        };
        if let Some(endpoint) = not_ready {
            monitor.check_in(false);
            crate::observability::metrics::checkpoint_failure(chain, endpoint, "not_ready");
            tracing::warn!(
                chain_id = chain,
                endpoint,
                reason = "not_ready",
                "checkpoint waits; no advance published"
            );
            continue;
        }
        let result = tokio::select! {
            _ = cancellation.cancelled() => break,
            result = crate::checkpoint::advance(pool, chain, readers.0, readers.1) => result,
        };
        monitor.check_in(result.is_ok());
        match result {
            Ok(checkpoint) => {
                heads.publish(
                    chain,
                    FinalizedHead {
                        number: checkpoint.number,
                        time: checkpoint.time,
                    },
                );
            }
            Err(error) => {
                let (endpoint, reason) = error.checkpoint_failure();
                crate::observability::metrics::checkpoint_failure(chain, endpoint, reason);
                tracing::warn!(chain_id=chain,endpoint,reason,%error,"checkpoint waits; no advance published")
            }
        }
    }
}

/// Hourly dual coverage uses only published DB checkpoints; failures do not stop checkpoint checks.
pub async fn coverage_loop<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    chain: &ChainRoutes,
    readers: (&R, &V),
    stagger: Duration,
    ready: impl Fn() -> bool,
    cancellation: &CancellationToken,
) {
    let monitor = crate::observability::CronMonitor::coverage_scanner(chain.chain.chain_id);
    let mut interval =
        tokio::time::interval_at(tokio::time::Instant::now() + stagger, COVERAGE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! { _ = cancellation.cancelled() => break, _ = interval.tick() => {} }
        if !ready() {
            monitor.check_in(false);
            continue;
        }
        let result = tokio::select! {
            _ = cancellation.cancelled() => break,
            result = coverage_round(pool,readers.0,readers.1,chain) => result,
        };
        monitor.check_in(result.is_ok());
        match result {
            Ok(stats) => tracing::debug!(
                chain_id = chain.chain.chain_id,
                ?stats,
                "dual coverage committed"
            ),
            Err(ScannerError::Disagreement) => tracing::warn!(
                tags.alert = "TopupRpcDisagreement",
                chain_id = chain.chain.chain_id,
                "coverage evidence disagreed; no range committed"
            ),
            Err(error) => {
                tracing::warn!(chain_id=chain.chain.chain_id,%error,"coverage waits; no range committed")
            }
        }
    }
}

/// Supervise independent per-chain cadences without stopping the API on an endpoint error.
pub async fn run(
    pool: PgPool,
    routes: &RouteSet,
    config: ScanConfig,
    heads: FinalizedHeads,
    cancellation: CancellationToken,
) -> Result<(), ScannerError> {
    config.validate().map_err(ScannerError::Configuration)?;
    let mut tasks = tokio::task::JoinSet::new();
    for pair in routes.rpc().values() {
        let pair = pair.clone();
        let token = cancellation.clone();
        tasks.spawn(async move {
            crate::rpc_runtime::recover(pair, token).await;
        });
    }
    for (offset, chain) in chain_routes(routes).into_iter().enumerate() {
        let read = FinalizedReader::new(
            routes
                .provider(chain.chain.chain_id, 0)
                .map_err(|e| ScannerError::Configuration(e.to_string()))?
                .clone(),
        );
        let verify = FinalizedReader::new(
            routes
                .provider(chain.chain.chain_id, 1)
                .map_err(|e| ScannerError::Configuration(e.to_string()))?
                .clone(),
        );
        let contract_routes = routes.routes().to_vec();
        let contract_read = routes
            .provider(chain.chain.chain_id, 0)
            .map_err(|e| ScannerError::Configuration(e.to_string()))?
            .clone();
        let contract_verify = routes
            .provider(chain.chain.chain_id, 1)
            .map_err(|e| ScannerError::Configuration(e.to_string()))?
            .clone();
        let fast_pool = pool.clone();
        let fast_read = FinalizedReader::new(
            routes
                .provider(chain.chain.chain_id, 0)
                .map_err(|e| ScannerError::Configuration(e.to_string()))?
                .clone(),
        );
        let fast_chain = chain.clone();
        let fast_token = cancellation.clone();
        tasks.spawn(async move {
            let monitor = crate::observability::CronMonitor::fast_scanner(fast_chain.chain.chain_id);
            let start = tokio::time::Instant::now();
            let mut next_regular = start;
            let mut next_minute = start;
            let mut interval = tokio::time::interval_at(start, FRESH_QUOTE_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! { _ = fast_token.cancelled() => break, _ = interval.tick() => {} }
                let now = tokio::time::Instant::now();
                let regular = round_due(&mut next_regular, now, FAST_INTERVAL);
                if !regular {
                    if config.fresh_quote_rounds_per_day == 0
                        || !contract_read.contract_ready() || !contract_verify.contract_ready()
                        || crate::reconciler::chain_is_blocked(&fast_pool,fast_chain.chain.chain_id).await.unwrap_or(true) {
                        continue;
                    }
                    let pace = fresh_pace(&mut next_minute, now);
                    let result = tokio::select! {
                        _ = fast_token.cancelled() => break,
                        result = fresh_quote_once_at(&fast_pool,&fast_read,&fast_chain,config,pace,Utc::now()) => result,
                    };
                    if let Err(error) = result { tracing::warn!(chain_id=fast_chain.chain.chain_id,%error,"fresh quote discovery waits"); }
                    continue;
                }
                // The regular round scans every open quote, so it also serves the minute scan.
                fresh_pace(&mut next_minute, now);
                if crate::reconciler::chain_is_blocked(&fast_pool,fast_chain.chain.chain_id).await.unwrap_or(true) {monitor.check_in(false); continue;}
                if !contract_read.contract_ready() || !contract_verify.contract_ready() {
                    let checked=tokio::select! {
                        _=fast_token.cancelled()=>break,
                        result=crate::contracts::check_and_enforce(&fast_pool,&contract_read,&contract_verify,fast_chain.chain.chain_id,&contract_routes)=>result,
                    };
                    if !matches!(checked,Ok(true)) {monitor.check_in(false); continue;}
                }
                let result = tokio::select! {
                    _ = fast_token.cancelled() => break,
                    result = fast_once(&fast_pool,&fast_read,&fast_chain,config) => result,
                };
                monitor.check_in(result.is_ok());
                if let Err(error) = result { tracing::warn!(chain_id=fast_chain.chain.chain_id,%error,"fast discovery waits"); }
            }
        });
        let coverage_read = routes
            .provider(chain.chain.chain_id, 0)
            .map_err(|e| ScannerError::Configuration(e.to_string()))?
            .clone();
        let coverage_verify = routes
            .provider(chain.chain.chain_id, 1)
            .map_err(|e| ScannerError::Configuration(e.to_string()))?
            .clone();
        let checkpoint_pool = pool.clone();
        let checkpoint_read = FinalizedReader::new(coverage_read.clone());
        let checkpoint_verify = FinalizedReader::new(coverage_verify.clone());
        let checkpoint_ready_read = coverage_read.clone();
        let checkpoint_ready_verify = coverage_verify.clone();
        let checkpoint_heads = heads.clone();
        let checkpoint_token = cancellation.clone();
        let chain_id = chain.chain.chain_id;
        tasks.spawn(async move {
            checkpoint_loop(
                &checkpoint_pool,
                chain_id,
                (&checkpoint_read, &checkpoint_verify),
                &checkpoint_heads,
                || {
                    (
                        checkpoint_ready_read.contract_ready(),
                        checkpoint_ready_verify.contract_ready(),
                    )
                },
                &checkpoint_token,
            )
            .await;
        });
        let pool = pool.clone();
        let token = cancellation.clone();
        tasks.spawn(async move {
            coverage_loop(
                &pool,
                &chain,
                (&read, &verify),
                Duration::from_secs(u64::try_from(offset).unwrap_or(0).saturating_mul(30)),
                || coverage_read.contract_ready() && coverage_verify.contract_ready(),
                &token,
            )
            .await;
        });
    }
    for (chain, pair) in routes
        .rpc()
        .iter()
        .filter(|(chain, _)| routes.chain(**chain).is_none())
    {
        let chain = *chain;
        let pair = pair.clone();
        let pool = pool.clone();
        let token = cancellation.clone();
        let contracts = routes.routes().to_vec();
        tasks.spawn(async move {
            let mut interval=tokio::time::interval(CONTRACT_RECOVERY_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {_=token.cancelled()=>break,_=interval.tick()=>{}}
                if pair.read.contract_ready() && pair.verify.contract_ready() {continue;}
                if crate::reconciler::chain_is_blocked(&pool,chain).await.unwrap_or(true) {continue;}
                tokio::select! {
                    _=token.cancelled()=>break,
                    result=crate::contracts::check_and_enforce(&pool,&pair.read,&pair.verify,chain,&contracts)=>{
                        if let Err(error)=result {tracing::warn!(chain_id=chain,%error,"price chain contract check waits");}
                    }
                }
            }
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.map_err(|e| ScannerError::Task(e.to_string()))?;
    }
    Ok(())
}
/// Decode the agreed/provisional transfer into the existing deposit insertion rules.
pub(crate) fn resolve_log(
    log: TransferLog,
    address: &db::ScanAddress,
    routes: &ChainRoutes,
    next_attempt_at: DateTime<Utc>,
) -> db::NewDeposit {
    let selected = routes.routes.get(&log.token);
    db::NewDeposit {
        chain_id: routes.chain.chain_id,
        tx_hash: log.tx_hash,
        receipt_log_index: log.receipt_log_index,
        log_index: log.log_index,
        block_number: log.block_number,
        block_hash: log.block_hash,
        block_time: log.block_time,
        address_id: address.id,
        route: selected.map(|r| r.0.clone()),
        route_version: selected.map(|r| r.1),
        asset_contract: log.token,
        from_address: log.from,
        amount_atomic: log.amount,
        state: if selected.is_some() {
            DepositState::Detected
        } else {
            DepositState::Rejected
        },
        reason: selected.is_none().then_some(RejectReason::UnsupportedAsset),
        next_attempt_at,
        tx_from: log.tx_from,
        tx_nonce: log.tx_nonce,
        is_final: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::B256;
    use topup_adapters::chain::evm::RawTransfer;
    use topup_core::{
        money::{AtomicAmount, Bps, PRICE_SCALE, ScaledPrice, credit},
        route::PricingMode,
        valuation::{LockTerms, RouteValuation, lock_applies},
    };

    #[tokio::test(start_paused = true)]
    async fn fresh_ticks_share_regular_deadlines_and_slow_rounds_do_not_skip_regular_work() {
        let start = tokio::time::Instant::now();
        let mut next = start;
        assert!(round_due(&mut next, start, FAST_INTERVAL));
        for tick in 1..20 {
            assert!(!round_due(
                &mut next,
                start + FRESH_QUOTE_INTERVAL * tick,
                FAST_INTERVAL
            ));
        }
        assert!(round_due(&mut next, start + FAST_INTERVAL, FAST_INTERVAL));
        assert!(!round_due(&mut next, start + FAST_INTERVAL, FAST_INTERVAL));
        // Simulate a slow round crossing more than one normal deadline. It runs normal work
        // once on return and retains the original phase; no catch-up fresh burst is required.
        assert!(round_due(
            &mut next,
            start + Duration::from_secs(950),
            FAST_INTERVAL
        ));
        assert_eq!(next, start + Duration::from_secs(1200));
        assert!(!round_due(
            &mut next,
            start + Duration::from_secs(960),
            FAST_INTERVAL
        ));
        assert!(round_due(
            &mut next,
            start + Duration::from_secs(1200),
            FAST_INTERVAL
        ));
    }

    #[tokio::test]
    async fn checkpoint_failures_name_the_endpoint_and_a_bounded_reason() {
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let read = |url: String| async move {
            topup_adapters::chain::evm::EvmClient::with_timeout(&url, Duration::from_millis(50))
                .unwrap()
                .latest_head()
                .await
                .unwrap_err()
        };
        let timeout = read(format!("http://{}", silent.local_addr().unwrap())).await;
        drop(silent);
        for (error, reason) in [
            (
                ChainError::FinalizedHeadRegressed {
                    previous: 2,
                    current: 1,
                },
                "finalized_regressed",
            ),
            (ChainError::MissingField("price block"), "missing_header"),
            (timeout, "timeout"),
            (read("http://127.0.0.1:1".into()).await, "transport"),
        ] {
            let error = ScannerError::Endpoint {
                endpoint: "read",
                error,
            };
            assert_eq!(error.checkpoint_failure(), ("read", reason));
        }
        assert_eq!(
            ScannerError::Disagreement.checkpoint_failure(),
            ("both", "disagreement")
        );
    }

    #[test]
    fn stablecoin_floor_preserves_spot_and_tolerated_quote_payments() {
        let mut route: topup_core::route::RouteFile =
            serde_saphyr::from_str(include_str!("../../tests/fixtures/phala-cloud-pha.yaml"))
                .unwrap();
        route.pricing.mode = PricingMode::Stablecoin;
        route.asset.decimals = 6;
        route.merchant.min_deposit_atomic.min = AtomicAmount::default();
        route.merchant.min_amount.min = 500;
        route.merchant.quote_tolerance_bps.max = Bps::new(1000).unwrap();
        route.pricing.peg_band_bps = Bps::new(100).unwrap();
        let floor = guaranteed_floor(&route);
        assert_eq!(floor.value(), U256::from(4_455_447));
        let below = AtomicAmount::new(floor.value() - U256::from(1));
        let rules = TransferRules {
            minimums: BTreeMap::from([(route.asset.contract, floor)]),
            ..Default::default()
        };
        let mut raw = RawTransfer {
            tx_hash: B256::ZERO,
            log_index: 0,
            block_number: 0,
            block_hash: B256::ZERO,
            token: route.asset.contract,
            from: Address::ZERO,
            to: Address::ZERO,
            amount: below,
        };
        assert!(rules.ignored_reason(&raw).is_some());
        raw.amount = floor;
        assert!(rules.ignored_reason(&raw).is_none());
        let highest_price = ScaledPrice::new(101_000_000, PRICE_SCALE).unwrap();
        assert!(credit(below, highest_price, 6, 2).unwrap().value() < 500);
        // At the largest possible price, this is the smallest quoted amount for $5.
        let lock = LockTerms {
            asset: route.asset.contract,
            amount: AtomicAmount::new(U256::from(4_950_496)),
            price: highest_price,
            credit_minor: topup_core::money::MinorAmount::new(500),
            expires_at: topup_core::valuation::UnixSeconds::new(100),
            block_time: topup_core::valuation::UnixSeconds::new(99),
        };
        let terms = RouteValuation {
            asset: &route.asset,
            min_credit_minor: 500,
            lock_tolerance_bps: route.merchant.quote_tolerance_bps.max,
        };
        assert!(!lock_applies(below, &terms, &lock));
        assert!(lock_applies(floor, &terms, &lock));
        let tolerated = AtomicAmount::new(U256::from(4_500_000));
        raw.amount = tolerated;
        assert!(rules.ignored_reason(&raw).is_none());
        // The explicit atomic floor still applies to volatile assets; no price guess is used.
        route.pricing.mode = PricingMode::Spot;
        assert_eq!(guaranteed_floor(&route), AtomicAmount::default());
    }
}
