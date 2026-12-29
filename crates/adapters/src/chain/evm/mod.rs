//! The EVM JSON-RPC client shared by every consumer of one (chain, provider), and the
//! finalized-log reader built on it.

mod client;
pub mod endpoint;
pub mod metrics;
pub mod rate_limit;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::{self, Formatter};
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use crate::chain::flush::{FactoryEvent, factory_event_signatures};
use crate::redaction::RedactedTransportError;
use alloy::eips::BlockNumberOrTag;
use alloy::network::{AnyTransactionReceipt, ReceiptResponse as _};
use alloy::primitives::{Address, B256};
use alloy::providers::Provider;
use alloy::rpc::types::{Filter, Log, Topic};
use alloy::sol;
use alloy::sol_types::SolEvent;
use chrono::{DateTime, Utc};
use topup_core::money::AtomicAmount;
use topup_core::route::{ChainHeads, Confirmations};

pub use client::{EvmClient, MULTICALL_CHUNK, MULTICALL3};

/// Maximum inclusive block count in one `eth_getLogs` request.
pub const MAX_BLOCKS_PER_REQUEST: u64 = 2_000;
/// Maximum recipient count in one `eth_getLogs` request.
pub const MAX_ADDRESSES_PER_REQUEST: usize = 1_000;
/// Block timestamps kept per client; the head scan revisits the same recent blocks every poll.
const BLOCK_TIME_CACHE_CAPACITY: usize = 1_024;

sol! {
    event Transfer(address indexed from, address indexed to, uint256 amount);
    struct SnapshotCall { address target; bool allowFailure; bytes callData; }
    struct SnapshotResult { bool success; bytes returnData; }
    function aggregate3(SnapshotCall[] calls) external payable returns (SnapshotResult[] returnData);
    function getCurrentBlockTimestamp() external view returns (uint256);
    function getBlockHash(uint256 blockNumber) external view returns (bytes32);
    function isValidSignature(bytes32 hash, bytes signature) external view returns (bytes4);
}

/// The value EIP-1271's `isValidSignature` returns for a valid signature, its own selector.
pub const EIP1271_MAGIC_VALUE: [u8; 4] = [0x16, 0x26, 0xba, 0x7e];

/// One ERC-20 transfer to a tracked address.
///
/// Its identity is `(tx_hash, receipt_log_index)`, which survives the transaction's re-inclusion in
/// another block; the block fields and the block-wide `log_index` are evidence that may change.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TransferLog {
    /// Transaction hash containing the event.
    pub tx_hash: B256,
    /// Position of the log among the logs of the transaction's receipt.
    pub receipt_log_index: u64,
    /// Log index within the block.
    pub log_index: u64,
    /// Block number.
    pub block_number: u64,
    /// Block hash.
    pub block_hash: B256,
    /// Timestamp of the block.
    pub block_time: DateTime<Utc>,
    /// Sender of the transaction (not necessarily the token sender).
    pub tx_from: Address,
    /// Nonce of the transaction, which proves it dropped once another transaction consumed it.
    pub tx_nonce: u64,
    /// Token contract that emitted the event.
    pub token: Address,
    /// Transfer sender.
    pub from: Address,
    /// Transfer recipient.
    pub to: Address,
    /// Atomic token amount.
    pub amount: AtomicAmount,
}

/// A transaction's receipt as one provider reports it, with the transfer at one receipt position.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ReceiptLookup {
    /// The provider has no receipt: the transaction is not in its canonical chain.
    Missing,
    /// The transaction is included in `block_hash`.
    Included {
        /// Including block number.
        block_number: u64,
        /// Including block hash.
        block_hash: B256,
        /// Receipt status independently decoded on this endpoint.
        status: bool,
        /// Including header time independently fetched by hash.
        block_time: DateTime<Utc>,
        /// Transaction sender independently fetched (OP: receipt from).
        tx_from: Address,
        /// Transaction nonce independently fetched (OP: receipt depositNonce).
        tx_nonce: u64,
        /// The ERC-20 `Transfer` at the requested receipt position, if that log is one.
        transfer: Option<Box<TransferLog>>,
    },
}

impl ReceiptLookup {
    /// Represent a positive, complete transfer whose successful receipt was already verified.
    #[must_use]
    pub fn from_verified_transfer(transfer: TransferLog) -> Self {
        Self::Included {
            block_number: transfer.block_number,
            block_hash: transfer.block_hash,
            block_time: transfer.block_time,
            status: true,
            tx_from: transfer.tx_from,
            tx_nonce: transfer.tx_nonce,
            transfer: Some(Box::new(transfer)),
        }
    }

    /// The transfer at the requested position, when the transaction is included.
    #[must_use]
    pub fn transfer(&self) -> Option<&TransferLog> {
        match self {
            Self::Missing => None,
            Self::Included { transfer, .. } => transfer.as_deref(),
        }
    }
}

/// Evidence judged together from one endpoint, independently verified against the other endpoint.
pub struct FinalityEvidence {
    /// Endpoint-validated finalized height.
    pub finalized: u64,
    /// Receipt at the requested position.
    pub receipt: ReceiptLookup,
}

/// The provider's current finalized block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FinalizedHead {
    /// Finalized block number.
    pub number: u64,
    /// Timestamp of the finalized block.
    pub time: DateTime<Utc>,
}

/// One `ForwarderFactory` event about a tracked forwarder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FactoryLog {
    /// Transaction hash containing the event.
    pub tx_hash: B256,
    /// Log index within the block.
    pub log_index: u64,
    /// Block number.
    pub block_number: u64,
    /// Block hash.
    pub block_hash: B256,
    /// The decoded event.
    pub event: FactoryEvent,
}

/// Factory events can be emitted by system calls that have no user nonce.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FactoryOrigin {
    /// Attributable sender and nonce.
    Attributed(Address, u64),
    /// Compare the system sender and transaction type across endpoints.
    System(Address, u8),
}

/// Independently decoded receipt, transaction and header for factory evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FactoryReceipt {
    /// Receipt status, including a successful receipt with no factory event.
    pub status: bool,
    /// Canonical inclusion height.
    pub block_number: u64,
    /// Canonical inclusion hash.
    pub block_hash: B256,
    /// Inclusion timestamp from this endpoint's header.
    pub block_time: DateTime<Utc>,
    /// Transaction origin from this endpoint.
    pub origin: FactoryOrigin,
    /// Factory events from this receipt in receipt order.
    pub logs: Vec<FactoryLog>,
}

