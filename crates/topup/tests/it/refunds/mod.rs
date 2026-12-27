//! Merchant refunds (design D5): request, attach the merchant's transaction, verify at finality.

mod admin;
#[cfg(feature = "test-support")]
mod event_driven;
mod limits;
mod requests;
mod sanctions;
mod verification;

use crate::support;
use crate::support::api::{self, Answer, Api, Merchant};
use crate::support::atomic;
use crate::support::routes;
use crate::support::seed::{self, FIXTURE_TREASURY, NewAccount, NewAddress};
use crate::support::server::{Server, rpc_block};
use crate::support::sql;
use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use chrono::{Duration, Utc};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use sqlx::{Connection as _, PgPool};
use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroU32;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use topup::api::{AppState, ClientReadLimiter};
use topup::db::{Account, NewDeposit};
use topup::deposit_addresses::{self, ChainContracts};
use topup::outbox::{DeliveryConfig, DeliveryWorker};
use topup::refunds::{
    DestinationScreener, DestinationScreening, EvmRefundChainReader, RefundChainReader,
    RefundReadError, RefundReceipt, RefundVerificationConfig, RefundVerificationWorker,
    Verification,
};
use topup_adapters::chain::evm::EvmClient;
use topup_core::deposit::{DepositState, RejectReason};
use topup_core::refund::RefundTransfer;
use topup_core::route::RouteFile;
use uuid::Uuid;

/// The chain of the accounts in test mode.
const SEPOLIA: u64 = 11_155_111;

const REFUND_DESTINATION: &str = "0x4444444444444444444444444444444444444444";

const REFUND_TX: &str = "0xdddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

const OTHER_TX: &str = "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

const SANCTIONED: &str = "0x5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a";

/// Model a prior day's real attachment without waiting or bypassing admission.
async fn age_attachment(pool: &PgPool, id: &str) -> Result<()> {
    let id = refund_id(id)?;
    sql::execute_for(
        pool,
        "UPDATE refunds SET paid_at = now() - interval '25 hours' WHERE id = $1",
        id,
    )
    .await?;
    Ok(())
}

/// A merchant account and its calls about refunds.
#[derive(Clone)]
struct Seller {
    pool: PgPool,
    account: Account,
    /// Whether it calls the API, and is paid, in live mode on Ethereum or in test mode on Sepolia.
    livemode: bool,
    api: Merchant,
}

impl Seller {
    /// The account `phala-cloud`, calling an API that serves the route fixture.
    async fn open(pool: &PgPool) -> Result<Self> {
        let api = Api::new(refund_state(pool, vec![routes::pha()]));
        Self::on(&api, pool, "phala-cloud").await
    }

    /// The live account `name`, calling `api`.
    async fn on(api: &Api, pool: &PgPool, name: &str) -> Result<Self> {
        let account = NewAccount::named(name).with_webhook("https://product.test/webhooks");
        let account = seed::create_account(pool, &account).await?;
        Self::in_mode(api, pool, account, true).await
    }

    /// `account` in one mode, paid to [`FIXTURE_TREASURY`] on the mode's chain.
    async fn in_mode(api: &Api, pool: &PgPool, account: Account, livemode: bool) -> Result<Self> {
        let chain_id = if livemode { 1 } else { SEPOLIA };
        seed::initialize_dual_chain(pool, chain_id).await?;
        let key = seed::create_api_key(pool, account.id, livemode).await?;
        seed::set_treasury(pool, account.id, livemode, chain_id, FIXTURE_TREASURY).await?;
        Ok(Self {
            pool: pool.clone(),
            account,
            livemode,
            api: api.merchant(&key),
        })
    }

    /// The same account, calling an API in `state` instead.
    fn through(&self, state: AppState) -> Self {
        Self {
            api: Api::new(state).merchant(&self.api.key),
            ..self.clone()
        }
    }

    fn chain_id(&self) -> u64 {
        if self.livemode { 1 } else { SEPOLIA }
    }

    /// A final deposit of `amount` that was too small or too large to credit, so it can be
    /// refunded.
    async fn rejected_deposit(&self, amount: u64) -> Result<Uuid> {
        let too_small = Some(RejectReason::OutOfBounds);
        self.deposit(amount, DepositState::Rejected, too_small)
            .await
    }

