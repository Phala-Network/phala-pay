//! One bounded dual coverage round: snapshot, read both endpoints, then commit in one transaction.
use super::{
    BASE_CATCHUP_LIMIT, CATCHUP_LIMIT, COVERAGE_LIMIT, ChainRoutes, ScanStats, ScannerError,
    initialize_chain, resolve_log,
};
use crate::db;
use alloy_primitives::{Address, B256};
use chrono::{DateTime, Utc};
use db::chain_reads::{self, Boundary};
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use topup_adapters::chain::evm::{
    ChainReader, CoveragePartition, FactoryLog, RawTransfer, ReceiptLookup, TransferLog,
};
use topup_core::deposit::DepositState;
use uuid::Uuid;

/// Tracked addresses of the chain by their physical address.
type AddressIndex = BTreeMap<Address, db::ScanAddress>;
/// A receipt position: transaction hash and receipt log index.
type Position = (B256, u64);

/// The inclusive bound of one coverage round over a `backlog` of blocks on `chain`.
const fn round_limit(chain: u64, backlog: u64) -> u64 {
    if backlog <= COVERAGE_LIMIT {
        COVERAGE_LIMIT
    } else {
        // Preserve at least Base's 3.2 hours of recovery capacity on fast chains.
        let recovery_ms = BASE_CATCHUP_LIMIT * topup_core::route::BASE_BLOCK_MILLIS;
        let recovery_blocks = recovery_ms.div_ceil(topup_core::route::block_millis(chain));
        if recovery_blocks > CATCHUP_LIMIT {
            recovery_blocks
        } else {
            CATCHUP_LIMIT
        }
    }
}

struct Range {
    addresses: Vec<db::CoveredAddress>,
    from: u64,
    end: u64,
}
impl Range {
    fn start(&self, address: &db::CoveredAddress) -> u64 {
        address
            .through
            .map_or(address.address.created_block, |n| {
                n.saturating_add(1).max(address.address.created_block)
            })
            .max(self.from)
    }
}

fn same_transfer_evidence(existing: &db::Deposit, deposit: &db::NewDeposit) -> bool {
    existing.address_id == deposit.address_id
        && existing.block_number == deposit.block_number
        && existing.block_hash == deposit.block_hash
        && existing.block_time == deposit.block_time
        && existing.log_index == deposit.log_index
        && existing.asset_contract == deposit.asset_contract
        && existing.from_address == deposit.from_address
        && existing.amount_atomic == deposit.amount_atomic
        && existing.tx_from == Some(deposit.tx_from)
        && existing.tx_nonce == Some(deposit.tx_nonce)
}

/// The blocks of one round: from the stored coverage `cursor` to the agreed `end`.
struct Round {
    chain: u64,
    chain_key: i64,
    cursor: Boundary,
    checkpoint: Boundary,
    end: Boundary,
}

/// The address rows whose own ranges the round covers, as they were when it started. The vectors
/// are the parallel columns of the round's set-based queries.
struct Covered {
    ranges: Vec<Range>,
    snapshot: BTreeMap<Uuid, (String, i64, Option<i64>)>,
    progress: BTreeMap<Uuid, u64>,
    ids: Vec<Uuid>,
    physical: Vec<String>,
    created: Vec<i64>,
    through: Vec<Option<i64>>,
    starts: Vec<i64>,
    ends: Vec<i64>,
}

/// What both endpoints' log queries reported for the covered ranges.
#[derive(Default)]
struct ReportedLogs {
    transfers: BTreeSet<Position>,
    ignored: BTreeMap<(B256, u64), RawTransfer>,
    factory_transactions: BTreeSet<B256>,
    /// Factory events per endpoint, by transaction and log index.
    factory: [BTreeMap<B256, BTreeMap<u64, FactoryLog>>; 2],
    conflicting_factory: BTreeSet<B256>,
}

/// The agreed evidence a round commits, all read before its transaction.
struct Evidence {
    /// The covered deposits that were unverified when their evidence was read.
    unverified: Vec<Uuid>,
    transfers: BTreeMap<Position, ReceiptLookup>,
    factory: Vec<(B256, Vec<FactoryLog>)>,
    ignored: BTreeMap<(B256, u64), RawTransfer>,
    /// The boundary every address of the chain reaches, and its time.
    common: (u64, DateTime<Utc>),
}

