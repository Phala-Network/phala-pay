//! Restore mode (docs/architecture.md §14, docs/design/multi-tenant.md §13) on PostgreSQL: a
//! restore freezes merchant requests and the crediting tasks; the operator re-applies lost
//! security changes, re-issues lost deposit addresses identically, imports the signed
//! deliveries of events so none is sent again with another body and each delivered credit stands,
//! and unfreezes once the chains are rescanned, audited.

mod addresses;
mod freeze;
mod outcomes;
mod reversals;
mod settings;
mod treasuries;

use crate::support;
use crate::support::TestDatabase;
use crate::support::api::{self, ADMIN_KID, Answer, Api, Merchant};
use crate::support::fakes::{self, FixedPrice, Sanctions};
use crate::support::routes;
use crate::support::seed::{self, NewAccount};
use crate::support::server::Server;
use crate::support::sql;
use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use axum::Router;
use axum::http::{Method, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeDelta, Utc};
use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use std::str::FromStr as _;
use std::sync::Arc;
use topup::api::{
    AppState, AttestationError, AttestationFuture, AttestationRequest, Attestor, WebhookKeysFuture,
};
use topup::db::{self, NewDeposit};
use topup::deposit_addresses;
use topup::deposit_addresses::REISSUE_VERSIONS_AHEAD;
use topup::finality::FinalityWatch;
use topup::pump::{Pump, PumpConfig, RunOnceResult, StepSet};
use topup::restore_mode;
use topup::scanner::{chain_routes, coverage_once};
use topup::steps::confirm::ConfirmStep;
use topup_adapters::attestation::AttestedWebhookKey;
use topup_adapters::chain::evm::{
    ChainError, ChainReader, FactoryLog, FinalizedHead, ReceiptLookup, TransferLog,
};
use topup_adapters::pricing::{Observation, PriceSource};
use topup_core::Ed25519PublicKey;
use topup_core::address::{deposit_address_salt, forwarder_address};
use topup_core::deposit::DepositState;
use topup_core::identity::{credited_event_id, deposit_id, event_id};
use topup_core::money::{AtomicAmount, PRICE_SCALE, ScaledPrice};
use topup_core::route::{ChainHeads, Confirmations, RouteFile};
use topup_core::valuation::{SourceId, UnixSeconds};
use uuid::Uuid;

/// The key the harness issues and checks client secrets with.
const CLIENT_SECRET_KEY: [u8; 32] = [92; 32];

struct Harness {
    api: Api,
    /// The API of a restore-check instance, on the same database.
    read_only: Api,
    pool: PgPool,
    owner: PgPool,
    route: RouteFile,
    account: db::Account,
    merchant: Merchant,
    /// Issues client secrets with the key the API checks them with.
    client_reads: Arc<topup::api::ClientReadLimiter>,
    /// What treasury and refund screening answers; `Unavailable` unless a test sets it.
    screening: Arc<SwitchScreener>,
}

/// Screening whose answer a test sets.
#[derive(Default)]
struct SwitchScreener(std::sync::Mutex<Option<bool>>);

impl SwitchScreener {
    /// `Some(true)`: sanctioned; `Some(false)`: clear; `None`: unavailable.
    fn answer(&self, sanctioned: Option<bool>) {
        *self.0.lock().expect("screener lock") = sanctioned;
    }
}

#[async_trait]
impl topup::refunds::DestinationScreener for SwitchScreener {
    async fn screen(
        &self,
        _route: &RouteFile,
        _destination: Address,
    ) -> topup::refunds::DestinationScreening {
        match *self.0.lock().expect("screener lock") {
            Some(true) => topup::refunds::DestinationScreening::Sanctioned,
            Some(false) => topup::refunds::DestinationScreening::Clear,
            None => topup::refunds::DestinationScreening::Unavailable,
        }
    }
}