/// Failure while reading or validating EVM chain data.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ChainError {
    /// The configured provider URL is invalid.
    #[error("invalid RPC URL")]
    InvalidUrl,
    /// The provider returned an RPC failure during the named operation.
    #[error("EVM RPC request failed during {0}")]
    Rpc(&'static str),
    /// The provider transport failed without exposing its configured URL.
    #[error("{0}")]
    Transport(RedactedTransportError),
    /// The provider answered with a value that could not be encoded, decoded, or used.
    #[error("{0}")]
    InvalidResponse(String),
    /// A required finalized block or log field was absent.
    #[error("EVM response omitted `{0}`")]
    MissingField(&'static str),
    /// A block timestamp did not fit the supported UTC representation.
    #[error("block timestamp `{0}` is outside UTC range")]
    InvalidTimestamp(u64),
    /// A log matching the transfer signature could not be decoded.
    #[error("invalid Transfer log: {0}")]
    InvalidTransfer(String),
    /// The caller supplied an invalid inclusive block range.
    #[error("invalid block range: from {from_block} exceeds to {to_block}")]
    InvalidRange {
        /// Inclusive range start.
        from_block: u64,
        /// Inclusive range end.
        to_block: u64,
    },
    /// The provider answered a finalized head below one it answered before: a load-balanced
    /// gateway serving a node that has not caught up. The stale head is refused and the read is
    /// retried; the next answer at or above the highest is used.
    #[error("provider finalized head regressed from {previous} to {current}")]
    FinalizedHeadRegressed {
        /// Highest finalized head previously observed.
        previous: u64,
        /// Lower finalized head returned by the provider.
        current: u64,
    },
    /// A local hint task has spent its call budget; endpoint health is unchanged.
    #[error("hint task RPC call limit exhausted")]
    HintCallLimit,
    /// The finalized-head guard lock was poisoned.
    #[error("provider health state unavailable")]
    HealthStateUnavailable,
    /// The chain moved between two reads that must describe the same block, such as a log and its
    /// transaction's receipt; the read is retried.
    #[error("chain reorganized during {0}")]
    Reorganized(&'static str),
}

impl ChainError {
    /// Returns whether the provider refused the request for now, so it may be retried after a
    /// backoff; see [`RedactedTransportError::is_rate_limited`].
    #[must_use]
    pub const fn is_rate_limited(&self) -> bool {
        matches!(self, Self::Transport(error) if error.is_rate_limited())
    }
}

/// Ordinary transfer candidates, uncompleted ignored evidence and factory coverage.
pub struct CoveragePartition {
    /// Candidates whose receipt-local identities are complete.
    pub transfers: Vec<TransferLog>,
    /// Raw logs requiring exact dual agreement before finalized accounting.
    pub ignored: Vec<RawTransfer>,
    /// Configured factory's events for the selected forwarders.
    pub factory: Vec<FactoryLog>,
}

/// Chain reads required by the scanner, the confirm step, and the finality watch.
pub trait ChainReader: Send + Sync {
    /// Returns the provider's current finalized block number and time.
    fn finalized_head(&self) -> impl Future<Output = Result<FinalizedHead, ChainError>> + Send;

    /// Finalized header including its hash, reused by checkpoint agreement.
    fn finalized_header(
        &self,
    ) -> impl Future<Output = Result<(FinalizedHead, B256), ChainError>> + Send {
        async {
            let head = self.finalized_head().await?;
            let (hash, time) = self.header(head.number).await?;
            if time != head.time {
                return Err(ChainError::Reorganized("finalized header"));
            }
            Ok((head, hash))
        }
    }

    /// Latest header for the read-only discovery range.
    fn latest_header(&self) -> impl Future<Output = Result<FinalizedHead, ChainError>> + Send {
        async { Err(ChainError::MissingField("latest header")) }
    }

    /// A complete numbered header; callers compare hash and time before advancing coverage.
    fn header(
        &self,
        _number: u64,
    ) -> impl Future<Output = Result<(B256, DateTime<Utc>), ChainError>> + Send {
        async { Err(ChainError::MissingField("numbered header")) }
    }
    /// Complete transfer and factory coverage. Each request must complete on this endpoint.
    fn coverage_logs(
        &self,
        factory: Address,
        addresses: &[Address],
        from: u64,
        to: u64,
    ) -> impl Future<Output = Result<(Vec<TransferLog>, Vec<FactoryLog>), ChainError>> + Send {
        async move {
            Ok((
                self.transfer_logs_to(addresses, from, to).await?,
                self.factory_logs(factory, addresses, from, to).await?,
            ))
        }
    }
    /// Complete coverage omitting transfer identities already backed by durable dual evidence.
    fn coverage_logs_excluding(
        &self,
        factory: Address,
        addresses: &[Address],
        from: u64,
        to: u64,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> impl Future<Output = Result<(Vec<TransferLog>, Vec<FactoryLog>), ChainError>> + Send {
        async move {
            Ok((
                self.transfer_logs_to_excluding(addresses, from, to, proven)
                    .await?,
                self.factory_logs(factory, addresses, from, to).await?,
            ))
        }
    }

    /// Fast discovery restricted to route contracts; discard dust before completion.
    fn discovery_logs(
        &self,
        addresses: &[Address],
        from: u64,
        to: u64,
        rules: &TransferRules,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> impl Future<Output = Result<Vec<TransferLog>, ChainError>> + Send {
        async move {
            Ok(self
                .transfer_logs_to_excluding(addresses, from, to, proven)
                .await?
                .into_iter()
                .filter(|log| rules.ignored_reason(&RawTransfer::from(log)).is_none())
                .collect())
        }
    }

    /// Finalized coverage partitions ignored raw logs without receipt, origin or timestamp RPC.
    /// Callers must compare ignored evidence from both endpoints before recording any of it.
    fn coverage_partition(
        &self,
        factory: Address,
        addresses: &[Address],
        from: u64,
        to: u64,
        rules: &TransferRules,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> impl Future<Output = Result<CoveragePartition, ChainError>> + Send {
        async move {
            let (logs, factory) = self
                .coverage_logs_excluding(factory, addresses, from, to, proven)
                .await?;
            let mut accepted = Vec::new();
            let mut ignored = Vec::new();
            for log in logs {
                let raw = RawTransfer::from(&log);
                if rules.ignored_reason(&raw).is_some() {
                    ignored.push(raw);
                } else {
                    accepted.push(log);
                }
            }
            Ok(CoveragePartition {
                transfers: accepted,
                ignored,
                factory,
            })
        }
    }

    /// Independently decode finalized factory events from a transaction's receipt.
    fn factory_receipt(
        &self,
        _tx: B256,
        _factory: Address,
    ) -> impl Future<Output = Result<Option<FactoryReceipt>, ChainError>> + Send {
        async { Err(ChainError::MissingField("factory receipt")) }
    }

    /// Returns the one head `confirmations` is evaluated on: `latest` for a depth, `safe` for
    /// `safe`, `finalized` for `finalized`. An unread `finalized` is 0, a lower bound, so a check
    /// on a depth or `safe` costs one head read.
    fn confirmation_heads(
        &self,
        confirmations: Confirmations,
    ) -> impl Future<Output = Result<ChainHeads, ChainError>> + Send;

    /// Returns the required tagged head and timestamp without reading a receipt. Production
    /// readers use exactly one eth_getBlockByNumber call, including the header hash.
    fn confirmation_probe(
        &self,
        confirmations: Confirmations,
    ) -> impl Future<Output = Result<(FinalizedHead, B256), ChainError>> + Send {
        async move {
            let heads = self.confirmation_heads(confirmations).await?;
            let number = match confirmations {
                Confirmations::Depth(_) => heads.latest,
                Confirmations::Safe => heads.safe,
                Confirmations::Finalized => Some(heads.finalized),
            }
            .ok_or(ChainError::MissingField("confirmation head"))?;
            let (hash, time) = self.header(number).await?;
            Ok((FinalizedHead { number, time }, hash))
        }
    }

    /// Returns the factory's `ForwarderCreated`, `Flushed`, and `FlushFailed` events about any
    /// supplied forwarder in the inclusive block range. Anyone can call the factory, so the caller
    /// decides which of them concern its own `(forwarder, treasury)` pairs.
    fn factory_logs(
        &self,
        factory: Address,
        forwarders: &[Address],
        from_block: u64,
        to_block: u64,
    ) -> impl Future<Output = Result<Vec<FactoryLog>, ChainError>> + Send;

    /// Returns ERC-20 transfers to any supplied recipient in the inclusive block range.
    fn transfer_logs_to(
        &self,
        addresses: &[Address],
        from_block: u64,
        to_block: u64,
    ) -> impl Future<Output = Result<Vec<TransferLog>, ChainError>> + Send;

    /// Omit proven `(transaction, block hash, block-wide log index)` identities. Production
    /// readers filter decoded logs before fetching receipt, timestamp or origin facts.
    fn transfer_logs_to_excluding(
        &self,
        addresses: &[Address],
        from: u64,
        to: u64,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> impl Future<Output = Result<Vec<TransferLog>, ChainError>> + Send {
        async move {
            Ok(self
                .transfer_logs_to(addresses, from, to)
                .await?
                .into_iter()
                .filter(|log| !proven.contains(&(log.tx_hash, log.block_hash, log.log_index)))
                .collect())
        }
    }

    /// Returns transfers of `tokens` to any address in `recipients` in the inclusive block range.
    ///
    /// A provider reader requests every transfer of the tokens, one request per block window
    /// whatever the recipient count, and keeps those to `recipients` locally.
    fn token_transfers(
        &self,
        tokens: &[Address],
        recipients: &BTreeSet<Address>,
        from_block: u64,
        to_block: u64,
    ) -> impl Future<Output = Result<Vec<TransferLog>, ChainError>> + Send {
        async move {
            let addresses = recipients.iter().copied().collect::<Vec<_>>();
            let logs = self
                .transfer_logs_to(&addresses, from_block, to_block)
                .await?;
            Ok(logs
                .into_iter()
                .filter(|log| tokens.contains(&log.token))
                .collect())
        }
    }

    /// Reads the transaction's receipt and the ERC-20 transfer at `receipt_log_index` in it.
    fn receipt_transfer(
        &self,
        tx_hash: B256,
        receipt_log_index: u64,
    ) -> impl Future<Output = Result<ReceiptLookup, ChainError>> + Send;

    /// Receipt, transaction, header and confirmation head independently decoded on this endpoint.
    fn confirmation_evidence(
        &self,
        tx: B256,
        position: u64,
        confirmations: Confirmations,
    ) -> impl Future<Output = Result<(ChainHeads, ReceiptLookup), ChainError>> + Send {
        async move {
            let heads = self.confirmation_heads(confirmations).await?;
            let receipt = self.receipt_transfer(tx, position).await?;
            Ok((heads, receipt))
        }
    }

    /// Receipt evidence at an already agreed checkpoint; absence is never a nonce verdict.
    fn finality_evidence(
        &self,
        tx: B256,
        position: u64,
        checkpoint: u64,
    ) -> impl Future<Output = Result<FinalityEvidence, ChainError>> + Send {
        async move {
            Ok(FinalityEvidence {
                finalized: checkpoint,
                receipt: self.receipt_transfer(tx, position).await?,
            })
        }
    }
}

/// The highest finalized head a reader has returned, so it never returns a lower one.
///
/// A load-balanced gateway can answer from nodes that disagree on `finalized` for minutes (Base
/// Sepolia's Tenderly gateway alternated between two heads 156 blocks apart), so a lower answer is
/// a stale node, not a finality violation: it is refused each time, and never marks the provider
/// unusable.
#[derive(Debug, Default)]
struct FinalizedGuard {
    last_finalized: Option<u64>,
}

impl FinalizedGuard {
    fn observe(&mut self, current: u64) -> Result<(), ChainError> {
        if let Some(previous) = self.last_finalized
            && current < previous
        {
            return Err(ChainError::FinalizedHeadRegressed { previous, current });
        }
        self.last_finalized = Some(current);
        Ok(())
    }
}

/// Bounded FIFO cache of values that never change for their key, such as a block's time by its
/// hash, so a reorged block at the same height never lends its data to a log from another block.
/// It evicts the oldest insertion, not the least recently used entry: a key's value never changes,
/// and the head scan reads the newest blocks, which are the newest insertions, so recency
/// tracking would buy nothing.
#[derive(Debug)]
struct FifoCache<K, V> {
    values: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> Default for FifoCache<K, V> {
    fn default() -> Self {
        Self {
            values: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

impl<K: std::hash::Hash + Eq + Clone, V: Clone> FifoCache<K, V> {
    fn get(&self, key: &K) -> Option<V> {
        self.values.get(key).cloned()
    }

    fn insert(&mut self, key: K, value: V) {
        if self.values.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
            if self.order.len() > BLOCK_TIME_CACHE_CAPACITY
                && let Some(oldest) = self.order.pop_front()
            {
                self.values.remove(&oldest);
            }
        }
    }
}

type BlockTimes = FifoCache<B256, DateTime<Utc>>;

/// Chain-log reader for one consumer of a shared [`EvmClient`].
///
/// Each consumer keeps its own finalized-head regression guard. Immutable block, transaction
/// and receipt facts are shared only by consumers of this endpoint; numbered/canonical headers
/// and finalized observations are always read independently. Every transfer it returns carries its
/// receipt position and its transaction's sender and nonce, read once per transaction. Each
/// request is bounded by the client's request timeout, so a provider that never answers fails the
/// read with a transport error instead of stalling its caller.
pub struct FinalizedReader {
    client: Arc<EvmClient>,
    finalized_guard: Mutex<FinalizedGuard>,
}

#[derive(Default)]
struct ImmutableFacts {
    block_times: Mutex<BlockTimes>,
    /// What a receipt says about its transaction, by `(tx_hash, block_hash)`.
    receipt_facts: Mutex<FifoCache<(B256, B256), ReceiptFacts>>,
    /// A transaction's sender and nonce, which its hash commits to.
    origins: Mutex<FifoCache<B256, (Address, u64)>>,
}

/// A freshly fetched receipt bound to the endpoint that fetched it.
pub struct HintReceipt<'a> {
    reader: &'a FinalizedReader,
    receipt: AnyTransactionReceipt,
    block_number: u64,
    block_hash: B256,
}
impl HintReceipt<'_> {
    /// Including height, used only to wait for confirmation.
    pub fn block_number(&self) -> u64 {
        self.block_number
    }
    /// Including hash, useful for tracking re-inclusion without reusing old decision fields.
    pub fn block_hash(&self) -> B256 {
        self.block_hash
    }
    /// Complete eligible transfers only; ignored receipts need no header/origin completion.
    /// Read this endpoint's canonical header independently and reuse only immutable endpoint facts.
    pub async fn complete(
        self,
        recipient: Address,
        rules: &TransferRules,
    ) -> Result<Option<HintEvidence>, ChainError> {
        self.reader
            .complete_hint(&self.receipt, recipient, rules)
            .await
    }
}
/// Independently decoded decision fields at the confirmed inclusion.
#[derive(Debug, PartialEq, Eq)]
pub struct HintEvidence {
    /// Routed positive transfers to the object's server-derived address.
    pub transfers: Vec<TransferLog>,
    block_number: u64,
    block_hash: B256,
    status: bool,
    block_time: DateTime<Utc>,
    origin: (Address, u64),
}

/// EIP-2718 type of an OP-stack deposit transaction (specs.optimism.io, "Deposits").
const DEPOSIT_TX_TYPE: u8 = 0x7e;

/// What the reader keeps of one receipt.
#[derive(Clone, Debug)]
struct ReceiptFacts {
    /// Block-wide log indexes of the receipt's logs, in receipt order.
    log_indexes: Vec<u64>,
    /// Origin for transactions outside the signed Ethereum envelope.
    special_origin: Option<(Address, u64)>,
}

impl fmt::Debug for FinalizedReader {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FinalizedReader")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

/// How a transfer-log request selects recipients.
#[derive(Clone, Copy)]
enum Recipients<'a> {
    /// In the request's recipient topic.
    Topic(&'a [Address]),
    /// Kept locally from every transfer of the requested tokens.
    Local(&'a BTreeSet<Address>),
}

/// Receipt facts compared by both endpoints before a system transfer enters custody.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SystemEvidence {
    /// Network-specific transaction type. Its sender is not a user nonce owner.
    pub tx_type: u8,
    sender: Address,
    position: usize,
    block_time: DateTime<Utc>,
}

enum Completion {
    Payment(TransferLog),
    System(RawTransfer),
}

/// A decoded transfer without a usable transaction origin.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct RawTransfer {
    /// Extra evidence for otherwise eligible system transfers. The immutable accounting
    /// digest covers only log fields, so future replays need no receipt or route history.
    #[serde(skip)]
    pub system: Option<SystemEvidence>,
    /// Transaction containing the event (no receipt lookup).
    pub tx_hash: B256,
    /// Block-wide log index, meaningful only with the block hash.
    pub log_index: u64,
    /// Including finalized block number.
    pub block_number: u64,
    /// Including finalized block hash.
    pub block_hash: B256,
    /// Emitting token contract.
    pub token: Address,
    /// Token sender.
    pub from: Address,
    /// Token recipient.
    pub to: Address,
    /// Atomic token amount.
    pub amount: AtomicAmount,
}

impl From<&TransferLog> for RawTransfer {
    fn from(log: &TransferLog) -> Self {
        Self {
            system: None,
            tx_hash: log.tx_hash,
            log_index: log.log_index,
            block_number: log.block_number,
            block_hash: log.block_hash,
            token: log.token,
            from: log.from,
            to: log.to,
            amount: log.amount,
        }
    }
}

/// Conservative operator floors; transfers outside them cannot enter the credit pipeline.
#[derive(Clone, Debug, Default)]
pub struct TransferRules {
    /// Lowest permitted atomic minimum across attested route versions.
    pub minimums: BTreeMap<Address, AtomicAmount>,
    /// Previously finalized ignored groups remain accounting evidence on restore/reissue.
    pub ignored_blocks: BTreeSet<(B256, Address, Address)>,
}

impl TransferRules {
    /// Stable reason for evidence kept outside merchant deposits.
    #[must_use]
    pub fn ignored_reason(&self, log: &RawTransfer) -> Option<&'static str> {
        if self
            .ignored_blocks
            .contains(&(log.block_hash, log.token, log.to))
        {
            return Some("previously_ignored");
        }
        match self.minimums.get(&log.token) {
            None => Some("unsupported_asset"),
            Some(_) if log.amount.value().is_zero() => Some("zero_amount"),
            Some(floor) if log.amount < *floor => Some("below_route_minimum"),
            Some(_) => None,
        }
    }
}

impl RawTransfer {
    fn complete(
        self,
        receipt_log_index: u64,
        block_time: DateTime<Utc>,
        (tx_from, tx_nonce): (Address, u64),
    ) -> TransferLog {
        TransferLog {
            tx_hash: self.tx_hash,
            receipt_log_index,
            log_index: self.log_index,
            block_number: self.block_number,
            block_hash: self.block_hash,
            block_time,
            tx_from,
            tx_nonce,
            token: self.token,
            from: self.from,
            to: self.to,
            amount: self.amount,
        }
    }
}

/// The sender and nonce of an OP-stack deposit transaction, from its receipt.
///
/// A deposit (type `0x7e`, specs.optimism.io, "Deposits") is derived from an L1 event and carries
/// no signature and no nonce. Its `from` is the L1 caller of `OptimismPortal.depositTransaction`,
/// aliased by adding `0x1111000000000000000000000000000000001111` when that caller is a contract,
/// as for every L1-to-L2 message and bridge mint; the node reports it as the receipt's `from`.
/// "Despite the lack of signature validation, we still increment the nonce of the from account",
/// and the receipt's `depositNonce` is "the nonce value of the from sender as registered before
/// the EVM processing", present on every deposit receipt since Canyon. So `(from, depositNonce)`
/// is the nonce the deposit consumed, as for a signed transaction. A deposit receipt without
/// `depositNonce` is refused rather than given a nonce. Only an independently verified,
/// service-known finalized replacement proves reversal; an account nonce change does not.
fn deposit_origin(receipt: &AnyTransactionReceipt) -> Result<(Address, u64), ChainError> {
    let nonce = receipt
        .other
        .get_deserialized::<alloy::primitives::U64>("depositNonce")
        .ok_or(ChainError::MissingField("receipt.depositNonce"))?
        .map_err(|error| ChainError::InvalidResponse(format!("receipt.depositNonce: {error}")))?;
    Ok((receipt.from(), nonce.to()))
}

impl FinalizedReader {
    /// Creates a reader with a fresh regression guard and the client’s endpoint-local fact cache.
    #[must_use]
    pub fn new(client: Arc<EvmClient>) -> Self {
        Self {
            client,
            finalized_guard: Mutex::new(FinalizedGuard::default()),
        }
    }

    /// Returns the shared client.
    #[must_use]
    pub const fn client(&self) -> &Arc<EvmClient> {
        &self.client
    }

    /// Returns the provider's current `latest` block number (`eth_blockNumber`).
    pub async fn latest_head(&self) -> Result<u64, ChainError> {
        self.client.latest_head().await
    }

    /// Returns the provider's current `safe` block number.
    pub async fn safe_head(&self) -> Result<u64, ChainError> {
        self.tagged_block_number(BlockNumberOrTag::Safe, "safe head fetch")
            .await
    }

    async fn block_time(&self, block_hash: B256) -> Result<DateTime<Utc>, ChainError> {
        let cached = self
            .client
            .facts
            .block_times
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&block_hash);
        if let Some(time) = cached {
            return Ok(time);
        }
        let block = self
            .client
            .bounded(
                "block timestamp fetch",
                self.client.provider.get_block_by_hash(block_hash),
            )
            .await?
            .ok_or(ChainError::MissingField("block"))?;
        let time = utc_timestamp(block.header.inner.timestamp)?;
        self.client
            .facts
            .block_times
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(block_hash, time);
        Ok(time)
    }

    /// Reads a receipt of any transaction type, an OP-stack deposit's included.
    async fn receipt(&self, tx_hash: B256) -> Result<Option<AnyTransactionReceipt>, ChainError> {
        self.client
            .bounded(
                "transaction receipt fetch",
                self.client.receipts.get_transaction_receipt(tx_hash),
            )
            .await
    }

    fn is_system(&self, receipt: &AnyTransactionReceipt) -> bool {
        self.client.is_system_type(receipt.inner.inner.r#type)
    }

    /// Nitro system messages and Bor state sync have no attributable replacement nonce.
    /// Even an RPC response with a numeric nonce cannot establish one for these types.
    async fn special_origin(
        &self,
        receipt: &AnyTransactionReceipt,
    ) -> Result<Option<(Address, u64)>, ChainError> {
        let chain = self.client.chain_id();
        if self.is_system(receipt) {
            return Err(ChainError::InvalidResponse(
                "system transaction has no user nonce".into(),
            ));
        }
        match (chain, receipt.inner.inner.r#type) {
            (_, DEPOSIT_TX_TYPE) => deposit_origin(receipt).map(Some),
            (Some(id @ (42_220 | 11_142_220)), 0x7b) => {
                // CIP-64 is a signed fee-currency transaction outside Ethereum's envelope.
                // Require the actual nonce: Alloy's catch-all transaction defaults missing fields.
                use alloy::primitives::{U64, U256};
                #[derive(Debug, serde::Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct FeeTransaction {
                    hash: B256,
                    chain_id: U64,
                    r#type: U64,
                    from: Address,
                    nonce: U64,
                    fee_currency: Address,
                    r: U256,
                    s: U256,
                    v: U64,
                }
                let tx: Option<FeeTransaction> = self
                    .client
                    .bounded(
                        "transaction fetch",
                        self.client.provider.raw_request(
                            "eth_getTransactionByHash".into(),
                            (receipt.transaction_hash,),
                        ),
                    )
                    .await?;
                let tx = tx.ok_or(ChainError::Reorganized("transaction fetch"))?;
                if tx.hash != receipt.transaction_hash
                    || tx.chain_id != U64::from(id)
                    || tx.from != receipt.from()
                    || tx.r#type != U64::from(0x7b)
                    || tx.fee_currency.is_zero()
                    || tx.r.is_zero()
                    || tx.s.is_zero()
                    || tx.v > U64::from(1)
                {
                    return Err(ChainError::Reorganized("receipt transaction identity"));
                }
                Ok(Some((tx.from, tx.nonce.to())))
            }
            _ => Ok(None),
        }
    }

    /// The sender and nonce of a signed transaction, read from the transaction; a deposit's come
    /// from its receipt ([`deposit_origin`]). A transaction the provider no longer knows was
    /// reorganized away between the reads.
    async fn origin(&self, tx_hash: B256) -> Result<(Address, u64), ChainError> {
        use alloy::consensus::{Transaction as _, Typed2718 as _};
        use alloy::network::TransactionResponse as _;

        let cached = self
            .client
            .facts
            .origins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&tx_hash);
        if let Some(origin) = cached {
            return Ok(origin);
        }
        let transaction = self
            .client
            .bounded(
                "transaction fetch",
                self.client.provider.get_transaction_by_hash(tx_hash),
            )
            .await?
            .ok_or(ChainError::Reorganized("transaction fetch"))?;
        if transaction.tx_hash() != tx_hash
            || self.client.is_system_type(transaction.ty())
            || self
                .client
                .labels
                .chain_id
                .is_some_and(|chain| transaction.chain_id() != Some(chain))
        {
            return Err(ChainError::Reorganized("receipt transaction identity"));
        }
        let origin = (transaction.from(), transaction.nonce());
        self.client
            .facts
            .origins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(tx_hash, origin);
        Ok(origin)
    }

    /// Require the exact receipt log and canonical header before separating custody-only
    /// transfers. Never cache this classification as an attributable transaction origin.
    async fn complete(&self, mut decoded: RawTransfer) -> Result<Completion, ChainError> {
        let RawTransfer {
            tx_hash,
            block_hash,
            log_index,
            ..
        } = decoded;
        let block_time = self.block_time(block_hash).await?;
        let cached = self
            .client
            .facts
            .receipt_facts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(tx_hash, block_hash));
        let facts = match cached {
            Some(facts) => facts,
            None => {
                let receipt = self
                    .receipt(tx_hash)
                    .await?
                    .ok_or(ChainError::Reorganized("receipt fetch"))?;
                if receipt.transaction_hash != tx_hash || receipt.block_hash != Some(block_hash) {
                    return Err(ChainError::Reorganized("receipt fetch"));
                }
                if self.is_system(&receipt) {
                    let mut matching = receipt
                        .logs()
                        .iter()
                        .enumerate()
                        .filter(|(_, log)| log.log_index == Some(log_index));
                    let (position, log) = matching
                        .next()
                        .ok_or(ChainError::MissingField("receipt log"))?;
                    if matching.next().is_some()
                        || !receipt.status()
                        || log.removed
                        || receipt.block_number != Some(decoded.block_number)
                        || !is_transfer(log)
                        || decode_transfer_log(log)?.as_ref() != Some(&decoded)
                        || self.header(decoded.block_number).await? != (block_hash, block_time)
                    {
                        return Err(ChainError::Reorganized("system transfer receipt"));
                    }
                    decoded.system = Some(SystemEvidence {
                        tx_type: receipt.inner.inner.r#type,
                        sender: receipt.from(),
                        position,
                        block_time,
                    });
                    return Ok(Completion::System(decoded));
                }
                let log_indexes = receipt
                    .logs()
                    .iter()
                    .map(|log| {
                        log.log_index
                            .ok_or(ChainError::MissingField("log.log_index"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let facts = ReceiptFacts {
                    log_indexes,
                    special_origin: self.special_origin(&receipt).await?,
                };
                self.client
                    .facts
                    .receipt_facts
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert((tx_hash, block_hash), facts.clone());
                facts
            }
        };
        let position = facts
            .log_indexes
            .iter()
            .position(|index| *index == log_index)
            .ok_or(ChainError::MissingField("receipt log"))?;
        let position = u64::try_from(position)
            .map_err(|_| ChainError::MissingField("receipt log position"))?;
        let origin = match facts.special_origin {
            Some(origin) => origin,
            None => self.origin(decoded.tx_hash).await?,
        };
        Ok(Completion::Payment(
            decoded.complete(position, block_time, origin),
        ))
    }

    async fn transfer_logs_request(
        &self,
        tokens: &[Address],
        recipients: Recipients<'_>,
        from_block: u64,
        to_block: u64,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> Result<Vec<TransferLog>, ChainError> {
        let logs = self
            .raw_transfer_logs(tokens, recipients, from_block, to_block)
            .await?;
        self.complete_logs(logs, recipients, proven).await
    }
    async fn raw_transfer_logs(
        &self,
        tokens: &[Address],
        recipients: Recipients<'_>,
        from_block: u64,
        to_block: u64,
    ) -> Result<Vec<Log>, ChainError> {
        let mut filter = Filter::new()
            .from_block(from_block)
            .to_block(to_block)
            .event_signature(Transfer::SIGNATURE_HASH);
        if let Recipients::Topic(addresses) = recipients {
            filter = filter.topic2(
                addresses
                    .iter()
                    .copied()
                    .fold(Topic::default(), Topic::extend),
            );
        }
        if !tokens.is_empty() {
            filter = filter.address(tokens.to_vec());
        }
        self.client
            .bounded("transfer log fetch", self.client.provider.get_logs(&filter))
            .await
    }
    async fn complete_logs(
        &self,
        logs: Vec<Log>,
        recipients: Recipients<'_>,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> Result<Vec<TransferLog>, ChainError> {
        let mut transfers = Vec::new();
        for log in logs {
            let Some(decoded) = decode_transfer_log(&log)? else {
                continue;
            };
            if let Recipients::Local(kept) = recipients
                && !kept.contains(&decoded.to)
            {
                continue;
            }
            if !proven.contains(&(decoded.tx_hash, decoded.block_hash, decoded.log_index))
                && let Completion::Payment(log) = self.complete(decoded).await?
            {
                transfers.push(log);
            }
        }
        Ok(transfers)
    }

    async fn transfer_logs(
        &self,
        addresses: &[Address],
        from_block: u64,
        to_block: u64,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> Result<Vec<TransferLog>, ChainError> {
        if from_block > to_block {
            return Err(ChainError::InvalidRange {
                from_block,
                to_block,
            });
        }
        if addresses.is_empty() {
            return Ok(Vec::new());
        }
        let mut transfers = Vec::new();
        for (window_from, window_to) in
            log_windows(from_block, to_block, self.client.max_log_blocks)?
        {
            for batch in addresses.chunks(MAX_ADDRESSES_PER_REQUEST) {
                transfers.extend(
                    self.transfer_logs_request(
                        &[],
                        Recipients::Topic(batch),
                        window_from,
                        window_to,
                        proven,
                    )
                    .await?,
                );
            }
        }
        Ok(transfers)
    }

    /// Discovery filters by token and sends at once; coverage reads every token, paced.
    async fn partitioned_transfers(
        &self,
        addresses: &[Address],
        from: u64,
        to: u64,
        rules: &TransferRules,
        proven: &BTreeSet<(B256, B256, u64)>,
        discovery: bool,
    ) -> Result<(Vec<TransferLog>, Vec<RawTransfer>), ChainError> {
        let tokens: Vec<_> = if discovery {
            rules.minimums.keys().copied().collect()
        } else {
            Vec::new()
        };
        if addresses.is_empty() || (discovery && tokens.is_empty()) {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut accepted = Vec::new();
        let mut ignored = Vec::new();
        for (start, end) in log_windows(from, to, self.client.max_log_blocks)? {
            for batch in addresses.chunks(MAX_ADDRESSES_PER_REQUEST) {
                if !discovery {
                    self.client.pace_coverage_log().await;
                }
                for log in self
                    .raw_transfer_logs(&tokens, Recipients::Topic(batch), start, end)
                    .await?
                {
                    let Some(raw) = decode_transfer_log(&log)? else {
                        continue;
                    };
                    if log.removed
                        || !batch.contains(&raw.to)
                        || !(start..=end).contains(&raw.block_number)
                    {
                        return Err(ChainError::Reorganized("transfer log range"));
                    }
                    if proven.contains(&(raw.tx_hash, raw.block_hash, raw.log_index)) {
                        continue;
                    }
                    if rules.ignored_reason(&raw).is_some() {
                        if !discovery {
                            ignored.push(raw);
                        }
                    } else {
                        match self.complete(raw).await? {
                            Completion::Payment(payment) => accepted.push(payment),
                            Completion::System(log) if !discovery => ignored.push(log),
                            Completion::System(_) => {}
                        }
                    }
                }
            }
        }
        Ok((accepted, ignored))
    }

    /// Every factory event in the range, one request whatever the forwarder count, kept when it
    /// is about one of `forwarders`.
    async fn factory_logs_request(
        &self,
        factory: Address,
        forwarders: &BTreeSet<Address>,
        from_block: u64,
        to_block: u64,
    ) -> Result<Vec<FactoryLog>, ChainError> {
        let filter = Filter::new()
            .address(factory)
            .from_block(from_block)
            .to_block(to_block)
            .event_signature(factory_event_signatures().to_vec());
        let logs = self
            .client
            .bounded("factory log fetch", self.client.provider.get_logs(&filter))
            .await?;
        let mut kept = Vec::new();
        for log in &logs {
            let decoded = decode_factory_log(log)?;
            if forwarders.contains(&decoded.event.forwarder()) {
                kept.push(decoded);
            }
        }
        Ok(kept)
    }

    async fn tagged_block_number(
        &self,
        tag: BlockNumberOrTag,
        operation: &'static str,
    ) -> Result<u64, ChainError> {
        Ok(self
            .client
            .bounded(operation, self.client.provider.get_block_by_number(tag))
            .await?
            .ok_or(ChainError::MissingField("tagged block"))?
            .header
            .inner
            .number)
    }
}

fn utc_timestamp(timestamp: u64) -> Result<DateTime<Utc>, ChainError> {
    i64::try_from(timestamp)
        .ok()
        .and_then(|value| DateTime::from_timestamp(value, 0))
        .ok_or(ChainError::InvalidTimestamp(timestamp))
}

fn decode_transfer_log(log: &Log) -> Result<Option<RawTransfer>, ChainError> {
    let topic_count = log.topics().len();
    let data_length = log.data().data.len();
    if topic_count != 3 || data_length != 32 {
        tracing::warn!(
            transaction_hash = ?log.transaction_hash,
            log_index = ?log.log_index,
            topic_count,
            data_length,
            "skipping Transfer log with a non-ERC-20 layout"
        );
        return Ok(None);
    }
    let decoded = match log.log_decode_validate::<Transfer>() {
        Ok(decoded) => decoded,
        Err(error) => {
            tracing::warn!(
                transaction_hash = ?log.transaction_hash,
                log_index = ?log.log_index,
                %error,
                "skipping invalid ERC-20 Transfer log"
            );
            return Ok(None);
        }
    };
    Ok(Some(RawTransfer {
        system: None,
        tx_hash: decoded
            .transaction_hash
            .ok_or(ChainError::MissingField("log.transaction_hash"))?,
        log_index: decoded
            .log_index
            .ok_or(ChainError::MissingField("log.log_index"))?,
        block_number: decoded
            .block_number
            .ok_or(ChainError::MissingField("log.block_number"))?,
        block_hash: decoded
            .block_hash
            .ok_or(ChainError::MissingField("log.block_hash"))?,
        token: decoded.address(),
        from: decoded.inner.data.from,
        to: decoded.inner.data.to,
        amount: AtomicAmount::new(decoded.inner.data.amount),
    }))
}

fn decode_factory_log(log: &Log) -> Result<FactoryLog, ChainError> {
    let event = FactoryEvent::decode(log.data())
        .map_err(|error| ChainError::InvalidResponse(format!("factory event: {error}")))?;
    Ok(FactoryLog {
        tx_hash: log
            .transaction_hash
            .ok_or(ChainError::MissingField("log.transaction_hash"))?,
        log_index: log
            .log_index
            .ok_or(ChainError::MissingField("log.log_index"))?,
        block_number: log
            .block_number
            .ok_or(ChainError::MissingField("log.block_number"))?,
        block_hash: log
            .block_hash
            .ok_or(ChainError::MissingField("log.block_hash"))?,
        event,
    })
}

/// Whether `log` is an ERC-20 `Transfer` event: the signature topic and the ERC-20 layout.
fn is_transfer(log: &Log) -> bool {
    log.topics().first() == Some(&Transfer::SIGNATURE_HASH)
}

impl ChainReader for FinalizedReader {
    async fn header(&self, number: u64) -> Result<(B256, DateTime<Utc>), ChainError> {
        let (height, hash, timestamp) = self
            .client
            .price_block(BlockNumberOrTag::Number(number))
            .await?;
        if height != number {
            return Err(ChainError::Reorganized("numbered header"));
        }
        Ok((hash, utc_timestamp(timestamp)?))
    }
    async fn factory_receipt(
        &self,
        tx: B256,
        factory: Address,
    ) -> Result<Option<FactoryReceipt>, ChainError> {
        let Some(receipt) = self.receipt(tx).await? else {
            return Ok(None);
        };
        let number = receipt
            .block_number
            .ok_or(ChainError::MissingField("receipt.block_number"))?;
        let hash = receipt
            .block_hash
            .ok_or(ChainError::MissingField("receipt.block_hash"))?;
        if receipt.transaction_hash != tx {
            return Err(ChainError::Reorganized("factory receipt"));
        }
        let (canonical, block_time) = self.header(number).await?;
        if hash != canonical {
            return Err(ChainError::Reorganized("factory header"));
        }
        // Read the transaction independently even for factory events with no token transfer.
        let origin = if self.is_system(&receipt) {
            FactoryOrigin::System(receipt.from(), receipt.inner.inner.r#type)
        } else {
            let (sender, nonce) = match self.special_origin(&receipt).await? {
                Some(origin) => origin,
                None => self.origin(tx).await?,
            };
            FactoryOrigin::Attributed(sender, nonce)
        };
        let mut logs = Vec::new();
        if receipt.status() {
            for log in receipt.logs() {
                if log.address() == factory
                    && log
                        .topics()
                        .first()
                        .is_some_and(|t| factory_event_signatures().contains(t))
                {
                    if log.transaction_hash != Some(tx)
                        || log.block_hash != Some(hash)
                        || log.block_number != Some(number)
                    {
                        return Err(ChainError::Reorganized("factory log identity"));
                    }
                    logs.push(decode_factory_log(log)?);
                }
            }
        }
        Ok(Some(FactoryReceipt {
            status: receipt.status(),
            block_number: number,
            block_hash: hash,
            block_time,
            origin,
            logs,
        }))
    }
    async fn finalized_head(&self) -> Result<FinalizedHead, ChainError> {
        Ok(self.finalized_header().await?.0)
    }

    async fn latest_header(&self) -> Result<FinalizedHead, ChainError> {
        let (number, _, timestamp) = self.client.price_block(BlockNumberOrTag::Latest).await?;
        Ok(FinalizedHead {
            number,
            time: utc_timestamp(timestamp)?,
        })
    }

    async fn finalized_header(&self) -> Result<(FinalizedHead, B256), ChainError> {
        let block = self
            .client
            .bounded(
                "finalized head fetch",
                self.client
                    .provider
                    .get_block_by_number(BlockNumberOrTag::Finalized),
            )
            .await?
            .ok_or(ChainError::MissingField("finalized block"))?;
        let current = block.header.inner.number;
        let time = utc_timestamp(block.header.inner.timestamp)?;
        self.finalized_guard
            .lock()
            .map_err(|_| ChainError::HealthStateUnavailable)?
            .observe(current)?;
        Ok((
            FinalizedHead {
                number: current,
                time,
            },
            block.header.hash,
        ))
    }

    async fn confirmation_probe(
        &self,
        confirmations: Confirmations,
    ) -> Result<(FinalizedHead, B256), ChainError> {
        if confirmations == Confirmations::Finalized {
            return self.finalized_header().await;
        }
        let tag = if confirmations.needs_safe() {
            BlockNumberOrTag::Safe
        } else {
            BlockNumberOrTag::Latest
        };
        let (number, hash, timestamp) = self.client.price_block(tag).await?;
        Ok((
            FinalizedHead {
                number,
                time: utc_timestamp(timestamp)?,
            },
            hash,
        ))
    }

    async fn confirmation_heads(
        &self,
        confirmations: Confirmations,
    ) -> Result<ChainHeads, ChainError> {
        let mut heads = ChainHeads::default();
        if confirmations.needs_latest() {
            heads.latest = Some(self.client.latest_head().await?);
        } else if confirmations.needs_safe() {
            heads.safe = Some(self.safe_head().await?);
        } else {
            heads.finalized = ChainReader::finalized_head(self).await?.number;
        }
        Ok(heads)
    }

    async fn transfer_logs_to(
        &self,
        addresses: &[Address],
        from_block: u64,
        to_block: u64,
    ) -> Result<Vec<TransferLog>, ChainError> {
        self.transfer_logs(addresses, from_block, to_block, &BTreeSet::new())
            .await
    }

    async fn transfer_logs_to_excluding(
        &self,
        addresses: &[Address],
        from: u64,
        to: u64,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> Result<Vec<TransferLog>, ChainError> {
        self.transfer_logs(addresses, from, to, proven).await
    }

    async fn discovery_logs(
        &self,
        addresses: &[Address],
        from: u64,
        to: u64,
        rules: &TransferRules,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> Result<Vec<TransferLog>, ChainError> {
        Ok(self
            .partitioned_transfers(addresses, from, to, rules, proven, true)
            .await?
            .0)
    }

    async fn coverage_partition(
        &self,
        factory: Address,
        addresses: &[Address],
        from: u64,
        to: u64,
        rules: &TransferRules,
        proven: &BTreeSet<(B256, B256, u64)>,
    ) -> Result<CoveragePartition, ChainError> {
        let (accepted, ignored) = self
            .partitioned_transfers(addresses, from, to, rules, proven, false)
            .await?;
        Ok(CoveragePartition {
            transfers: accepted,
            ignored,
            factory: self.factory_logs(factory, addresses, from, to).await?,
        })
    }

    async fn token_transfers(
        &self,
        tokens: &[Address],
        recipients: &BTreeSet<Address>,
        from_block: u64,
        to_block: u64,
    ) -> Result<Vec<TransferLog>, ChainError> {
        if from_block > to_block {
            return Err(ChainError::InvalidRange {
                from_block,
                to_block,
            });
        }
        let mut transfers = Vec::new();
        if tokens.is_empty() || recipients.is_empty() {
            return Ok(transfers);
        }
        for (window_from, window_to) in
            log_windows(from_block, to_block, self.client.max_log_blocks)?
        {
            transfers.extend(
                self.transfer_logs_request(
                    tokens,
                    Recipients::Local(recipients),
                    window_from,
                    window_to,
                    &BTreeSet::new(),
                )
                .await?,
            );
        }
        Ok(transfers)
    }

    async fn factory_logs(
        &self,
        factory: Address,
        forwarders: &[Address],
        from_block: u64,
        to_block: u64,
    ) -> Result<Vec<FactoryLog>, ChainError> {
        if from_block > to_block {
            return Err(ChainError::InvalidRange {
                from_block,
                to_block,
            });
        }
        let mut logs = Vec::new();
        if forwarders.is_empty() {
            return Ok(logs);
        }
        let forwarders = forwarders.iter().copied().collect::<BTreeSet<_>>();
        for (window_from, window_to) in
            log_windows(from_block, to_block, self.client.max_log_blocks)?
        {
            self.client.pace_coverage_log().await;
            logs.extend(
                self.factory_logs_request(factory, &forwarders, window_from, window_to)
                    .await?,
            );
        }
        Ok(logs)
    }

    async fn receipt_transfer(
        &self,
        tx_hash: B256,
        receipt_log_index: u64,
    ) -> Result<ReceiptLookup, ChainError> {
        self.receipt_lookup(tx_hash, receipt_log_index).await
    }
}

impl FinalizedReader {
    /// Poll inclusion without reading decision fields before confirmation. Completion stays bound
    /// to this reader, so another endpoint cannot complete or reuse its receipt.
    pub async fn hint_receipt(&self, tx_hash: B256) -> Result<Option<HintReceipt<'_>>, ChainError> {
        let Some(receipt) = self.receipt(tx_hash).await? else {
            return Ok(None);
        };
        if receipt.transaction_hash != tx_hash {
            return Err(ChainError::Reorganized("hint receipt transaction hash"));
        }
        let block_number = receipt
            .block_number
            .ok_or(ChainError::MissingField("receipt.block_number"))?;
        let block_hash = receipt
            .block_hash
            .ok_or(ChainError::MissingField("receipt.block_hash"))?;
        Ok(Some(HintReceipt {
            reader: self,
            receipt,
            block_number,
            block_hash,
        }))
    }

    async fn complete_hint(
        &self,
        receipt: &AnyTransactionReceipt,
        recipient: Address,
        rules: &TransferRules,
    ) -> Result<Option<HintEvidence>, ChainError> {
        let tx_hash = receipt.transaction_hash;
        let mut candidates = Vec::new();
        if receipt.status() {
            for (position, log) in receipt.logs().iter().enumerate() {
                if is_transfer(log)
                    && let Some(decoded) = decode_transfer_log(log)?
                    && decoded.to == recipient
                    && rules.ignored_reason(&decoded).is_none()
                {
                    if log.transaction_hash != Some(tx_hash)
                        || log.block_number != receipt.block_number
                        || log.block_hash != receipt.block_hash
                    {
                        return Err(ChainError::MissingField("hint receipt.log_identity"));
                    }
                    let position = u64::try_from(position)
                        .map_err(|_| ChainError::MissingField("hint receipt position"))?;
                    candidates.push((position, decoded));
                }
            }
        }
        if candidates.is_empty() || self.is_system(receipt) {
            return Ok(None);
        }
        let (time, origin) = self.receipt_details(tx_hash, receipt).await?;
        Ok(Some(HintEvidence {
            transfers: candidates
                .into_iter()
                .map(|(position, log)| log.complete(position, time, origin))
                .collect(),
            status: receipt.status(),
            block_time: time,
            origin,
            block_number: receipt
                .block_number
                .ok_or(ChainError::MissingField("receipt.block_number"))?,
            block_hash: receipt
                .block_hash
                .ok_or(ChainError::MissingField("receipt.block_hash"))?,
        }))
    }

    async fn receipt_details(
        &self,
        tx_hash: B256,
        receipt: &AnyTransactionReceipt,
    ) -> Result<(DateTime<Utc>, (Address, u64)), ChainError> {
        let block_number = receipt
            .block_number
            .ok_or(ChainError::MissingField("receipt.block_number"))?;
        let block_hash = receipt
            .block_hash
            .ok_or(ChainError::MissingField("receipt.block_hash"))?;
        let (canonical_hash, block_time) = self.header(block_number).await?;
        if canonical_hash != block_hash {
            return Err(ChainError::Reorganized("receipt block header"));
        }
        self.client
            .facts
            .block_times
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(block_hash, block_time);
        let origin = match self.special_origin(receipt).await? {
            Some(origin) => origin,
            None => {
                let origin = self.origin(tx_hash).await?;
                if origin.0 != receipt.from() {
                    return Err(ChainError::Reorganized("receipt transaction identity"));
                }
                origin
            }
        };
        Ok((block_time, origin))
    }

    async fn receipt_lookup(
        &self,
        tx_hash: B256,
        receipt_log_index: u64,
    ) -> Result<ReceiptLookup, ChainError> {
        let Some(receipt) = self.receipt(tx_hash).await? else {
            return Ok(ReceiptLookup::Missing);
        };
        let block_number = receipt
            .block_number
            .ok_or(ChainError::MissingField("receipt.block_number"))?;
        let block_hash = receipt
            .block_hash
            .ok_or(ChainError::MissingField("receipt.block_hash"))?;
        if receipt.transaction_hash != tx_hash {
            return Err(ChainError::Reorganized("receipt transaction hash"));
        }
        let log = usize::try_from(receipt_log_index)
            .ok()
            .and_then(|position| receipt.logs().get(position));
        let decoded = match log {
            Some(log) if receipt.status() && is_transfer(log) => {
                if log.transaction_hash != Some(tx_hash)
                    || log.block_number != Some(block_number)
                    || log.block_hash != Some(block_hash)
                {
                    return Err(ChainError::MissingField("receipt.log_identity"));
                }
                decode_transfer_log(log)?
            }
            _ => None,
        };
        let (block_time, origin) = self.receipt_details(tx_hash, &receipt).await?;
        let transfer = decoded
            .map(|decoded| Box::new(decoded.complete(receipt_log_index, block_time, origin)));
        Ok(ReceiptLookup::Included {
            block_number,
            block_hash,
            status: receipt.status(),
            block_time,
            tx_from: origin.0,
            tx_nonce: origin.1,
            transfer,
        })
    }
}

#[cfg(test)]
fn block_windows(from_block: u64, to_block: u64) -> Result<Vec<(u64, u64)>, ChainError> {
    log_windows(
        from_block,
        to_block,
        u32::try_from(MAX_BLOCKS_PER_REQUEST)
            .map_err(|_| ChainError::MissingField("window limit"))?,
    )
}
/// Split inclusive coverage ranges at the measured per-endpoint limit.
pub fn log_windows(
    from_block: u64,
    to_block: u64,
    limit: u32,
) -> Result<Vec<(u64, u64)>, ChainError> {
    if from_block > to_block || limit == 0 {
        return Err(ChainError::InvalidRange {
            from_block,
            to_block,
        });
    }
    let mut windows = Vec::new();
    let mut start = from_block;
    loop {
        let end = start
            .saturating_add(u64::from(limit).saturating_sub(1))
            .min(to_block);
        windows.push((start, end));
        if end == to_block {
            break;
        }
        start = end.checked_add(1).ok_or(ChainError::InvalidRange {
            from_block,
            to_block,
        })?;
    }
    Ok(windows)
}

#[cfg(test)]
mod tests;