/// One bounded coverage round; a backlog above the normal bound uses the catch-up limit.
pub async fn coverage_once<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    read: &R,
    verify: &V,
    routes: &ChainRoutes,
) -> Result<ScanStats, ScannerError> {
    let round = open_round(pool, read, verify, routes.chain.chain_id).await?;
    let addresses: Vec<(Uuid, i64, Option<i64>)> = sqlx::query_as(
        "SELECT id,created_block,dual_covered_through FROM addresses WHERE chain_id=$1 ORDER BY id",
    )
    .bind(round.chain_key)
    .fetch_all(pool)
    .await?;
    let covered = Covered::new(round_ranges(pool, &round).await?)?;
    let (index, logs) = reported_logs(pool, read, verify, routes, &round, &covered).await?;
    // The prospective common boundary includes every address, including those outside
    // this bounded backfill page. Fetch its header before taking the DB-only commit lock.
    let common = common_boundary(&round, &addresses, &covered.progress)?;
    let common_time = if common == round.end.number {
        round.end.time
    } else {
        agreed_header(read, verify, common).await?.1
    };
    let factory = factory_evidence(pool, read, verify, routes, &logs).await?;
    let (unverified, transfers) =
        transfer_evidence(pool, read, verify, &round, &covered, logs.transfers).await?;
    let evidence = Evidence {
        unverified,
        transfers,
        factory,
        ignored: logs.ignored,
        common: (common, common_time),
    };
    let mut tx = pool.begin().await?;
    match commit_round(&mut tx, routes, &round, &covered, &index, &evidence).await {
        Ok(stats) => {
            tx.commit().await?;
            for log in evidence.ignored.values() {
                if let Some(system) = &log.system {
                    tracing::warn!(
                        tags.alert = "TopupSystemTransfer",
                        tags.chain_id = round.chain,
                        tx_type = system.tx_type,
                        tx_hash = %log.tx_hash,
                        block_number = log.block_number,
                        log_index = log.log_index,
                        recipient = %log.to,
                        token = %log.token,
                        amount_atomic = %log.amount.value(),
                        "finalized system transfer needs manual recovery"
                    );
                }
            }
            Ok(stats)
        }
        Err(ScannerError::Disagreement) => {
            tx.rollback().await?;
            chain_reads::freeze(pool, round.chain, "unverified_evidence_mismatch").await?;
            tracing::error!(
                tags.alert = "TopupUnverifiedEvidenceMismatch",
                chain_id = round.chain,
                "agreed evidence contradicts a permanent record; chain frozen"
            );
            Err(ScannerError::Disagreement)
        }
        Err(ScannerError::SnapshotChanged) => {
            tx.rollback().await?;
            Err(ScannerError::SnapshotChanged)
        }
        Err(error) => Err(error),
    }
}

/// The round's bounds, with the end's header agreed by both endpoints. A stored boundary whose
/// hash either endpoint contradicts freezes the chain.
async fn open_round<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    read: &R,
    verify: &V,
    chain: u64,
) -> Result<Round, ScannerError> {
    let cursor = match chain_reads::coverage(pool, chain).await? {
        Some(cursor) => cursor,
        None => initialize_chain(pool, chain, read, verify).await?,
    };
    let checkpoint = chain_reads::checkpoint(pool, chain)
        .await?
        .ok_or(ScannerError::Disagreement)?;
    let limit = round_limit(chain, checkpoint.number.saturating_sub(cursor.number));
    let end = checkpoint.number.min(cursor.number.saturating_add(limit));
    if end < cursor.number {
        return Err(ScannerError::Disagreement);
    }
    // The checkpoint loop already verifies this immutable boundary on both endpoints.
    let (a, b) = if end == checkpoint.number {
        let header = (checkpoint.hash, checkpoint.time);
        (Ok(header), Ok(header))
    } else {
        tokio::join!(read.header(end), verify.header(end))
    };
    if end == cursor.number
        && [a.as_ref().ok(), b.as_ref().ok()]
            .iter()
            .flatten()
            .any(|header| header.0 != cursor.hash)
    {
        chain_reads::freeze(pool, chain, "finalized_checkpoint_conflict").await?;
        tracing::error!(
            tags.alert = "TopupFinalizedCheckpointConflict",
            chain_id = chain,
            "stored coverage boundary hash changed; chain frozen"
        );
        return Err(ScannerError::Disagreement);
    }
    let (a, b) = (a?, b?);
    if a != b {
        return Err(ScannerError::Disagreement);
    }
    Ok(Round {
        chain,
        chain_key: i64::try_from(chain).map_err(|_| ScannerError::SnapshotChanged)?,
        cursor,
        checkpoint,
        end: Boundary {
            number: end,
            hash: a.0,
            time: a.1,
        },
    })
}

/// The header of block `number`, the same on both endpoints.
async fn agreed_header<R: ChainReader, V: ChainReader>(
    read: &R,
    verify: &V,
    number: u64,
) -> Result<(B256, DateTime<Utc>), ScannerError> {
    let (a, b) = tokio::try_join!(read.header(number), verify.header(number))?;
    if a != b {
        return Err(ScannerError::Disagreement);
    }
    Ok(a)
}