impl Harness {
    async fn new(database: &TestDatabase) -> Result<Self> {
        let pool = database.app_pool.clone();
        seed::initialize_dual_chain(&pool, 1).await?;
        let client_reads = Arc::new(topup::api::ClientReadLimiter::new(
            topup::client_secret::ClientSecretKey::new(topup_core::SecretKey32::new(
                CLIENT_SECRET_KEY,
            )),
            8,
        ));
        let route = routes::pha();
        let screening = Arc::new(SwitchScreener::default());
        let state = AppState {
            attestor: Arc::new(KeyAttestor),
            client_reads: Arc::clone(&client_reads),
            screening: Arc::clone(&screening) as Arc<dyn topup::refunds::DestinationScreener>,
            ..api::state(&pool, api::route_set(vec![route.clone()]))
        };
        let account = seed::create_account(
            &pool,
            &NewAccount::named("merchant").with_webhook("https://merchant.example/webhooks"),
        )
        .await?;
        let key = seed::create_api_key(&pool, account.id, true).await?;
        seed::set_treasury(&pool, account.id, true, 1, seed::FIXTURE_TREASURY).await?;
        seed::accept_routes(&pool, account.id, true, &[&route]).await?;
        // Set long before anything the tests issue over it.
        sql::execute_for(
            &database.owner_pool,
            "UPDATE treasuries SET applied_at = now() - interval '1 day' WHERE account_id = $1",
            account.id,
        )
        .await?;
        // The service's heartbeat: the restore point of the backups the tests restore.
        sql::execute(&pool, "INSERT INTO heartbeat DEFAULT VALUES").await?;
        let api = Api::new(state.clone());
        Ok(Self {
            merchant: api.merchant(&key),
            read_only: api.beside(topup::api::read_only_router(state, None)),
            api,
            pool,
            owner: database.owner_pool.clone(),
            route,
            account,
            client_reads,
            screening,
        })
    }

    /// Records a restore as `restore-check` does after a restore on boot.
    async fn restore(&self) -> Result<restore_mode::Restore> {
        let restore = restore_mode::freeze_after_restore(&self.owner).await?;
        // These business-reconciliation fixtures start after acceptance checks succeeded.
        restore_mode::record_validation(&self.owner, &restore, "ok", &[]).await?;
        Ok(restore)
    }

    /// Sets the chain's cursor as the finalized scanner commits it.
    async fn scan_to(&self, block: i64, block_time: chrono::DateTime<Utc>) -> Result<()> {
        sqlx::query(
            "INSERT INTO cursors (chain_id, scanned_block, scanned_block_time) VALUES (1, $1, $2) \
             ON CONFLICT (chain_id) DO UPDATE \
             SET scanned_block = EXCLUDED.scanned_block, \
                 scanned_block_time = EXCLUDED.scanned_block_time",
        )
        .bind(block)
        .bind(block_time)
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "UPDATE chain_coverage SET through_block=$1,through_time=$2,updated_at=now() \
            WHERE chain_id=1",
        )
        .bind(block)
        .bind(block_time)
        .execute(&self.pool)
        .await?;
        sqlx::query("UPDATE chain_checkpoints SET block_number=$1,block_time=$2 WHERE chain_id=1")
            .bind(block)
            .bind(block_time)
            .execute(&self.pool)
            .await?;
        sql::execute_for(
            &self.pool,
            "UPDATE addresses SET dual_covered_through=$1 WHERE chain_id=1",
            block,
        )
        .await?;
        Ok(())
    }

    fn account_id(&self) -> &str {
        &self.account.public_id
    }

    /// The delivery of `event` signed with the account's live webhook key.
    fn delivered(&self, event: &Value) -> Value {
        delivery(event, &webhook_key(self.account_id(), true, 1))
    }

    /// Imports webhook `deliveries` the merchant received.
    #[track_caller]
    fn import_events(&self, deliveries: &Value) -> impl Future<Output = Result<Answer>> + use<> {
        self.api.admin_post(
            "/v1/admin/restore/events",
            &json!({"deliveries": deliveries, "reason": "the merchant's webhook log"}),
        )
    }

    /// Lifts the freeze once the chain is rescanned past it with every address backfilled.
    async fn unfreeze(&self, restore: &restore_mode::Restore) -> Result<()> {
        self.scan_to(1_000, restore.detected_at + TimeDelta::seconds(1))
            .await?;
        sql::execute(&self.pool, "UPDATE addresses SET backfilled = true").await?;
        self.api
            .admin_post("/v1/admin/restore/unfreeze", &checklist("reconciled"))
            .await?
            .ok()?;
        Ok(())
    }

    /// The operator asks to lift the freeze with the reconciliation `checklist`.
    #[track_caller]
    fn ask_unfreeze(&self, checklist: &Value) -> impl Future<Output = Result<Answer>> + use<> {
        self.api.admin_post("/v1/admin/restore/unfreeze", checklist)
    }

    /// The customer's deposit address of `version`, as the merchant recomputes it.
    fn derived_address(&self, customer: &str, version: u64) -> Address {
        let contracts = &self.route.chain.contracts;
        forwarder_address(
            contracts.forwarder_factory,
            contracts.implementation,
            seed::FIXTURE_TREASURY,
            deposit_address_salt(&self.account.public_id, true, customer, version),
        )
    }
}

