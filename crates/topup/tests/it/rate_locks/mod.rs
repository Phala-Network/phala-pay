//! PostgreSQL-backed C10 rate-lock API and lifecycle tests.

mod idempotency;
mod lifecycle;
mod limits;
mod requests;

use crate::support;
use crate::support::api::{self, Answer, Api, Merchant};
use crate::support::atomic;
use crate::support::fakes::{DOLLAR_QUOTE, FixedQuote};
use crate::support::routes;
use crate::support::seed::{self, NewAccount, NewAddress};
use crate::support::server::Server;
use crate::support::{ManualClock, TestDatabase, sql};
use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{Connection as _, PgPool};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;
use topup::api::AppState;
use topup::audit::Actor;
use topup::chain_rpc::ChainRpc;
use topup::client_secret::ClientSecretKey;
use topup::db::{Account, Customer, NewDeposit};
use topup::locks::pricing::ValidatedQuote;
use topup::locks::{self, QuoteProvider, RateLock, RateLockError};
use topup::payment_config::{Document, MAX_QUOTE_CREATIONS_PER_CUSTOMER_PER_MINUTE};
use topup::routes::RouteSet;
use topup::tenancy::Scope;
use topup_adapters::chain::evm::EvmClient;
use topup_adapters::pricing::Observation;
use topup_core::deposit::{DepositState, RejectReason};
use topup_core::money::{AtomicAmount, MinorAmount, PRICE_SCALE, ScaledPrice};
use topup_core::price::Source;
use topup_core::route::{Bounded, PricingMode, RouteFile};
use topup_core::valuation::{SourceId, UnixSeconds};
use tracing_test::traced_test;
use uuid::Uuid;

/// Commits the test chain's scanner cursor through a finalized block just past every lock already
/// overdue by wall clock, as the scanner does on reaching the finalized head.
async fn finalize_chain_past_now(pool: &PgPool) -> Result<()> {
    set_finalized_time(pool, Utc::now() + chrono::Duration::seconds(1)).await
}

async fn set_finalized_time(pool: &PgPool, time: chrono::DateTime<Utc>) -> Result<()> {
    sql::execute_for(
        pool,
        "UPDATE chain_coverage SET through_time=$1,through_block=through_block+1 WHERE chain_id=1",
        time,
    )
    .await?;
    sql::execute(
        pool,
        "UPDATE addresses SET dual_covered_through=\
         (SELECT through_block FROM chain_coverage WHERE chain_id=1) WHERE chain_id=1",
    )
    .await?;
    sql::execute_for(
        pool,
        r#"
        INSERT INTO cursors (chain_id, scanned_block, scanned_block_time)
        VALUES (1, 0, $1)
        ON CONFLICT (chain_id) DO UPDATE SET scanned_block_time = EXCLUDED.scanned_block_time
        "#,
        time,
    )
    .await?;
    Ok(())
}

async fn try_consume_lock(
    pool: &PgPool,
    quote_id: Uuid,
    number: u8,
    block_time: chrono::DateTime<Utc>,
) -> Result<topup::db::ApplyTransitionResult> {
    let address_id: Uuid = sql::value_for(
        pool,
        "SELECT address_id FROM quotes WHERE id = $1",
        quote_id,
    )
    .await?;
    let mut transaction = pool.begin().await?;
    let deposit_id = insert_deposit_in(&mut transaction, address_id, number).await?;
    let lease_token = Uuid::new_v4();
    sqlx::query(
        "UPDATE deposits SET state = 'detected', reason = NULL, lease_token = $2, \
         lease_until = now() + interval '5 minutes', block_time = $3 WHERE id = $1",
    )
    .bind(deposit_id)
    .bind(lease_token)
    .bind(block_time)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    let advance = topup_core::deposit::next(
        DepositState::Detected,
        &topup_core::deposit::StepOutcome::Advance,
    )?;
    let effects = topup::db::TransitionEffects {
        lock_consumption: Some(topup::db::LockConsumption {
            quote_id,
            block_time,
            idempotent: false,
        }),
        ..topup::db::TransitionEffects::default()
    };
    let mut transaction = pool.begin().await?;
    let applied = topup::db::apply_transition(
        &mut transaction,
        &topup::routes::RouteSet::default(),
        deposit_id,
        DepositState::Detected,
        lease_token,
        topup::db::TransitionUpdate {
            transition: advance,
            rejection_reason: None,
            attempt: 0,
            next_attempt_at: Utc::now(),
        },
        topup::db::TransitionWrites {
            evidence: &json!({"test": "consume"}),
            effects: &effects,
            outbox_events: &[],
            checked_at: Utc::now(),
        },
    )
    .await?;
    transaction.commit().await?;
    Ok(applied)
}