/// The round's new blocks for the caught-up addresses, and one bounded page of history for those
/// that lag.
async fn round_ranges(pool: &PgPool, round: &Round) -> Result<Vec<Range>, ScannerError> {
    let (cursor, end) = (round.cursor.number, round.end.number);
    let caught = db::coverage_addresses(pool, round.chain, cursor, false).await?;
    let lagging = db::coverage_addresses(pool, round.chain, cursor, true).await?;
    let mut ranges = Vec::new();
    if end > cursor {
        ranges.push(Range {
            addresses: caught,
            from: cursor.saturating_add(1),
            end,
        });
    }
    if let Some(start) = lagging
        .iter()
        .map(|a| {
            a.through.map_or(a.address.created_block, |n| {
                n.saturating_add(1).max(a.address.created_block)
            })
        })
        .min()
    {
        // Address history can lag even while the global cursor is caught up.
        let limit = round_limit(round.chain, end.saturating_sub(start));
        ranges.push(Range {
            addresses: lagging,
            from: start,
            end: end.min(start.saturating_add(limit).saturating_sub(1)),
        });
    }
    Ok(ranges)
}

impl Covered {
    /// Snapshots only rows whose actual ranges are covered. Other issuance/restore work must
    /// not discard independent evidence for this bounded round.
    fn new(ranges: Vec<Range>) -> Result<Self, ScannerError> {
        let mut covered = Self {
            ranges: Vec::new(),
            snapshot: BTreeMap::new(),
            progress: BTreeMap::new(),
            ids: Vec::new(),
            physical: Vec::new(),
            created: Vec::new(),
            through: Vec::new(),
            starts: Vec::new(),
            ends: Vec::new(),
        };
        for range in &ranges {
            for address in &range.addresses {
                let start = range.start(address);
                if start > range.end {
                    continue;
                }
                let id = address.address.id;
                let physical = format!("{:#x}", address.address.address);
                let created = i64::try_from(address.address.created_block)
                    .map_err(|_| ScannerError::SnapshotChanged)?;
                let through = address
                    .through
                    .map(i64::try_from)
                    .transpose()
                    .map_err(|_| ScannerError::SnapshotChanged)?;
                if covered
                    .snapshot
                    .insert(id, (physical.clone(), created, through))
                    .is_some()
                {
                    return Err(ScannerError::SnapshotChanged);
                }
                covered.ids.push(id);
                covered.physical.push(physical);
                covered.created.push(created);
                covered.through.push(through);
                covered
                    .starts
                    .push(i64::try_from(start).map_err(|_| ScannerError::SnapshotChanged)?);
                covered
                    .ends
                    .push(i64::try_from(range.end).map_err(|_| ScannerError::SnapshotChanged)?);
                covered.progress.insert(id, range.end);
            }
        }
        covered.ranges = ranges;
        Ok(covered)
    }

    /// The last block the round covers for address `id`, if it covers any.
    fn end_of(&self, id: Uuid) -> Option<u64> {
        self.ranges
            .iter()
            .filter(|range| {
                range
                    .addresses
                    .iter()
                    .any(|a| a.address.id == id && range.start(a) <= range.end)
            })
            .map(|range| range.end)
            .max()
    }
}

/// Reads the logs of every covered range on both endpoints, with the index of the chain's
/// addresses that resolves their recipients.
async fn reported_logs<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    read: &R,
    verify: &V,
    routes: &ChainRoutes,
    round: &Round,
    covered: &Covered,
) -> Result<(AddressIndex, ReportedLogs), ScannerError> {
    let chain = round.chain;
    let factory = routes.chain.contracts.forwarder_factory;
    let mut logs = ReportedLogs {
        factory_transactions: stored_factory_transactions(pool, round, covered).await?,
        ..ReportedLogs::default()
    };
    let mut index: AddressIndex = db::list_scan_addresses(pool, chain)
        .await?
        .into_iter()
        .map(|a| (a.address, a))
        .collect();
    for range in &covered.ranges {
        if range.from > range.end {
            continue;
        }
        let recipients: Vec<_> = range.addresses.iter().map(|a| a.address.address).collect();
        let ids: Vec<_> = range
            .addresses
            .iter()
            .map(|address| address.address.id)
            .collect();
        let proven =
            db::scanner::proven_log_positions(pool, chain, &ids, range.from, range.end).await?;
        let mut rules = routes.rules.clone();
        rules.ignored_blocks =
            db::ignored::historical_groups(pool, chain, &ids, range.from, range.end).await?;
        let (a, b) = tokio::try_join!(
            read.coverage_partition(factory, &recipients, range.from, range.end, &rules, &proven),
            verify.coverage_partition(factory, &recipients, range.from, range.end, &rules, &proven)
        )?;
        let starts: BTreeMap<_, _> = range
            .addresses
            .iter()
            .map(|address| {
                index.insert(address.address.address, address.address.clone());
                (address.address.address, range.start(address))
            })
            .collect();
        logs.add_range(&starts, a, b)?;
    }
    Ok((index, logs))
}