    /// A final deposit of `amount` to a new customer's address.
    async fn deposit(
        &self,
        amount: u64,
        state: DepositState,
        reason: Option<RejectReason>,
    ) -> Result<Uuid> {
        let unique = B256::from(U256::from(Uuid::new_v4().as_u128()));
        let reference = format!("{unique:#x}");
        let customer =
            seed::customer(&self.pool, self.account.id, self.livemode, &reference).await?;
        let address = NewAddress {
            chain_id: self.chain_id(),
            salt: unique,
            address: Address::from_word(unique),
            ..NewAddress::of(customer.id, 0)
        };
        let address = seed::insert_address(&self.pool, &address).await?;
        self.deposit_to(address.id, amount, state, reason).await
    }

    /// [`Self::rejected_deposit`] to an address the account already has.
    async fn rejected_deposit_to(&self, address: Uuid, amount: u64) -> Result<Uuid> {
        let too_small = Some(RejectReason::OutOfBounds);
        self.deposit_to(address, amount, DepositState::Rejected, too_small)
            .await
    }

    async fn deposit_to(
        &self,
        address: Uuid,
        amount: u64,
        state: DepositState,
        reason: Option<RejectReason>,
    ) -> Result<Uuid> {
        let deposit = NewDeposit {
            chain_id: self.chain_id(),
            tx_hash: B256::from(U256::from(Uuid::new_v4().as_u128())),
            block_number: 80,
            block_time: Utc::now() - Duration::hours(2),
            from_address: Address::repeat_byte(0x33),
            amount_atomic: atomic(amount),
            state,
            reason,
            next_attempt_at: Utc::now() + Duration::hours(1),
            ..seed::new_deposit(address, 1)
        };
        seed::insert_deposit(&self.pool, &deposit).await
    }

    /// Asks to refund `amount` of `deposit` to `destination`.
    #[track_caller]
    fn request_refund(
        &self,
        deposit: Uuid,
        destination: &str,
        amount: &str,
    ) -> impl Future<Output = Result<Answer>> + use<> {
        let body = json!({
            "deposit": format!("dep_{}", deposit.simple()),
            "destination_address": destination,
            "amount_atomic": amount,
        });
        self.api.post("/v1/refunds", &body)
    }

    /// Creates a refund to the test destination and returns its `re_` id.
    #[track_caller]
    fn refund(&self, deposit: Uuid, amount: &str) -> impl Future<Output = Result<String>> + use<> {
        let request = self.request_refund(deposit, REFUND_DESTINATION, amount);
        async move {
            let refund = request.await?.ok()?;
            ensure!(refund["status"] == "pending", "{refund}");
            Ok(refund["id"].as_str().context("refund id")?.to_owned())
        }
    }

    /// Tells the API that `transaction_hash` pays the refund `id`.
    #[track_caller]
    fn mark_paid(
        &self,
        id: &str,
        transaction_hash: &str,
    ) -> impl Future<Output = Result<Answer>> + use<> {
        let body = json!({"transaction_hash": transaction_hash});
        self.api.post(&format!("/v1/refunds/{id}/mark_paid"), &body)
    }

    #[track_caller]
    fn cancel(&self, id: &str) -> impl Future<Output = Result<Answer>> + use<> {
        self.api
            .post(&format!("/v1/refunds/{id}/cancel"), &Value::Null)
    }

    #[track_caller]
    fn get(&self, id: &str) -> impl Future<Output = Result<Answer>> + use<> {
        self.api.get(&format!("/v1/refunds/{id}"))
    }
}

/// The API state of these tests: it serves `routes` and screens destinations against
/// [`SANCTIONED`].
fn refund_state(pool: &PgPool, routes: Vec<RouteFile>) -> AppState {
    AppState {
        screening: Arc::new(StaticScreener::Listing),
        ..api::state(pool, api::route_set(routes))
    }
}

fn refund_id(id: &str) -> Result<Uuid> {
    topup::ids::parse(topup::ids::REFUND, id).context("refund id")
}

/// The final receipt of a transaction that pays `amount` from `from` to the test destination in
/// the log `receipt_log_index`.
fn payment(from: Address, amount: u64, receipt_log_index: u64) -> RefundReceipt {
    finalized(vec![transfer(
        from,
        REFUND_DESTINATION,
        amount,
        receipt_log_index,
    )])
}

fn finalized(transfers: Vec<RefundTransfer>) -> RefundReceipt {
    RefundReceipt::Finalized {
        block_number: 90,
        block_hash: B256::repeat_byte(0x09),
        succeeded: true,
        transfers,
    }
}