/// The service's webhook keys in these tests: one per account, mode, and version, from its
/// dstack path.
fn webhook_key(account: &str, livemode: bool, version: u32) -> SigningKey {
    let id = topup_core::WebhookKeyId::new(account, livemode, version).expect("an acct_ id");
    key_at(&id)
}

fn key_at(id: &topup_core::WebhookKeyId) -> SigningKey {
    SigningKey::from_bytes(&Sha256::digest(id.domain().as_bytes()).into())
}

/// Signs deliveries with [`webhook_key`]s, as the service signs them with dstack's.
struct KeySigner;

impl topup_core::Signer for KeySigner {
    async fn sign_webhook(
        &self,
        key: &topup_core::WebhookKeyId,
        payload: &[u8],
    ) -> Result<topup_core::Ed25519Signature, topup_core::SignerError> {
        Ok(topup_core::Ed25519Signature(
            key_at(key).sign(payload).to_bytes(),
        ))
    }

    async fn webhook_public_key(
        &self,
        key: &topup_core::WebhookKeyId,
    ) -> Result<Ed25519PublicKey, topup_core::SignerError> {
        Ok(Ed25519PublicKey(key_at(key).verifying_key().to_bytes()))
    }
}

/// A merchant's webhook receiver that records each delivery as it got it: the Standard Webhooks
/// headers and the raw body.
struct Receiver {
    deliveries: Arc<std::sync::Mutex<Vec<Value>>>,
    server: Server,
}

impl Receiver {
    async fn start() -> Result<Self> {
        let deliveries = Arc::<std::sync::Mutex<Vec<Value>>>::default();
        let received = deliveries.clone();
        let record = move |headers: axum::http::HeaderMap, body: axum::body::Bytes| async move {
            let header = |name: &str| {
                let value = headers.get(name).and_then(|value| value.to_str().ok());
                value.unwrap_or_default().to_owned()
            };
            received.lock().expect("receiver lock").push(json!({
                "webhook_id": header("webhook-id"),
                "webhook_timestamp": header("webhook-timestamp"),
                "webhook_signature": header("webhook-signature"),
                "body": String::from_utf8_lossy(&body),
            }));
            StatusCode::NO_CONTENT
        };
        let api = Router::new().route("/webhooks", axum::routing::post(record));
        let server = Server::start(api).await?;
        Ok(Self { deliveries, server })
    }

    fn deliveries(&self) -> Vec<Value> {
        self.deliveries.lock().expect("receiver lock").clone()
    }
}

/// Derives [`webhook_key`]s as dstack derives the service's; it attests nothing.
struct KeyAttestor;

impl Attestor for KeyAttestor {
    fn attest<'a>(&'a self, request: AttestationRequest<'a>) -> AttestationFuture<'a> {
        Box::pin(async move {
            let webhook_keys = self
                .webhook_keys(request.account, request.livemode, request.versions)
                .await?;
            let report_data = topup_adapters::attestation::report_data(
                request.nonce,
                request.account,
                request.livemode,
                &webhook_keys,
            )
            .ok_or(AttestationError::Unavailable)?;
            Ok(topup::api::AttestationEvidence {
                webhook_keys,
                report_data,
                quote: vec![0x7d],
            })
        })
    }

    fn webhook_keys<'a>(
        &'a self,
        account: &'a str,
        livemode: bool,
        versions: &'a [u32],
    ) -> WebhookKeysFuture<'a> {
        Box::pin(async move {
            Ok(versions
                .iter()
                .map(|&version| AttestedWebhookKey {
                    version,
                    public_key: Ed25519PublicKey(
                        webhook_key(account, livemode, version)
                            .verifying_key()
                            .to_bytes(),
                    ),
                })
                .collect())
        })
    }
}