/// Insert-only factory evidence must be reverified even when both log responses omit it.
/// One set-based lookup covers every address's own inclusive range.
async fn stored_factory_transactions(
    pool: &PgPool,
    round: &Round,
    covered: &Covered,
) -> Result<BTreeSet<B256>, ScannerError> {
    let hashes: Vec<String> = sqlx::query_scalar(
        "WITH covered AS (SELECT * FROM unnest($2::uuid[],$3::bigint[],$4::bigint[]) \
         AS ranges(address_id,start_block,end_block)) \
         SELECT f.tx_hash FROM flushed f JOIN covered c ON c.address_id=f.address_id \
         WHERE f.chain_id=$1 AND f.block_number BETWEEN c.start_block AND c.end_block \
         UNION SELECT f.tx_hash FROM flush_failures f JOIN covered c ON c.address_id=f.address_id \
         WHERE f.chain_id=$1 AND f.block_number BETWEEN c.start_block AND c.end_block",
    )
    .bind(round.chain_key)
    .bind(&covered.ids)
    .bind(&covered.starts)
    .bind(&covered.ends)
    .fetch_all(pool)
    .await?;
    hashes
        .into_iter()
        .map(|hash| {
            hash.parse::<B256>()
                .map_err(|_| ScannerError::SnapshotChanged)
        })
        .collect()
}

impl ReportedLogs {
    /// Adds one range's logs from both endpoints, each address from its own start in `starts`.
    /// Ignored transfers must agree exactly; the others are candidates for receipt reads.
    fn add_range(
        &mut self,
        starts: &BTreeMap<Address, u64>,
        a: CoveragePartition,
        b: CoveragePartition,
    ) -> Result<(), ScannerError> {
        let ignored = |logs: Vec<RawTransfer>| -> Result<BTreeMap<_, _>, ScannerError> {
            let mut kept = BTreeMap::new();
            for log in logs {
                if starts
                    .get(&log.to)
                    .is_none_or(|start| log.block_number < *start)
                {
                    continue;
                }
                let key = (log.block_hash, log.log_index);
                if let Some(previous) = kept.insert(key, log.clone())
                    && previous != log
                {
                    return Err(ScannerError::Disagreement);
                }
            }
            Ok(kept)
        };
        let ignored_a = ignored(a.ignored)?;
        let ignored_b = ignored(b.ignored)?;
        if ignored_a != ignored_b {
            return Err(ScannerError::Disagreement);
        }
        for (key, log) in ignored_a {
            if let Some(previous) = self.ignored.insert(key, log.clone())
                && previous != log
            {
                return Err(ScannerError::Disagreement);
            }
        }
        for (endpoint, (transfers, factory)) in [(a.transfers, a.factory), (b.transfers, b.factory)]
            .into_iter()
            .enumerate()
        {
            for log in transfers {
                if starts
                    .get(&log.to)
                    .is_some_and(|start| log.block_number >= *start)
                {
                    self.transfers.insert((log.tx_hash, log.receipt_log_index));
                }
            }
            for log in factory {
                if starts
                    .get(&log.event.forwarder())
                    .is_some_and(|start| log.block_number >= *start)
                {
                    let hash = log.tx_hash;
                    self.factory_transactions.insert(hash);
                    if let Some(previous) = self.factory[endpoint]
                        .entry(hash)
                        .or_default()
                        .insert(log.log_index, log.clone())
                        && previous != log
                    {
                        self.conflicting_factory.insert(hash);
                    }
                }
            }
        }
        Ok(())
    }
}

/// The block every address of the chain is covered to once the round's `progress` commits.
fn common_boundary(
    round: &Round,
    addresses: &[(Uuid, i64, Option<i64>)],
    progress: &BTreeMap<Uuid, u64>,
) -> Result<u64, ScannerError> {
    addresses
        .iter()
        .try_fold(round.end.number, |common, (id, created, through)| {
            let created = u64::try_from(*created).map_err(|_| ScannerError::SnapshotChanged)?;
            let proposed = progress.get(id).copied();
            let through = through
                .map(u64::try_from)
                .transpose()
                .map_err(|_| ScannerError::SnapshotChanged)?;
            Ok(common.min(
                proposed
                    .or(through)
                    .unwrap_or(created.saturating_sub(1))
                    .max(created.saturating_sub(1)),
            ))
        })
}