/// One verification pass in which both providers return `receipt`.
async fn verify(pool: &PgPool, receipt: RefundReceipt) -> Result<Verification> {
    test_worker(pool, vec![receipt.clone()], vec![receipt])
        .check_once()
        .await
}

/// A transfer of the route fixture's token, at `receipt_log_index` in its receipt.
fn transfer(from: Address, to: &str, amount: u64, receipt_log_index: u64) -> RefundTransfer {
    RefundTransfer {
        receipt_log_index,
        token: routes::pha().asset.contract,
        from,
        to: to.parse().expect("an address"),
        amount: U256::from(amount),
    }
}

async fn refund_status(pool: &PgPool, id: Uuid) -> Result<String> {
    Ok(sql::value_for(pool, "SELECT status FROM refunds WHERE id = $1", id).await?)
}

/// One provider answering with a script of receipts, in order, and with a fixed view of the
/// transaction's sender and nonce and of the sender's nonce at `finalized`.
struct ScriptedReader {
    receipts: Mutex<VecDeque<RefundReceipt>>,
    origin: Option<(Address, u64)>,
}

#[async_trait]
impl RefundChainReader for ScriptedReader {
    async fn receipt_block(&self, _: u64, _: B256) -> Result<Option<u64>, RefundReadError> {
        Ok(Some(90))
    }

    async fn receipt(
        &self,
        chain_id: u64,
        tx_hash: B256,
        _checkpoint: u64,
    ) -> Result<RefundReceipt, RefundReadError> {
        assert_eq!(chain_id, 1);
        assert_eq!(tx_hash, B256::from_str(REFUND_TX).expect("valid refund tx"));
        self.receipts
            .lock()
            .map_err(|_| RefundReadError::Rpc("script lock"))?
            .pop_front()
            .ok_or(RefundReadError::Rpc("script exhausted"))
    }

    async fn origin(
        &self,
        _chain_id: u64,
        _tx_hash: B256,
    ) -> Result<Option<(Address, u64)>, RefundReadError> {
        Ok(self.origin)
    }
}

fn test_worker(
    pool: &PgPool,
    primary: Vec<RefundReceipt>,
    secondary: Vec<RefundReceipt>,
) -> TestWorker {
    test_worker_with(pool, primary, secondary, None)
}

/// [`test_worker`] whose providers both return the transaction as sent by `origin`.
fn test_worker_with(
    pool: &PgPool,
    primary: Vec<RefundReceipt>,
    secondary: Vec<RefundReceipt>,
    origin: Option<(Address, u64)>,
) -> TestWorker {
    let reader = |receipts: Vec<RefundReceipt>| ScriptedReader {
        receipts: Mutex::new(receipts.into()),
        origin,
    };
    TestWorker {
        pool: pool.clone(),
        inner: RefundVerificationWorker::new(
            pool.clone(),
            Arc::new(
                topup::routes::RouteSet::new(vec![routes::pha()]).expect("route fixture loads"),
            ),
            reader(primary),
            reader(secondary),
            RefundVerificationConfig {
                poll_interval: StdDuration::ZERO,
                observe_timeout: StdDuration::from_secs(1),
            },
            test_heads(100),
        ),
    }
}

/// Monetary behavior fixtures explicitly make pending rows due between scripted observations.
/// Cadence is exercised separately with the real worker and a controlled clock.
struct TestWorker {
    pool: sqlx::PgPool,
    inner: RefundVerificationWorker<ScriptedReader, ScriptedReader>,
}

impl TestWorker {
    async fn check_once(&self) -> Result<Verification> {
        sql::execute(
            &self.pool,
            "UPDATE refunds SET next_check_at=now(), observed_block=0 WHERE \
            status='pending'",
        )
        .await?;
        Ok(self.inner.check_once().await?)
    }
}

/// Screening that lists [`SANCTIONED`], or that cannot answer.
enum StaticScreener {
    Listing,
    Unavailable,
}

#[async_trait]
impl DestinationScreener for StaticScreener {
    async fn screen(&self, route: &RouteFile, destination: Address) -> DestinationScreening {
        assert_eq!(
            route.chain.chain_id,
            if route.livemode { 1 } else { SEPOLIA }
        );
        match self {
            Self::Unavailable => DestinationScreening::Unavailable,
            Self::Listing if destination == Address::from_str(SANCTIONED).expect("address") => {
                DestinationScreening::Sanctioned
            }
            Self::Listing => DestinationScreening::Clear,
        }
    }
}