/// The delivery of `event` as the merchant's receiver recorded it, signed with `key`.
fn delivery(event: &Value, key: &SigningKey) -> Value {
    let id = event["id"].as_str().unwrap_or_default().to_owned();
    let body = event.to_string();
    let timestamp = "1790000005";
    let signature = key.sign(format!("{id}.{timestamp}.{body}").as_bytes());
    json!({
        "webhook_id": id,
        "webhook_timestamp": timestamp,
        "webhook_signature": format!("v1a,{}", STANDARD.encode(signature.to_bytes())),
        "body": body,
    })
}

/// A detected deposit of `amount_atomic` to `address_id`, as the rescan records it.
async fn record_deposit(
    harness: &Harness,
    tx_hash: B256,
    address_id: Uuid,
    amount_atomic: U256,
) -> Result<Uuid> {
    seed::insert_deposit(
        &harness.pool,
        &new_deposit(tx_hash, address_id, amount_atomic),
    )
    .await?;
    Ok(deposit_id(1, tx_hash, 0))
}

/// `units` whole tokens of 18 decimals.
fn tokens(units: u64) -> U256 {
    U256::from(units) * U256::from(10_u64).pow(U256::from(18))
}

/// The transfer of `amount_atomic` to `address_id` in `tx_hash`, as a recorder reads it.
fn new_deposit(tx_hash: B256, address_id: Uuid, amount_atomic: U256) -> NewDeposit {
    NewDeposit {
        tx_hash,
        block_number: 120,
        amount_atomic: AtomicAmount::new(amount_atomic),
        is_final: false,
        ..seed::new_deposit(address_id, 1)
    }
}

/// A deposit's payment settings binding: its revision, or the restore whose hold it waits on.
async fn binding(harness: &Harness, deposit: Uuid) -> Result<(Option<Uuid>, Option<Uuid>)> {
    Ok(sql::row_for(
        &harness.pool,
        "SELECT settings_revision_id, settings_hold_id FROM deposits WHERE id = $1",
        deposit,
    )
    .await?)
}

/// The revision id of a payment settings object.
fn revision_of(object: &Value) -> Result<Uuid> {
    topup::ids::parse("psrev_", object["revision"].as_str().context("revision")?)
        .context("a psrev_ id")
}

/// Runs the confirm step once on the recorded deposit, the chain showing its transfer to
/// `recipient` and spot at `spot` scaled dollars.
/// The merchant reconfirms its payment settings after the unfreeze, as `POST /v1/payment_settings`
/// does: the restore held them, and deposits recorded meanwhile wait for it.
async fn reconfirm(harness: &Harness) -> Result<()> {
    seed::accept_routes(&harness.pool, harness.account.id, true, &[&harness.route]).await?;
    Ok(())
}

async fn confirm(harness: &Harness, deposit: Uuid, recipient: Address, spot: u64) -> Result<()> {
    let step = confirm_step(harness, deposit, recipient, spot).await?;
    run_pump(
        harness,
        deposit,
        StepSet::new(Box::new(step), Box::new(Unreached)),
    )
    .await
}

/// The confirm step, the chain showing the recorded deposit's transfer to `recipient` and spot at
/// `spot` scaled dollars.
async fn confirm_step(
    harness: &Harness,
    deposit: Uuid,
    recipient: Address,
    spot: u64,
) -> Result<ConfirmStep> {
    let recorded = seed::deposit(&harness.pool, deposit).await?;
    let chain = FinalChain(TransferLog {
        tx_hash: recorded.tx_hash,
        receipt_log_index: recorded.receipt_log_index,
        log_index: recorded.log_index,
        block_number: recorded.block_number,
        block_hash: recorded.block_hash,
        block_time: recorded.block_time,
        tx_from: recorded.tx_from.unwrap_or(Address::repeat_byte(0x74)),
        tx_nonce: recorded.tx_nonce.unwrap_or(0),
        token: recorded.asset_contract,
        from: recorded.from_address,
        to: recipient,
        amount: recorded.amount_atomic,
    });
    let price = |source: &str, value| {
        Arc::new(FixedPrice(Observation {
            source: SourceId::new(source),
            price: ScaledPrice::new(value, PRICE_SCALE).expect("test price"),
            observed_at: UnixSeconds::new(
                u64::try_from(Utc::now().timestamp()).expect("current time"),
            ),
        })) as Arc<dyn PriceSource>
    };
    // This fixture proves terminal restore evidence, rather than a provisional head.
    let mut terminal_route = harness.route.clone();
    terminal_route.chain.confirmations = Confirmations::Finalized;
    Ok(ConfirmStep::single(
        harness.pool.clone(),
        terminal_route,
        chain.clone(),
        chain,
        price("primary", spot),
        Some(price("check", spot)),
        Some(price("fx", 100_000_000)),
    ))
}