/// The agreed factory events of every candidate transaction.
async fn factory_evidence<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    read: &R,
    verify: &V,
    routes: &ChainRoutes,
    logs: &ReportedLogs,
) -> Result<Vec<(B256, Vec<FactoryLog>)>, ScannerError> {
    let chain = routes.chain.chain_id;
    let factory = routes.chain.contracts.forwarder_factory;
    let mut evidence = Vec::new();
    for &hash in &logs.factory_transactions {
        if let [Some(a), Some(b)] = logs.factory.each_ref().map(|logs| logs.get(&hash))
            && a == b
            && !logs.conflicting_factory.contains(&hash)
        {
            let logs: Vec<_> = a.values().cloned().collect();
            if db::sweeps::stored_factory_evidence_matches(pool, chain, hash, &logs).await? {
                evidence.push((hash, logs));
                continue;
            }
        }
        // Missing/disagreeing log responses need fresh dual receipts, including stored events
        // that both log queries omit. Never use single-source absence as negative evidence.
        let (a, b) = tokio::try_join!(
            read.factory_receipt(hash, factory),
            verify.factory_receipt(hash, factory)
        )?;
        if a != b {
            return Err(ScannerError::Disagreement);
        }
        evidence.push((hash, a.ok_or(ScannerError::Disagreement)?.logs));
    }
    Ok(evidence)
}

/// The covered unverified deposits, and the agreed receipt of each of them and of each reported
/// position in `candidates` that is not verified yet.
///
/// Only covered addresses and their own covered blocks belong to this round.
/// Other deposits use their owner's shared claim and backoff, including S/L.
/// Any change to the covered unverified set invalidates this round's RPC evidence.
/// Abandon the round after the DB-only lock recheck; the next round reads afresh.
async fn transfer_evidence<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    read: &R,
    verify: &V,
    round: &Round,
    covered: &Covered,
    mut candidates: BTreeSet<Position>,
) -> Result<(Vec<Uuid>, BTreeMap<Position, ReceiptLookup>), ScannerError> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM deposits WHERE chain_id=$1 AND dual_verified_at IS NULL AND state <> 'reversed' \
         AND EXISTS(SELECT 1 FROM unnest($2::uuid[],$3::bigint[],$4::bigint[]) AS covered(address_id,start_block,end_block) \
         WHERE deposits.address_id=covered.address_id AND deposits.block_number BETWEEN covered.start_block AND covered.end_block)",
    ).bind(round.chain_key).bind(&covered.ids).bind(&covered.starts).bind(&covered.ends).fetch_all(pool).await?;
    for (_, deposit) in db::deposits_by_ids(pool, &ids).await? {
        let deposit = deposit?;
        candidates.insert((deposit.tx_hash, deposit.receipt_log_index));
    }
    let mut evidence = BTreeMap::new();
    for (hash, position) in candidates {
        let marker: Option<Option<DateTime<Utc>>> = sqlx::query_scalar(
            "SELECT dual_verified_at FROM deposits WHERE chain_id=$1 AND tx_hash=$2 AND receipt_log_index=$3 AND state <> 'reversed'",
        ).bind(round.chain_key).bind(format!("{hash:#x}")).bind(i64::try_from(position).map_err(|_|ScannerError::SnapshotChanged)?)
            .fetch_optional(pool).await?;
        if marker.flatten().is_some() {
            continue;
        }
        let (a, b) = tokio::try_join!(
            read.receipt_transfer(hash, position),
            verify.receipt_transfer(hash, position)
        )?;
        if a != b {
            return Err(ScannerError::Disagreement);
        }
        evidence.insert((hash, position), a);
    }
    Ok((ids, evidence))
}