fn test_heads(number: u64) -> topup::scanner::FinalizedHeads {
    let heads = topup::scanner::FinalizedHeads::default();
    heads.publish(
        1,
        topup_adapters::chain::evm::FinalizedHead {
            number,
            time: Utc::now(),
        },
    );
    heads
}

/// The account that sends every refund transaction [`refund_rpc`] knows.
const REFUND_SENDER: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";

async fn refund_rpc(Json(request): Json<Value>) -> Json<Value> {
    let id = request["id"].clone();
    let method = request["method"].as_str().unwrap_or_default();
    let unknown = |tx_hash: &str| tx_hash == format!("{:#x}", B256::from(U256::from(7_u64)));
    if method == "eth_getTransactionByHash" {
        let tx_hash = request["params"][0].as_str().unwrap_or_default();
        let mut transaction = json!({
            "hash": tx_hash,
            "nonce": "0x5",
            "blockHash": format!("{:#x}", B256::from(U256::from(900_u64))),
            "blockNumber": "0x5a",
            "transactionIndex": "0x0",
            "from": REFUND_SENDER,
            "to": "0x6c5ba91642f10282b576d91922ae6448c9d52f4e",
            "value": "0x0",
            "gas": "0x0",
            "maxFeePerGas": "0x0",
            "maxPriorityFeePerGas": "0x0",
            "gasPrice": "0x0",
            "input": "0x",
            "chainId": "0x1",
            "type": "0x2",
            "accessList": [],
            "v": "0x0",
            "yParity": "0x0",
            "r": "0x1",
            "s": "0x1",
        });
        if tx_hash == format!("{:#x}", B256::from(U256::from(6_u64))) {
            transaction["hash"] = json!(OTHER_TX);
        }
        let result = if unknown(tx_hash) {
            Value::Null
        } else {
            transaction
        };
        return Json(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }
    if method == "eth_getTransactionCount" {
        return Json(json!({"jsonrpc": "2.0", "id": id, "result": "0x6"}));
    }
    if method == "eth_getTransactionReceipt" {
        let tx_hash = request["params"][0].as_str().unwrap_or_default();
        let receipt = if unknown(tx_hash) {
            Value::Null
        } else {
            refund_receipt(tx_hash)
        };
        return Json(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": receipt,
        }));
    }
    let mut block = rpc_block(100, 0);
    if request["params"][0] == "0x5a" {
        block["number"] = json!("0x5a");
        block["hash"] = json!(format!("{:#x}", B256::from(U256::from(900_u64))));
    }
    Json(json!({"jsonrpc":"2.0","id":id,"result":block}))
}

fn refund_receipt(tx_hash: &str) -> Value {
    let scenario = (1_u64..=5)
        .find(|value| tx_hash == format!("{:#x}", B256::from(U256::from(*value))))
        .unwrap_or_default();
    let asset = if scenario == 1 {
        "0x7777777777777777777777777777777777777777"
    } else {
        "0x6c5ba91642f10282b576d91922ae6448c9d52f4e"
    };
    let from = if scenario == 2 {
        "0x3333333333333333333333333333333333333333"
    } else {
        "0x0000000000000000000000000000000000007ea5"
    };
    let to = if scenario == 3 {
        "0x5555555555555555555555555555555555555555"
    } else {
        REFUND_DESTINATION
    };
    let block_number = if scenario == 4 { "0x65" } else { "0x5a" };
    let status = if scenario == 5 { "0x0" } else { "0x1" };
    json!({
        "transactionHash": tx_hash,
        "transactionIndex": "0x0",
        "blockHash": format!("{:#x}", B256::from(U256::from(900_u64))),
        "blockNumber": block_number,
        "from": from,
        "to": to,
        "cumulativeGasUsed": "0x5208",
        "gasUsed": "0x5208",
        "contractAddress": null,
        "logs": [{
            "address": asset,
            "topics": [
                "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef",
                address_topic(from),
                address_topic(to)
            ],
            "data": format!("0x{:064x}", 100_u64),
            "blockNumber": block_number,
            "transactionHash": tx_hash,
            "transactionIndex": "0x0",
            "blockHash": format!("{:#x}", B256::from(U256::from(900_u64))),
            "logIndex": "0x7",
            "removed": false
        }],
        "logsBloom": format!("0x{}", "00".repeat(256)),
        "status": status,
        "type": "0x2",
        "effectiveGasPrice": "0x1"
    })
}

fn address_topic(address: &str) -> String {
    format!("0x{:0>64}", address.trim_start_matches("0x"))
}
