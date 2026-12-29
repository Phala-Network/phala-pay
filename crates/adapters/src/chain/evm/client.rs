//! The JSON-RPC client of one provider of one chain.
use std::fmt::{self, Formatter};
use std::future::{Future, IntoFuture};
use std::sync::Arc;
use std::time::Duration;

use alloy::eips::{BlockId, BlockNumberOrTag};
use alloy::network::AnyNetwork;
use alloy::primitives::{Address, B256, Bytes, U256};
use alloy::providers::{CallItem, MULTICALL3_ADDRESS, MulticallError, Provider, RootProvider};
use alloy::rpc::client::ClientBuilder;
use alloy::rpc::types::{Filter, Log, TransactionInput, TransactionReceipt, TransactionRequest};
use alloy::sol_types::SolCall;
use alloy::transports::TransportError;
use tokio::time::timeout;

use super::metrics::{self, CallLabels, CountingLayer};
use super::{
    ChainError, EIP1271_MAGIC_VALUE, FinalizedReader, ImmutableFacts, SnapshotCall, aggregate3Call,
    endpoint, isValidSignatureCall, rate_limit,
};
use crate::chain::flush::{balanceOfCall, encode_balance_of};
use crate::redaction::Redacted;

/// Least time between the starts of an endpoint's coverage `eth_getLogs` requests, for the
/// strictest provider: Infura's free tier allows 500 credits/s at 255 a request, so any second may
/// hold only one. The extra 100 ms absorbs delivery jitter. BlockPI's 400 RU/s at 50 allows eight.
pub(super) const COVERAGE_LOG_SPACING: Duration = Duration::from_millis(1_100);

/// Timeout for one bounded RPC request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Canonical Multicall3 deployment, through which every batched balance read is
/// aggregated; `topup run` refuses a chain where it is missing or differs.
pub const MULTICALL3: Address = MULTICALL3_ADDRESS;

/// Calls aggregated into one Multicall3 `eth_call`, bounding its calldata (about 200 bytes per
/// call) and gas (a few thousand per view call). Startup/deploy preflight requires both endpoints
/// to accept a complete chunk at canonical state pins.
pub const MULTICALL_CHUNK: usize = 1_000;

/// Alloy HTTP client for one RPC provider of one chain, shared by every consumer.
///
/// Errors carry the provider label, never the URL. Every request is bounded by the request
/// timeout, those of the [`FinalizedReader`]s built on it included, and a request that outlasts
/// it fails as a transport error, which every caller retries.
#[derive(Clone)]
pub struct EvmClient {
    pub(super) provider: RootProvider,
    /// The same transport read with alloy's catch-all network, for receipts: its receipt envelope
    /// takes any EIP-2718 type, such as an OP-stack deposit's (`0x7e`), which the Ethereum
    /// network's refuses.
    pub(super) receipts: RootProvider<AnyNetwork>,
    pub(super) endpoint: Redacted,
    request_timeout: Duration,
    pub(super) labels: CallLabels,
    http: reqwest::Client,
    pub(super) state: Arc<endpoint::EndpointState>,
    pub(super) max_log_blocks: u32,
    /// Start of the last coverage log request, across partitions, rounds and clones.
    last_coverage_log: Arc<tokio::sync::Mutex<Option<tokio::time::Instant>>>,
    pub(super) facts: Arc<ImmutableFacts>,
}

impl fmt::Debug for EvmClient {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EvmClient")
            .field("endpoint", &self.endpoint)
            .field("request_timeout", &self.request_timeout)
            .field("labels", &self.labels)
            .finish_non_exhaustive()
    }
}