/// Writes the round's evidence and advances its coverage in `tx`, which the caller commits, or
/// rolls back on an error: `SnapshotChanged` when what the evidence was read for has changed since,
/// and `Disagreement` when the evidence contradicts a permanent record, which freezes the chain.
async fn commit_round(
    tx: &mut Transaction<'_, Postgres>,
    routes: &ChainRoutes,
    round: &Round,
    covered: &Covered,
    index: &AddressIndex,
    evidence: &Evidence,
) -> Result<ScanStats, ScannerError> {
    let chain = round.chain;
    let end = round.end.number;
    db::rpc::guard_in(tx, chain).await?;
    let unverified = lock_snapshot(tx, round, covered, evidence).await?;
    let mut deposits = Vec::new();
    let mut corrections = Vec::new();
    for (position, lookup) in &evidence.transfers {
        let Some(log) = lookup.transfer() else {
            continue;
        }; // absence never releases a held quote
        if log.block_number > end {
            continue;
        }
        let records = unverified.get(position);
        // A provisional identity keeps its original recipient until the dual finality
        // reversal/successor transaction releases that receipt position.
        if let Some(records) = records
            && records.iter().any(|existing| {
                index
                    .get(&log.to)
                    .is_none_or(|address| existing.address_id != address.id)
            })
        {
            replace_recipient(tx, routes, index, records, log).await?;
            continue;
        }
        let address = index
            .get(&log.to)
            .ok_or(ScannerError::UnknownRecipient(log.to))?;
        let already_covered: Option<i64> =
            sqlx::query_scalar("SELECT dual_covered_through FROM addresses WHERE id=$1")
                .bind(address.id)
                .fetch_one(&mut **tx)
                .await?;
        let target = covered
            .end_of(address.id)
            .into_iter()
            .chain(already_covered.and_then(|n| u64::try_from(n).ok()))
            .max();
        if target.is_none_or(|target| log.block_number > target) {
            continue;
        }
        let deposit = resolve_log(log.clone(), address, routes, Utc::now());
        let Some(records) = records else {
            deposits.push(deposit);
            continue;
        };
        for existing in records {
            if !same_transfer_evidence(existing, &deposit)
                && existing.state != DepositState::Detected
            {
                return Err(ScannerError::Disagreement);
            }
            corrections.push((existing.id, existing.state, deposit.clone()));
        }
    }
    let mut factory = Vec::new();
    for (hash, logs) in &evidence.factory {
        if !db::sweeps::stored_factory_evidence_matches(&mut **tx, chain, *hash, logs).await? {
            return Err(ScannerError::Disagreement);
        }
        factory.extend(
            logs.iter()
                .filter(|log| log.block_number <= end && index.contains_key(&log.event.forwarder()))
                .cloned(),
        );
    }
    let mut stats = ScanStats {
        cursor: end,
        finalized: round.checkpoint.number,
        work_remaining: end < round.checkpoint.number,
        ..ScanStats::default()
    };
    for deposit in &deposits {
        if insert_verified(tx, round.chain_key, deposit).await? {
            stats.inserted = stats.inserted.saturating_add(1);
        }
    }
    for (id, state, deposit) in corrections {
        correct_and_verify(tx, id, state, deposit).await?;
    }
    db::ignored::record_in(
        tx,
        chain,
        &evidence.ignored,
        index,
        &routes.rules,
        Utc::now(),
    )
    .await?;
    stats.factory = db::sweeps::commit_factory_logs_in(tx, chain, &factory).await?;
    advance_coverage(tx, round, covered, evidence.common).await?;
    stats.backfilled_addresses = covered
        .ends
        .iter()
        .filter(|through| u64::try_from(**through).ok() == Some(end))
        .count()
        .try_into()
        .map_err(|_| ScannerError::SnapshotChanged)?;
    Ok(stats)
}

/// Locks the chain's coverage and the unverified deposits the evidence is about, and checks that
/// the cursor, the covered addresses and the unverified set are still the round's snapshot.
/// Returns those deposits by receipt position.
async fn lock_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    round: &Round,
    covered: &Covered,
    evidence: &Evidence,
) -> Result<BTreeMap<Position, Vec<db::Deposit>>, ScannerError> {
    let durable: i64 =
        sqlx::query_scalar("SELECT through_block FROM chain_coverage WHERE chain_id=$1 FOR UPDATE")
            .bind(round.chain_key)
            .fetch_one(&mut **tx)
            .await?;
    let current_addresses: Vec<(Uuid, String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT id,address,created_block,dual_covered_through FROM addresses \
         WHERE chain_id=$1 AND id=ANY($2) ORDER BY id",
    )
    .bind(round.chain_key)
    .bind(&covered.ids)
    .fetch_all(&mut **tx)
    .await?;
    let expected: Vec<_> = covered
        .snapshot
        .iter()
        .map(|(id, (address, created, through))| (*id, address.clone(), *created, *through))
        .collect();
    if u64::try_from(durable).ok() != Some(round.cursor.number) || current_addresses != expected {
        return Err(ScannerError::SnapshotChanged);
    }
    let locked_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM deposits WHERE chain_id=$1 AND dual_verified_at IS NULL AND state <> 'reversed' \
         AND EXISTS(SELECT 1 FROM unnest($2::uuid[],$3::bigint[],$4::bigint[]) AS covered(address_id,start_block,end_block) \
         WHERE deposits.address_id=covered.address_id AND deposits.block_number BETWEEN covered.start_block AND covered.end_block) FOR UPDATE",
    ).bind(round.chain_key).bind(&covered.ids).bind(&covered.starts).bind(&covered.ends).fetch_all(&mut **tx).await?;
    if evidence.unverified.iter().collect::<BTreeSet<_>>()
        != locked_ids.iter().collect::<BTreeSet<_>>()
    {
        return Err(ScannerError::SnapshotChanged);
    }
    let mut unverified = BTreeMap::<_, Vec<db::Deposit>>::new();
    for (_, deposit) in db::deposits_by_ids(&mut **tx, &locked_ids).await? {
        let deposit = deposit?;
        unverified
            .entry((deposit.tx_hash, deposit.receipt_log_index))
            .or_default()
            .push(deposit);
    }
    // A union candidate may identify a provisional row whose stored block/recipient is
    // outside the snapshot. Its in-range log paid for this receipt read; retain the
    // existing correction/freeze rules for that identity, without scanning other rows.
    for &(hash, position) in evidence.transfers.keys() {
        if unverified.contains_key(&(hash, position)) {
            continue;
        }
        let candidate_ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM deposits WHERE chain_id=$1 AND tx_hash=$2 AND receipt_log_index=$3 \
             AND dual_verified_at IS NULL AND state <> 'reversed' FOR UPDATE",
        )
        .bind(round.chain_key)
        .bind(format!("{hash:#x}"))
        .bind(i64::try_from(position).map_err(|_| ScannerError::SnapshotChanged)?)
        .fetch_all(&mut **tx)
        .await?;
        for (_, deposit) in db::deposits_by_ids(&mut **tx, &candidate_ids).await? {
            unverified
                .entry((hash, position))
                .or_default()
                .push(deposit?);
        }
    }
    Ok(unverified)
}