/// Runs one step of the pump on `deposit`, whose events render over the harness's route.
async fn run_pump(harness: &Harness, deposit: Uuid, steps: StepSet) -> Result<()> {
    let pump = Pump::new(
        harness.pool.clone(),
        Arc::new(
            topup::routes::RouteSet::new(vec![harness.route.clone()])
                .map_err(anyhow::Error::msg)?,
        ),
        Arc::new(steps),
        PumpConfig::default(),
    )?;
    // Another due deposit may be claimed first; the held steps park it.
    for _ in 0..3 {
        if pump.run_once().await?
            == (RunOnceResult::Applied {
                deposit_id: deposit,
            })
        {
            return Ok(());
        }
    }
    anyhow::bail!("the pump did not run a step on {deposit}")
}

/// A chain final past every block, holding one transfer.
#[derive(Clone)]
struct FinalChain(TransferLog);

impl ChainReader for FinalChain {
    async fn confirmation_probe(
        &self,
        _confirmations: Confirmations,
    ) -> Result<(FinalizedHead, B256), ChainError> {
        Ok((
            FinalizedHead {
                number: 1_000_000,
                time: DateTime::UNIX_EPOCH,
            },
            B256::ZERO,
        ))
    }

    async fn factory_logs(
        &self,
        _factory: Address,
        _forwarders: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<FactoryLog>, ChainError> {
        Ok(Vec::new())
    }

    async fn finalized_head(&self) -> Result<FinalizedHead, ChainError> {
        Ok(FinalizedHead {
            number: u64::MAX,
            time: DateTime::UNIX_EPOCH,
        })
    }

    async fn transfer_logs_to(
        &self,
        _addresses: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<TransferLog>, ChainError> {
        Ok(vec![self.0.clone()])
    }

    async fn confirmation_heads(
        &self,
        _confirmations: Confirmations,
    ) -> Result<ChainHeads, ChainError> {
        Ok(ChainHeads {
            latest: Some(u64::MAX),
            safe: Some(u64::MAX),
            finalized: u64::MAX,
        })
    }

    async fn receipt_transfer(
        &self,
        _tx_hash: B256,
        _receipt_log_index: u64,
    ) -> Result<ReceiptLookup, ChainError> {
        Ok(ReceiptLookup::Included {
            block_number: self.0.block_number,
            block_hash: self.0.block_hash,
            block_time: self.0.block_time,
            status: true,
            tx_from: self.0.tx_from,
            tx_nonce: self.0.tx_nonce,
            transfer: Some(Box::new(self.0.clone())),
        })
    }

    async fn nonce_at(&self, _account: Address, _block: u64) -> Result<u64, ChainError> {
        Ok(1)
    }
}

/// The steps after confirmation hold a confirmed deposit, so only the confirm step runs.
struct Unreached;

#[async_trait]
impl topup::pump::Step for Unreached {
    async fn run(&self, _deposit: &db::Deposit) -> topup::pump::StepResult {
        topup::pump::StepResult::new(
            topup_core::deposit::StepOutcome::Wait {
                reason: topup_core::deposit::WaitReason::Paused,
            },
            json!({"stage": "held by the test"}),
        )
    }
}

/// The stored valuation of a deposit: state, price source, price, credit.
async fn valuation(harness: &Harness, deposit: Uuid) -> Result<(String, String, String, String)> {
    Ok(sql::row_for(
        &harness.pool,
        "SELECT state, price_source, price_scaled::text, credit_minor::text \
         FROM deposits WHERE id = $1",
        deposit,
    )
    .await?)
}

fn checklist(reason: &str) -> Value {
    json!({
        "reason": reason,
        "security_changes_reapplied": true,
        "deposit_addresses_reissued": true,
        "delivered_events_imported": true,
    })
}

/// A transaction of the router in the reorganization tests, which pays from a contract.
const ROUTER_TX: B256 = B256::repeat_byte(0x0a);

/// Both providers of chain 1 in the reorganization tests: one canonical chain holding at most
/// the router's transfer (tests/reorged_transfer.rs).
#[derive(Clone, Default)]
struct ScriptedChain(Arc<std::sync::Mutex<ScriptedState>>);

#[derive(Default)]
struct ScriptedState {
    head: u64,
    finalized: u64,
    transfer: Option<TransferLog>,
    receipt: Option<TransferLog>,
    time: DateTime<Utc>,
}

impl ScriptedChain {
    fn set(&self, head: u64, finalized: u64, transfer: Option<TransferLog>) {
        *self.0.lock().expect("chain state") = ScriptedState {
            head,
            finalized,
            receipt: transfer.clone(),
            transfer,
            time: Utc::now(),
        };
    }

    fn state<T>(&self, read: impl FnOnce(&ScriptedState) -> T) -> T {
        read(&self.0.lock().expect("chain state"))
    }
}

impl ChainReader for ScriptedChain {
    async fn header(&self, number: u64) -> Result<(B256, DateTime<Utc>), ChainError> {
        Ok(self.state(|state| match &state.transfer {
            Some(log) if log.block_number == number => (log.block_hash, log.block_time),
            _ => (B256::ZERO, state.time),
        }))
    }

    async fn factory_logs(
        &self,
        _factory: Address,
        _forwarders: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<FactoryLog>, ChainError> {
        Ok(Vec::new())
    }

    async fn finalized_head(&self) -> Result<FinalizedHead, ChainError> {
        Ok(FinalizedHead {
            number: self.state(|state| state.finalized),
            time: self.state(|state| state.time),
        })
    }

    async fn transfer_logs_to(
        &self,
        addresses: &[Address],
        from_block: u64,
        to_block: u64,
    ) -> Result<Vec<TransferLog>, ChainError> {
        Ok(self.state(|state| {
            state
                .transfer
                .iter()
                .filter(|log| {
                    addresses.contains(&log.to)
                        && (from_block..=to_block).contains(&log.block_number)
                })
                .cloned()
                .collect()
        }))
    }

    async fn confirmation_heads(
        &self,
        _confirmations: Confirmations,
    ) -> Result<ChainHeads, ChainError> {
        Ok(self.state(|state| ChainHeads {
            latest: Some(state.head),
            safe: None,
            finalized: state.finalized,
        }))
    }

    async fn receipt_transfer(
        &self,
        tx_hash: B256,
        receipt_log_index: u64,
    ) -> Result<ReceiptLookup, ChainError> {
        Ok(self.state(|state| match &state.receipt {
            Some(log) if log.tx_hash == tx_hash => ReceiptLookup::Included {
                block_number: log.block_number,
                block_hash: log.block_hash,
                block_time: log.block_time,
                status: true,
                tx_from: log.tx_from,
                tx_nonce: log.tx_nonce,
                transfer: state
                    .transfer
                    .as_ref()
                    .filter(|transfer| transfer.receipt_log_index == receipt_log_index)
                    .map(|transfer| Box::new(transfer.clone())),
            },
            _ => ReceiptLookup::Missing,
        }))
    }

    async fn nonce_at(&self, _account: Address, _block: u64) -> Result<u64, ChainError> {
        panic!("finality never searches sender nonces")
    }
}

/// The router's transfer of `amount` whole tokens of `token` to `to`, in `block_number`.
fn router_transfer(
    token: Address,
    to: Address,
    block_number: u64,
    block_byte: u8,
    amount: u64,
) -> TransferLog {
    TransferLog {
        tx_hash: ROUTER_TX,
        receipt_log_index: 0,
        log_index: 3,
        block_number,
        block_hash: B256::repeat_byte(block_byte),
        // Match PostgreSQL's persisted timestamp precision in this scripted chain.
        block_time: DateTime::from_timestamp_micros(Utc::now().timestamp_micros())
            .expect("fixture timestamp"),
        tx_from: Address::repeat_byte(0x77),
        tx_nonce: 7,
        token,
        from: Address::repeat_byte(0x66),
        to,
        amount: AtomicAmount::new(U256::from(amount) * U256::from(10_u64).pow(U256::from(18))),
    }
}

/// The service's pipeline on a [`ScriptedChain`], crediting at depth 2 as fast credit does, so a
/// credited deposit can still be reversed.
struct Pipeline {
    pool: PgPool,
    chain: ScriptedChain,
    routes: Arc<topup::routes::RouteSet>,
    pump: Pump,
    watch: FinalityWatch,
}

impl Pipeline {
    async fn watch_once(&self, harness: &Harness) -> Result<topup::finality::WatchStats> {
        let head = self.chain.finalized_head().await?;
        db::chain_reads::advance_checkpoint(
            &harness.pool,
            1,
            db::chain_reads::Boundary {
                number: head.number,
                hash: B256::ZERO,
                time: head.time,
            },
        )
        .await?;
        let clock: DateTime<Utc> = sql::value(
            &harness.pool,
            "SELECT GREATEST(now(),COALESCE(max(finality_check_at),now())) FROM deposits \
                WHERE deposit_finality_pending(deposits)",
        )
        .await?;
        Ok(self.watch.watch_once_at(1, clock).await?)
    }

    fn new(harness: &Harness) -> Result<Self> {
        let mut route = harness.route.clone();
        route.chain.confirmations = Confirmations::Depth(2);
        let routes = Arc::new(
            topup::routes::RouteSet::new(vec![route.clone()]).map_err(anyhow::Error::msg)?,
        );
        let chain = ScriptedChain::default();
        let price = |source: &str, value| {
            Arc::new(FixedPrice(Observation {
                source: SourceId::new(source),
                price: ScaledPrice::new(value, PRICE_SCALE).expect("test price"),
                observed_at: UnixSeconds::new(
                    u64::try_from(Utc::now().timestamp()).expect("current time"),
                ),
            })) as Arc<dyn PriceSource>
        };
        let confirm = ConfirmStep::single(
            harness.pool.clone(),
            route.clone(),
            chain.clone(),
            chain.clone(),
            price("primary", 25_000_000),
            Some(price("check", 25_000_000)),
            Some(price("fx", 100_000_000)),
        );
        let screen = topup::steps::screen::ScreenStep::new(
            harness.pool.clone(),
            [topup::steps::screen::ScreenRoute::new(
                route.clone(),
                Arc::new(Sanctions(topup_core::screening::SanctionsVerdict::Clear)),
            )],
        )?;
        let pump = Pump::new(
            harness.pool.clone(),
            Arc::clone(&routes),
            Arc::new(StepSet::new(Box::new(confirm), Box::new(screen))),
            PumpConfig::default(),
        )?;
        let watch = FinalityWatch::single(
            harness.pool.clone(),
            Arc::clone(&routes),
            1,
            chain.clone(),
            chain.clone(),
        )
        .with_pump(Arc::new(pump.clone()));
        Ok(Self {
            pool: harness.pool.clone(),
            chain,
            routes,
            pump,
            watch,
        })
    }

    /// The per-block scan's record of `transfer` to the address row `address_id`, at the route's
    /// confirmation.
    async fn fast_scan(
        &self,
        harness: &Harness,
        transfer: &TransferLog,
        address_id: Uuid,
    ) -> Result<()> {
        let routed = transfer.token == harness.route.asset.contract;
        let deposit = NewDeposit {
            route: routed.then(|| harness.route.route.clone()),
            route_version: routed.then_some(harness.route.version),
            state: if routed {
                DepositState::Detected
            } else {
                DepositState::Rejected
            },
            reason: (!routed).then_some(topup_core::deposit::RejectReason::UnsupportedAsset),
            ..seed::scanned_deposit(address_id, &transfer)
        };
        let committed =
            db::commit_confirmed_scan(&harness.pool, 1, &[deposit], transfer.block_number).await?;
        ensure!(committed.inserted == 1);
        Ok(())
    }

    /// The finalized scanner's pass, as the rescan after a restore runs it; returns the deposits it
    /// recorded.
    async fn finalized_scan(&self, harness: &Harness) -> Result<u64> {
        topup::checkpoint::advance(&harness.pool, 1, &self.chain, &self.chain).await?;
        let routes = chain_routes(&self.routes)
            .into_iter()
            .next()
            .context("the chain's routes")?;
        Ok(
            coverage_once(&harness.pool, &self.chain, &self.chain, &routes)
                .await?
                .inserted,
        )
    }

    /// Runs the pump until nothing is due.
    async fn settle(&self) -> Result<()> {
        for _ in 0..10 {
            let clock: DateTime<Utc> = sql::value(
                &self.pool,
                "SELECT GREATEST(now(),COALESCE(max(next_attempt_at),now())) FROM deposits",
            )
            .await?;
            if self.pump.run_once_at(clock).await? == RunOnceResult::Idle {
                return Ok(());
            }
        }
        anyhow::bail!("the pump did not settle")
    }
}

impl Harness {
    /// Points the account's endpoint at a receiver that records each delivery as it got it.
    async fn receiver(&self) -> Result<Receiver> {
        let receiver = Receiver::start().await?;
        sqlx::query("UPDATE webhook_endpoints SET url = $2 WHERE account_id = $1")
            .bind(self.account.id)
            .bind(format!("{}/webhooks", receiver.server.url))
            .execute(&self.owner)
            .await?;
        Ok(receiver)
    }

    /// Delivers every due event, signed as the service signs them.
    async fn deliver(&self) -> Result<()> {
        let worker = topup::outbox::DeliveryWorker::new(
            self.pool.clone(),
            Arc::new(KeySigner),
            true,
            topup::outbox::DeliveryConfig {
                proxy: None,
                ..topup::outbox::DeliveryConfig::default()
            },
        )?;
        while worker.run_once().await? > 0 {}
        Ok(())
    }

    /// The customer's deposit address, created through the API: its forwarder on chain 1 and
    /// that forwarder's address row.
    async fn deposit_address(&self, customer: &str) -> Result<(Address, Uuid)> {
        let created = self
            .merchant
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": customer}),
            )
            .await?
            .ok()?;
        let forwarder = Address::from_str(created["address"].as_str().context("address")?)?;
        let address_id = sql::value_for(
            &self.pool,
            "SELECT id FROM addresses WHERE address = $1 AND chain_id = 1",
            format!("{forwarder:#x}"),
        )
        .await?;
        Ok((forwarder, address_id))
    }

    /// Removes `deposits`, recorded after the restore point, and everything recorded with them,
    /// as a restore from a backup taken before them does.
    async fn forget_deposits(&self, deposits: &[Uuid]) -> Result<()> {
        let mut transaction = self.owner.begin().await?;
        // The ledger's append-only triggers guard the service, not the backup's contents.
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *transaction)
            .await?;
        for statement in [
            "DELETE FROM webhook_deliveries WHERE event_id IN \
             (SELECT id FROM events WHERE object_id = ANY($1))",
            "DELETE FROM events WHERE object_id = ANY($1)",
            "DELETE FROM transitions WHERE deposit_id = ANY($1)",
            "DELETE FROM deposits WHERE id = ANY($1) AND replaces IS NOT NULL",
            "DELETE FROM deposits WHERE id = ANY($1)",
        ] {
            sqlx::query(statement)
                .bind(deposits)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(())
    }
}

/// The delivery the receiver recorded of the `event_type` event about `object`.
fn received(receiver: &Receiver, event_type: &str, object: &str) -> Result<Value> {
    receiver
        .deliveries()
        .into_iter()
        .find(|delivery| {
            serde_json::from_str::<Value>(delivery["body"].as_str().unwrap_or_default()).is_ok_and(
                |body| body["type"] == event_type && body["data"]["object"]["id"] == object,
            )
        })
        .with_context(|| format!("the receiver recorded {event_type} of {object}"))
}

/// The body of a recorded delivery.
fn delivered_body(delivery: &Value) -> Result<Value> {
    Ok(serde_json::from_str(
        delivery["body"].as_str().context("body")?,
    )?)
}

/// Credits the recorded `deposit` through the confirm and screen steps, the chain showing its
/// transfer to `recipient` and spot at `spot` scaled dollars.
async fn credit(harness: &Harness, deposit: Uuid, recipient: Address, spot: u64) -> Result<()> {
    for _ in ["confirm", "screen and credit"] {
        let confirm = confirm_step(harness, deposit, recipient, spot).await?;
        let screen = topup::steps::screen::ScreenStep::new(
            harness.pool.clone(),
            [topup::steps::screen::ScreenRoute::new(
                harness.route.clone(),
                Arc::new(Sanctions(topup_core::screening::SanctionsVerdict::Clear)),
            )],
        )?;
        run_pump(
            harness,
            deposit,
            StepSet::new(Box::new(confirm), Box::new(screen)),
        )
        .await?;
    }
    ensure!(valuation(harness, deposit).await?.0 == "credited");
    Ok(())
}

/// A deposit's state and rejection reason.
async fn outcome(harness: &Harness, deposit: Uuid) -> Result<(String, Option<String>)> {
    Ok(sql::row_for(
        &harness.pool,
        "SELECT state, reason FROM deposits WHERE id = $1",
        deposit,
    )
    .await?)
}
