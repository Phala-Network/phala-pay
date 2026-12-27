//! R1–R5 and F1–F3: complete dual evidence and atomic per-address coverage.

mod budgets;
mod checkpoints;
mod coverage;
mod revisions;
mod spam;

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