/// Reverses the unverified `records` of a position whose agreed transfer `log` pays another
/// recipient, recording it as their successor when that recipient is tracked. A record past
/// `detected` contradicts the evidence.
async fn replace_recipient(
    tx: &mut Transaction<'_, Postgres>,
    routes: &ChainRoutes,
    index: &AddressIndex,
    records: &[db::Deposit],
    log: &TransferLog,
) -> Result<(), ScannerError> {
    if records
        .iter()
        .any(|existing| existing.state != DepositState::Detected)
    {
        return Err(ScannerError::Disagreement);
    }
    let next = index
        .get(&log.to)
        .filter(|address| log.block_number >= address.created_block)
        .map(|address| resolve_log(log.clone(), address, routes, Utc::now()));
    for existing in records {
        let mut evidence = serde_json::json!({"stage":"coverage","result":"reversed","reason":"recipient_changed"});
        if crate::finality::reverse_in(
            tx,
            existing.id,
            existing.state,
            existing.attempt,
            &mut evidence,
            next.as_ref(),
        )
        .await?
        .is_none()
        {
            return Err(ScannerError::SnapshotChanged);
        }
    }
    Ok(())
}

/// Records `deposit` as dual-verified, and returns whether it is new.
///
/// An insert followed by a reversal during RPC leaves the active-id snapshot
/// unchanged. Inspect all position history under the lock before recording cached
/// evidence, so a reversed payment can never re-enter as a fresh finalized revision.
async fn insert_verified(
    tx: &mut Transaction<'_, Postgres>,
    chain_key: i64,
    deposit: &db::NewDeposit,
) -> Result<bool, ScannerError> {
    let history_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM deposits WHERE chain_id=$1 AND tx_hash=$2 AND receipt_log_index=$3 ORDER BY revision DESC FOR UPDATE",
    ).bind(chain_key).bind(format!("{:#x}", deposit.tx_hash))
        .bind(i64::try_from(deposit.receipt_log_index).map_err(|_| ScannerError::SnapshotChanged)?)
        .fetch_all(&mut **tx).await?;
    let mut history = BTreeMap::new();
    for (id, record) in db::deposits_by_ids(&mut **tx, &history_ids).await? {
        history.insert(id, record?);
    }
    let reversed: Vec<_> = history_ids
        .iter()
        .filter_map(|id| history.get(id))
        .filter(|record| record.state == DepositState::Reversed)
        .collect();
    if reversed
        .iter()
        .any(|record| same_transfer_evidence(record, deposit))
    {
        return Ok(false);
    }
    let inserted = match reversed.first() {
        Some(record) => crate::finality::successor_in(tx, record.id, deposit).await?,
        None => {
            let inserted =
                db::insert_scanned_deposit_in(tx, deposit, db::Evidence::Finalized).await?;
            if let Some(id) = inserted {
                sqlx::query("UPDATE deposits SET dual_verified_at=now() WHERE id=$1")
                    .bind(id)
                    .execute(&mut **tx)
                    .await?;
            }
            inserted
        }
    };
    Ok(inserted.is_some())
}