/// Inserts a rejected deposit to `address_id`, under the address's customer, mode, and customer.
async fn insert_deposit_in(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    address_id: Uuid,
    number: u8,
) -> Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO deposits (
            id, chain_id, tx_hash, log_index, block_number, block_hash, block_time,
            address_id, account_id, livemode, customer_id, asset_contract, from_address,
            amount_atomic, state, reason, next_attempt_at, receipt_log_index, tx_from, tx_nonce,
            settings_revision_id
        )
        SELECT $1, 1, $2, 0, 10, $3, now(), address.id, address.account_id, address.livemode,
               quote.customer_id, $5, $6, 100, 'rejected', 'unsupported_asset', now(), 0, $6, 0,
               settings.current_revision_id
        FROM addresses AS address
        JOIN LATERAL (SELECT customer_id FROM quotes WHERE address_id=address.id ORDER BY created_at DESC LIMIT 1) AS quote ON true
        JOIN payment_settings_state AS settings
            ON settings.account_id = address.account_id AND settings.livemode = address.livemode
        WHERE address.id = $4
        "#,
    )
    .bind(id)
    .bind(format!("{:#x}", B256::repeat_byte(number)))
    .bind(format!("{:#x}", B256::repeat_byte(number.wrapping_add(1))))
    .bind(address_id)
    .bind(format!("{:#x}", test_route().asset.contract))
    .bind(format!("{:#x}", Address::repeat_byte(0x74)))
    .execute(&mut **transaction)
    .await?;
    Ok(id)
}

/// Sum of open reserved lock credit in one scope: `account:<customer id>`, `product:<customer
/// id>`, or `global`.
async fn exposure(pool: &PgPool, scope: &str) -> Result<u64> {
    let open: String = sql::value_for(
        pool,
        r#"
        SELECT coalesce(sum(credit_minor), 0)::text
        FROM quotes
        WHERE status = 'open' AND exposure_reserved
          AND $1 IN ('global', 'account:' || customer_id::text, 'product:' || account_id::text)
        "#,
        scope,
    )
    .await?;
    Ok(open.parse()?)
}

/// Status of the quote `quote_id`.
async fn lock_status(pool: &PgPool, quote_id: Uuid) -> Result<String> {
    Ok(sql::value_for(pool, "SELECT status FROM quotes WHERE id = $1", quote_id).await?)
}

async fn insert_rejected_deposit(pool: &PgPool, route: &RouteFile, address_id: Uuid) -> Result<()> {
    let inserted = topup::db::insert_deposit(
        pool,
        &topup::db::NewDeposit {
            chain_id: route.chain.chain_id,
            block_number: 10,
            route: None,
            route_version: None,
            amount_atomic: atomic(100),
            state: DepositState::Rejected,
            reason: Some(RejectReason::UnsupportedAsset),
            ..seed::new_deposit(address_id, 0x71)
        },
    )
    .await?;
    ensure!(inserted);
    Ok(())
}

/// A live customer paid to [`seed::FIXTURE_TREASURY`] on [`test_route`], and the prices its quotes
/// are created at.
/// A live account paid to [`seed::FIXTURE_TREASURY`] on [`test_route`], and the prices its quotes
/// are created at.
#[derive(Clone)]
struct Seller {
    pool: PgPool,
    account: Account,
    key: String,
    prices: Arc<dyn QuoteProvider>,
}

impl Seller {
    /// The account `name`, quoting $1 a token without a rate limit to speak of.
    async fn open(pool: &PgPool, name: &str) -> Result<Self> {
        seed::initialize_dual_chain(pool, 1).await?;
        let account = NewAccount::named(name).with_webhook("https://product.test/webhooks");
        let (account, key) = seed::merchant(pool, &account, &test_route()).await?;
        let seller = Self {
            pool: pool.clone(),
            account,
            key,
            prices: Arc::new(DOLLAR_QUOTE),
        };
        seller
            .limit_rate(MAX_QUOTE_CREATIONS_PER_CUSTOMER_PER_MINUTE)
            .await?;
        Ok(seller)
    }

    /// The account as a caller of an API that serves [`test_route`].
    fn api(&self) -> Merchant {
        self.api_with(test_routes())
    }

    fn api_with(&self, routes: Arc<RouteSet>) -> Merchant {
        Api::new(AppState {
            rate_lock_quotes: self.prices.clone(),
            ..api::state(&self.pool, routes)
        })
        .merchant(&self.key)
    }