/// Ethereum and catch-all providers on one HTTP client whose every request is counted under
/// `labels` ([`metrics`]).
fn counted_providers(
    endpoint: &Redacted,
    labels: &CallLabels,
    http: &reqwest::Client,
    state: &Arc<endpoint::EndpointState>,
) -> (RootProvider, RootProvider<AnyNetwork>) {
    let client = ClientBuilder::default()
        .layer(
            alloy::transports::layers::RetryBackoffLayer::new_with_policy(
                2,
                250,
                500,
                endpoint::EndpointRetry(Arc::clone(state)),
            ),
        )
        .layer(CountingLayer::new(labels.clone(), Arc::clone(state)))
        .http_with_client(http.clone(), endpoint.expose().clone());
    (RootProvider::new(client.clone()), RootProvider::new(client))
}

impl EvmClient {
    /// Install durable monitoring on all clones of this endpoint before sending service calls.
    pub fn record_calls_with(
        &self,
        recorder: Arc<dyn metrics::RpcCallRecorder>,
    ) -> Result<(), metrics::RpcAccountingError> {
        self.state
            .recorder
            .set(recorder)
            .map_err(|_| metrics::RpcAccountingError)
    }

    /// Hold every request of all clones to the limit of the provider account it bills. The first
    /// limiter installed stays.
    pub fn limit_rate_with(&self, limiter: &Arc<rate_limit::RateLimiter>) {
        self.state.limiter.get_or_init(|| Arc::clone(limiter));
    }

    /// Whether both endpoints wait for the same account limit.
    #[cfg(any(test, feature = "test-support"))]
    pub fn shares_rate_limit_with(&self, other: &Self) -> bool {
        match (self.state.limiter.get(), other.state.limiter.get()) {
            (Some(own), Some(other)) => Arc::ptr_eq(own, other),
            _ => false,
        }
    }

    /// Enforce the hint's 12 read / 8 verify calls over its entire future, retries included.
    pub async fn hint_call_limits<T>(&self, verify: &Self, work: impl Future<Output = T>) -> T {
        metrics::task_call_limits(self.labels.clone(), verify.labels.clone(), work).await
    }

    /// Waits until [`COVERAGE_LOG_SPACING`] has passed since the endpoint's last coverage log request.
    pub(super) async fn pace_coverage_log(&self) {
        let mut last = self.last_coverage_log.lock().await;
        if let Some(previous) = *last {
            tokio::time::sleep(COVERAGE_LOG_SPACING.saturating_sub(previous.elapsed())).await;
        }
        *last = Some(tokio::time::Instant::now());
    }

    /// Creates a client with the production request timeout.
    pub fn new(rpc_url: &str) -> Result<Self, ChainError> {
        Self::with_timeout(rpc_url, REQUEST_TIMEOUT)
    }

    /// Creates a client with an explicit request timeout, for tests.
    pub fn with_timeout(rpc_url: &str, request_timeout: Duration) -> Result<Self, ChainError> {
        let endpoint = Redacted::parse(rpc_url).map_err(|_| ChainError::InvalidUrl)?;
        if !matches!(endpoint.expose().scheme(), "http" | "https") {
            return Err(ChainError::InvalidUrl);
        }
        let labels = CallLabels::default();
        let state = Arc::new(endpoint::EndpointState::default());
        let observed = Arc::clone(&state);
        let host = endpoint
            .expose()
            .host_str()
            .ok_or(ChainError::InvalidUrl)?
            .to_owned();
        // Reqwest's documented classifier observes HTTP status before Alloy normalizes error
        // bodies. It disables reqwest's own replays: Alloy is the sole retry layer.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(request_timeout)
            .retry(reqwest::retry::for_host(host).classify_fn(move |reply| {
                if let Some(status) = reply.status() {
                    observed.http_status(status.as_u16());
                    metrics::observe_http_status(status.as_u16());
                }
                reply.success()
            }))
            .build()
            .map_err(|_| ChainError::InvalidUrl)?;
        let (provider, receipts) = counted_providers(&endpoint, &labels, &http, &state);
        Ok(Self {
            provider,
            receipts,
            endpoint,
            request_timeout,
            labels,
            http,
            state,
            max_log_blocks: 3_000,
            last_coverage_log: Arc::default(),
            facts: Arc::new(ImmutableFacts::default()),
        })
    }