/// Replaces the provisional evidence of deposit `id`, still unverified in `state`, by the agreed
/// one, and marks it dual-verified.
async fn correct_and_verify(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    state: DepositState,
    deposit: db::NewDeposit,
) -> Result<(), ScannerError> {
    let changed = sqlx::query("UPDATE deposits SET log_index=$2,block_number=$3,block_hash=$4,block_time=$5,asset_contract=$6,from_address=$7,amount_atomic=$8::text::numeric,tx_from=$9,tx_nonce=$10::text::numeric,route=$11,route_version=$12,dual_verified_at=now(),updated_at=now() WHERE id=$1 AND state=$13 AND dual_verified_at IS NULL")
        .bind(id).bind(i64::try_from(deposit.log_index).map_err(|_|ScannerError::SnapshotChanged)?).bind(i64::try_from(deposit.block_number).map_err(|_|ScannerError::SnapshotChanged)?).bind(format!("{:#x}",deposit.block_hash)).bind(deposit.block_time).bind(format!("{:#x}",deposit.asset_contract)).bind(format!("{:#x}",deposit.from_address)).bind(deposit.amount_atomic.value().to_string()).bind(format!("{:#x}",deposit.tx_from)).bind(deposit.tx_nonce.to_string()).bind(deposit.route).bind(deposit.route_version.map(i64::try_from).transpose().map_err(|_|ScannerError::SnapshotChanged)?).bind(db::state_code(state)).execute(&mut **tx).await?.rows_affected();
    if changed != 1 {
        return Err(ScannerError::SnapshotChanged);
    }
    Ok(())
}

/// Advances the covered addresses, the chain's coverage and its compatibility cursor, and deletes
/// the pending transfers the round made final. `common` is the boundary and time read for the
/// compatibility cursor.
async fn advance_coverage(
    tx: &mut Transaction<'_, Postgres>,
    round: &Round,
    covered: &Covered,
    common: (u64, DateTime<Utc>),
) -> Result<(), ScannerError> {
    let Boundary {
        number: end,
        hash,
        time,
    } = round.end;
    let end_key = i64::try_from(end).map_err(|_| ScannerError::SnapshotChanged)?;
    let changed = sqlx::query(
        "UPDATE addresses a SET dual_covered_through=p.end_block, \
         backfilled=CASE WHEN p.end_block=$2 THEN true ELSE a.backfilled END, \
         backfilled_through=CASE WHEN p.end_block=$2 THEN p.end_block ELSE a.backfilled_through END \
         FROM unnest($3::uuid[],$4::text[],$5::bigint[],$6::bigint[],$7::bigint[]) \
         AS p(id,address,created_block,old_through,end_block) \
         WHERE a.chain_id=$1 AND a.id=p.id AND a.address=p.address AND a.created_block=p.created_block \
         AND a.dual_covered_through IS NOT DISTINCT FROM p.old_through"
    ).bind(round.chain_key).bind(end_key)
        .bind(&covered.ids).bind(&covered.physical).bind(&covered.created).bind(&covered.through)
        .bind(&covered.ends).execute(&mut **tx).await?.rows_affected();
    if usize::try_from(changed).ok() != Some(covered.ids.len()) {
        return Err(ScannerError::SnapshotChanged);
    }
    sqlx::query("UPDATE chain_coverage SET through_block=$2,through_hash=$3,through_time=$4,updated_at=now() WHERE chain_id=$1 AND through_block < $2")
        .bind(round.chain_key).bind(end_key).bind(format!("{hash:#x}")).bind(time).execute(&mut **tx).await?;
    // Uncovered rows may have changed during RPC. Preserve covered evidence and rebase
    // the compatibility boundary safely; an unprefetched timestamp implies no negative proof.
    let actual_common = chain_reads::common_coverage_in(tx, round.chain).await?;
    let actual_time = if actual_common == end {
        Some(time)
    } else {
        (actual_common == common.0).then_some(common.1)
    };
    chain_reads::set_compat_cursor_in(tx, round.chain, actual_common, actual_time).await?;
    db::pending::delete_finalized_in(tx, round.chain_key, end_key).await?;
    Ok(())
}

/// Runs one scheduled coverage round, retrying an invalidated snapshot once with fresh RPCs.
pub async fn coverage_round<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    read: &R,
    verify: &V,
    routes: &ChainRoutes,
) -> Result<ScanStats, ScannerError> {
    match coverage_once(pool, read, verify, routes).await {
        Err(ScannerError::SnapshotChanged) => coverage_once(pool, read, verify, routes).await,
        result => result,
    }
}

#[test]
fn recovery_round_covers_three_hours_even_on_subsecond_networks() {
    for chain in [8_453, 42_161, 143, 56] {
        let blocks = round_limit(chain, u64::MAX);
        assert!(blocks * topup_core::route::block_millis(chain) >= 10_800_000);
        assert_eq!(round_limit(chain, COVERAGE_LIMIT), COVERAGE_LIMIT);
    }
    assert_eq!(round_limit(1, u64::MAX), CATCHUP_LIMIT);
    assert_eq!(round_limit(84_532, u64::MAX), BASE_CATCHUP_LIMIT);
}