    async fn customer(&self, reference: &str) -> Result<Customer> {
        Ok(seed::customer(&self.pool, self.account.id, true, reference).await?)
    }

    /// Limits one customer's quote creations to `rate` a minute.
    async fn limit_rate(&self, rate: u64) -> Result<()> {
        let document = Document {
            quote_creations_per_customer_per_minute: Some(rate),
            ..Document::accepting([&test_route()])
        };
        Ok(seed::configure_payments(&self.pool, self.account.id, true, &document).await?)
    }

    /// Caps the open quotes, and the cents they reserve for the account and for one customer, in
    /// one mode; `None` keeps the mode's default.
    async fn cap(
        &self,
        livemode: bool,
        quotes: Option<u64>,
        account_cents: Option<u64>,
        customer_cents: Option<u64>,
    ) -> Result<()> {
        let mut connection = self.pool.acquire().await?;
        topup::limits::update(
            &mut connection,
            Scope::new(self.account.id, livemode),
            &topup::limits::LimitsChange {
                max_open_quotes: quotes,
                max_open_amount_per_account: account_cents,
                max_open_amount_per_customer: customer_cents,
                max_active_deposit_addresses: None,
            },
        )
        .await?;
        Ok(())
    }

    /// Creates a quote of `cents` for `customer`, as `POST /v1/quotes` does.
    async fn quote(
        &self,
        customer: &Customer,
        route: &RouteFile,
        cents: u64,
    ) -> Result<RateLock, RateLockError> {
        support::quotes::create(
            &self.pool,
            &self.prices,
            &self.account,
            customer,
            route,
            cents,
            &Default::default(),
        )
        .await
    }

    /// Cancels the account's quote as its API key does.
    async fn cancel(&self, quote: Uuid) -> Result<RateLock, RateLockError> {
        locks::cancel(
            &self.pool,
            &test_routes(),
            Scope::new(self.account.id, true),
            &Actor::api_key(format!("key_{}", Uuid::nil().simple())),
            quote,
        )
        .await
    }
}

/// The body that asks for a quote of `cents` in the test route's token.
fn pha_quote(customer: &str, cents: u64) -> Value {
    json!({
        "client_reference_id": customer, "amount": cents, "currency": "usd",
        "chain_id": 1, "asset": "pha",
    })
}

/// One pass of the expiry of quotes; returns how many it closed.
async fn expire(pool: &PgPool) -> Result<u64> {
    Ok(locks::expire_once(pool, &test_routes()).await?)
}

/// The route set quotes of [`test_route`] render with in their events.
fn test_routes() -> Arc<RouteSet> {
    api::route_set(vec![test_route()])
}

/// The fixture for a token of two decimals, so at $1 a token one atomic unit is one cent.
fn test_route() -> RouteFile {
    routes::in_cents(routes::pha())
}

/// An Ethereum node that answers `0x1` to every request, and counts them.
struct Node {
    requests: Arc<AtomicUsize>,
    server: Server,
}

impl Node {
    async fn start() -> Result<Self> {
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = requests.clone();
        let answer = move |axum::Json(request): axum::Json<Value>| {
            counted.fetch_add(1, Ordering::SeqCst);
            let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": "0x1"});
            async move { axum::Json(answer) }
        };
        let router = axum::Router::new().route("/", axum::routing::post(answer));
        let server = Server::start(router).await?;
        Ok(Self { requests, server })
    }

    /// The chain read from this node, known to be ready after one request, with room for
    /// `max_issued_addresses`.
    async fn serving(&self, max_issued_addresses: u32) -> Result<BTreeMap<u64, ChainRpc>> {
        let client = EvmClient::new(&self.server.url)?.with_chain_id(1);
        client.latest_head().await?;
        ensure!(client.ready());
        Ok(ethereum(client, max_issued_addresses))
    }
}

fn ethereum(client: EvmClient, max_issued_addresses: u32) -> BTreeMap<u64, ChainRpc> {
    let client = Arc::new(client);
    let rpc = ChainRpc {
        max_issued_addresses,
        read: client.clone(),
        verify: client,
    };
    BTreeMap::from([(1, rpc)])
}

/// The two requests that issue a deposit address to a new customer.
fn address_issuances() -> [(&'static str, Value); 2] {
    [
        ("/v1/quotes", pha_quote("new-quote", 100)),
        (
            "/v1/deposit_addresses",
            json!({"client_reference_id": "new-address"}),
        ),
    ]
}