    /// Labels provider errors and call counters with the configured provider id instead of the
    /// URL.
    #[must_use]
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        let provider = provider.into();
        self.labels.provider.clone_from(&provider);
        self.endpoint = self.endpoint.with_provider(provider);
        (self.provider, self.receipts) =
            counted_providers(&self.endpoint, &self.labels, &self.http, &self.state);
        self
    }

    /// Counts this client's calls under `chain_id`.
    #[must_use]
    pub fn with_chain_id(mut self, chain_id: u64) -> Self {
        self.labels.chain_id = Some(chain_id);
        (self.provider, self.receipts) =
            counted_providers(&self.endpoint, &self.labels, &self.http, &self.state);
        self
    }

    /// Configured chain identity, also checked against independently read transactions.
    pub fn chain_id(&self) -> Option<u64> {
        self.labels.chain_id
    }
    /// Records independently decoded disagreement using bounded labels, never endpoint URLs.
    pub fn disagreement(&self, method: &'static str) {
        let method = if metrics::METHODS.contains(&method) {
            method
        } else {
            "other"
        };
        metrics::record_error(&self.labels, &[method], "disagreement");
        tracing::warn!(tags.alert="TopupRpcDisagreement",provider=%self.labels.provider,chain_id=?self.labels.chain_id,method,"decoded endpoint evidence disagreed; waiting");
    }

    /// Whether a production endpoint passed its independent contract identity check.
    pub fn contract_ready(&self) -> bool {
        self.state.contract_ready()
    }
    /// Change contract readiness only after a dual check; transport successes cannot change it.
    pub fn contract_checked(&self, passed: bool) {
        self.state.contract_checked(passed);
    }
    /// Measured provider-specific log window limit.
    pub fn with_max_log_blocks(mut self, blocks: u32) -> Self {
        self.max_log_blocks = blocks;
        self
    }

    /// Marks the verification endpoint for the UTC daily-credit halt.
    pub fn as_verify(self) -> Self {
        self.state.set_verify();
        self
    }

    /// Endpoint readiness, independent of the API and other chains.
    pub fn ready(&self) -> bool {
        self.state.ready()
    }

    /// Record a final decoded capability failure in the readiness streak.
    pub fn mark_not_ready(&self) {
        self.state.failed();
    }
    /// Read the typed endpoint chain identity.
    pub async fn network_id(&self) -> Result<u64, ChainError> {
        self.bounded("chain identity", self.provider.get_chain_id())
            .await
    }
    /// Measured inclusive log request limit.
    pub fn max_log_blocks(&self) -> u32 {
        self.max_log_blocks
    }
    /// Check a receipt against blockHash getLogs in up to eight finalized blocks.
    /// Finding no log sample in this bounded history is not an RPC failure.
    pub async fn check_receipt_logs(&self, number: u64) -> Result<(), ChainError> {
        // blockTimestamp is optional RPC metadata and can differ between methods (#461).
        let same_log = |actual: &Log, expected: &Log| {
            let mut actual = actual.clone();
            let mut expected = expected.clone();
            actual.block_timestamp = None;
            expected.block_timestamp = None;
            actual == expected
        };
        for number in (number.saturating_sub(7)..=number).rev() {
            let block = self
                .bounded(
                    "self-test finalized block",
                    self.provider
                        .get_block_by_number(BlockNumberOrTag::Number(number)),
                )
                .await?
                .ok_or(ChainError::MissingField("self-test block"))?;
            let logs = self
                .logs(&Filter::new().at_block_hash(block.header.hash))
                .await?;
            let sample_hash = logs
                .first()
                .map(|log| {
                    log.transaction_hash
                        .ok_or(ChainError::MissingField("self-test log transaction"))
                })
                .transpose()?;
            if sample_hash.is_some_and(|hash| !block.transactions.hashes().any(|tx| tx == hash)) {
                return Err(ChainError::Reorganized("self-test log transaction"));
            }
            // Prefer a known logged transaction; still inspect receipts when getLogs is empty,
            // so an endpoint omitting logs from either response cannot pass as "no sample".
            for hash in sample_hash
                .into_iter()
                .chain(block.transactions.hashes().take(20))
            {
                let reader = FinalizedReader::new(Arc::new(self.clone()));
                let Some(receipt) = reader.receipt(hash).await? else {
                    return Err(ChainError::MissingField("self-test receipt"));
                };
                if receipt.transaction_hash != hash
                    || receipt.block_number != Some(number)
                    || receipt.block_hash != Some(block.header.hash)
                {
                    return Err(ChainError::Reorganized("self-test receipt"));
                }
                if let Some(sample) = logs.iter().find(|log| log.transaction_hash == Some(hash))
                    && !receipt.logs().iter().any(|log| same_log(log, sample))
                {
                    return Err(ChainError::MissingField("self-test receipt log"));
                }
                if let Some(log) = receipt.logs().first() {
                    if !logs.iter().any(|candidate| same_log(candidate, log)) {
                        return Err(ChainError::MissingField("self-test receipt log"));
                    }
                    // A system receipt can prove log agreement but cannot exercise the
                    // signed transaction reader. Keep looking for an attributable sample.
                    if reader.is_system(&receipt) {
                        continue;
                    }
                    reader.receipt_lookup(hash, 0).await?;
                    return Ok(());
                }
            }
        }
        tracing::warn!(
            "RPC receipt/log self-test found no finalized log sample within eight blocks"
        );
        Ok(())
    }

    /// Current-state pins come from this endpoint's own head, two blocks behind latest.
    pub async fn current_pin(&self) -> Result<(u64, B256, u64), ChainError> {
        let latest = self.latest_head().await?;
        self.price_block(BlockNumberOrTag::Number(latest.saturating_sub(2)))
            .await
    }

    /// Reads one addressed or recipient-topic filter, with no endpoint fallback.
    pub async fn logs(&self, filter: &Filter) -> Result<Vec<Log>, ChainError> {
        self.bounded("eth_getLogs", self.provider.get_logs(filter))
            .await
    }

    /// Executes a heterogeneous Multicall3 aggregate at a canonical hash pin.
    pub async fn multicall(
        &self,
        calls: Vec<(Address, Bytes)>,
        hash: B256,
    ) -> Result<Bytes, ChainError> {
        let calls = calls
            .into_iter()
            .map(|(target, call_data)| SnapshotCall {
                target,
                allowFailure: false,
                callData: call_data,
            })
            .collect();
        self.call(
            "snapshot multicall",
            MULTICALL3,
            aggregate3Call { calls }.abi_encode().into(),
            Some(BlockId::hash_canonical(hash)),
        )
        .await
    }

    /// Returns the redacted endpoint, for scheme checks and log labels.
    #[must_use]
    pub const fn endpoint(&self) -> &Redacted {
        &self.endpoint
    }

    /// Returns the bound applied to each request of the bounded methods.
    #[must_use]
    pub const fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    fn transport(&self, operation: &'static str, error: &TransportError) -> ChainError {
        if let TransportError::Transport(kind) = error
            && kind
                .as_custom()
                .and_then(|error| error.downcast_ref::<reqwest::Error>())
                .is_some_and(reqwest::Error::is_timeout)
        {
            return ChainError::Transport(self.endpoint.timeout_error(operation));
        }
        ChainError::Transport(self.endpoint.rpc_error(operation, error))
    }

    /// Applies the request timeout, leaving the node's own answer to the caller.
    async fn within<T>(
        &self,
        operation: &'static str,
        request: impl IntoFuture<Output = Result<T, TransportError>>,
    ) -> Result<Result<T, TransportError>, ChainError> {
        timeout(self.request_timeout, request)
            .await
            .map_err(|_| ChainError::Transport(self.endpoint.timeout_error(operation)))
    }

    pub(super) async fn bounded<T>(
        &self,
        operation: &'static str,
        request: impl IntoFuture<Output = Result<T, TransportError>>,
    ) -> Result<T, ChainError> {
        let result = self.within(operation, request).await;
        match result {
            Ok(Ok(value)) => {
                self.state.succeeded();
                Ok(value)
            }
            Ok(Err(TransportError::Transport(
                alloy::transports::TransportErrorKind::NonRetryable(error),
            ))) if error.is::<metrics::HintCallLimit>() => Err(ChainError::HintCallLimit),
            Ok(Err(error)) => {
                self.state.failed();
                Err(self.transport(operation, &error))
            }
            Err(error) => {
                self.state.failed();
                Err(error)
            }
        }
    }

    /// Aggregates same-typed view calls through Multicall3 `aggregate3` at `block`, one `eth_call`
    /// per [`MULTICALL_CHUNK`] calls, each with `allowFailure = false`, so one failing call fails
    /// the read instead of yielding a partial answer.
    ///
    /// These reads never use JSON-RPC batches or one request per item: public providers throttle
    /// batches far below their single-request limits (Tenderly's public Sepolia gateway refuses
    /// any batch of more than five `eth_call`s with `429 rate limit exceeded`, which failed
    /// reconciliation once a chain had six addresses), and one request per
    /// address grows with every address ever issued.
    async fn aggregate<D: SolCall + 'static>(
        &self,
        operation: &'static str,
        calls: Vec<CallItem<D>>,
        block: BlockId,
    ) -> Result<Vec<D::Return>, ChainError> {
        let mut results = Vec::with_capacity(calls.len());
        let mut calls = calls.into_iter().peekable();
        while calls.peek().is_some() {
            let multicall = self
                .provider
                .multicall()
                .dynamic::<D>()
                .extend_calls(calls.by_ref().take(MULTICALL_CHUNK))
                .block(block);
            let returns = timeout(self.request_timeout, multicall.aggregate3())
                .await
                .map_err(|_| ChainError::Transport(self.endpoint.timeout_error(operation)))?
                .map_err(|error| match error {
                    MulticallError::TransportError(error) => self.transport(operation, &error),
                    other => ChainError::InvalidResponse(format!("{operation}: {other}")),
                })?;
            for returned in returns {
                results.push(returned.map_err(|failure| {
                    ChainError::InvalidResponse(format!(
                        "{operation}: call {} returned undecodable data",
                        failure.idx
                    ))
                })?);
            }
        }
        Ok(results)
    }

    /// Reads code at one explicit canonical hash, shared by startup capability checks.
    pub async fn code_at_id(&self, address: Address, block: BlockId) -> Result<Bytes, ChainError> {
        self.bounded(
            "canonical code",
            self.provider.get_code_at(address).block_id(block),
        )
        .await
    }

    /// Reads ERC-20 balances at one block through Multicall3.
    pub async fn token_balances(
        &self,
        token: Address,
        addresses: &[Address],
        block: impl Into<BlockId>,
    ) -> Result<Vec<U256>, ChainError> {
        let calls = addresses
            .iter()
            .map(|address| CallItem::<balanceOfCall>::new(token, encode_balance_of(*address)))
            .collect();
        self.aggregate("balanceOf multicall", calls, block.into())
            .await
    }

    /// Reads the runtime code deployed at `address`.
    pub async fn code_at(&self, address: Address) -> Result<Bytes, ChainError> {
        self.bounded("eth_getCode", self.provider.get_code_at(address))
            .await
    }

    /// Asks the contract at `account`, as of block `block`, whether `signature` is its signature
    /// of `hash` (EIP-1271): `true` only when `isValidSignature(hash, signature)` returns the
    /// magic value `0x1626ba7e`. A revert or any other return value is `false`; a transport
    /// failure is an error.
    pub async fn is_valid_signature(
        &self,
        account: Address,
        hash: B256,
        signature: Bytes,
        block: impl Into<BlockId>,
    ) -> Result<bool, ChainError> {
        let operation = "isValidSignature call";
        let input = isValidSignatureCall { hash, signature }.abi_encode();
        let tx = TransactionRequest::default()
            .to(account)
            .input(TransactionInput::new(input.into()));
        let output = match self
            .within(operation, self.provider.call(tx).block(block.into()))
            .await?
        {
            Ok(output) => output,
            // The node executed the call and it reverted: the contract refuses the signature.
            Err(TransportError::ErrorResp(ref payload)) if payload.code == 3 => return Ok(false),
            Err(error) => return Err(self.transport(operation, &error)),
        };
        let value = isValidSignatureCall::abi_decode_returns_validate(&output)
            .map_err(|_| ChainError::InvalidResponse("EIP-1271 returned malformed data".into()))?;
        Ok(value.0 == EIP1271_MAGIC_VALUE)
    }

    /// Runs one `eth_call`, at `block` when given and otherwise at the node's default block.
    pub async fn call(
        &self,
        operation: &'static str,
        to: Address,
        input: Bytes,
        block: Option<BlockId>,
    ) -> Result<Bytes, ChainError> {
        let tx = TransactionRequest::default()
            .to(to)
            .input(TransactionInput::new(input));
        match block {
            Some(block) => {
                self.bounded(operation, self.provider.call(tx).block(block))
                    .await
            }
            None => self.bounded(operation, self.provider.call(tx)).await,
        }
    }

    /// Reads a transaction receipt by hash.
    pub async fn receipt(&self, hash: B256) -> Result<Option<TransactionReceipt>, ChainError> {
        self.bounded(
            "transaction receipt",
            self.provider.get_transaction_receipt(hash),
        )
        .await
    }

    pub(super) fn is_system_type(&self, tx_type: u8) -> bool {
        let chain = self.chain_id();
        match (chain, tx_type) {
            (Some(42_161), 0x64..=0x6a) | (Some(137 | 80_002), 0x7f) => true,
            (_, super::DEPOSIT_TX_TYPE) => !chain.is_some_and(topup_core::route::has_op_deposits),
            _ => false,
        }
    }

    /// Reads a transaction's sender and nonce by hash, pending or included; `None` when the
    /// provider does not know the transaction.
    pub async fn transaction_origin(
        &self,
        hash: B256,
    ) -> Result<Option<(Address, u64)>, ChainError> {
        use alloy::consensus::{Transaction as _, Typed2718 as _};
        use alloy::network::TransactionResponse as _;

        let transaction = self
            .bounded("transaction", self.provider.get_transaction_by_hash(hash))
            .await?;
        transaction
            .map(|transaction| {
                if transaction.tx_hash() != hash || self.is_system_type(transaction.ty()) {
                    return Err(ChainError::Reorganized("transaction origin identity"));
                }
                Ok((transaction.from(), transaction.nonce()))
            })
            .transpose()
    }

    /// Reads a complete numbered/tagged header through the bounded endpoint transport.
    pub async fn price_block(
        &self,
        block: BlockNumberOrTag,
    ) -> Result<(u64, B256, u64), ChainError> {
        let block = self
            .bounded(
                "price block header",
                self.provider.get_block_by_number(block),
            )
            .await?
            .ok_or(ChainError::MissingField("price block"))?;
        Ok((
            block.header.inner.number,
            block.header.hash,
            block.header.inner.timestamp,
        ))
    }

    /// Returns the provider's current `latest` block number, which the head loop polls.
    pub async fn latest_head(&self) -> Result<u64, ChainError> {
        self.bounded("latest head fetch", self.provider.get_block_number())
            .await
    }
}
