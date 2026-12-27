//! PostgreSQL-backed C10 rate-lock API and lifecycle tests.

use crate::support::atomic;
use crate::support::server::Server;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{Connection as _, PgPool};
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

use crate::support;
use crate::support::api::{self, Answer, Api, Merchant};
use crate::support::fakes::{DOLLAR_QUOTE, FixedQuote};
use crate::support::routes;
use crate::support::seed::{self, NewAccount, NewAddress};
use crate::support::{ManualClock, TestDatabase, sql};

#[tokio::test]
async fn concurrent_quotes_share_one_price_fetch() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        struct CountedPrice(AtomicUsize);
        #[async_trait]
        impl topup_adapters::pricing::PriceSource for CountedPrice {
            async fn observe(&self) -> Result<Observation, topup_adapters::pricing::PriceError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                Ok(Observation {
                    source: SourceId::new("chainlink"),
                    price: ScaledPrice::new(100_000_000, PRICE_SCALE).unwrap(),
                    observed_at: UnixSeconds::new(u64::try_from(Utc::now().timestamp()).unwrap()),
                })
            }
        }
        struct SimultaneousQuotes {
            provider: locks::ConfiguredQuoteProvider,
            gate: tokio::sync::Barrier,
        }
        #[async_trait]
        impl QuoteProvider for SimultaneousQuotes {
            async fn quote(
                &self,
                route: &RouteFile,
                _deadline: tokio::time::Instant,
            ) -> Result<ValidatedQuote, Value> {
                self.gate.wait().await;
                self.provider.quote(route, _deadline).await
            }
        }
        let seller = Seller::open(pool, "coalesced-quotes").await?;
        let customer = seller.customer("concurrent").await?;
        let mut route = test_route();
        route.pricing.mode = PricingMode::Stablecoin;
        let source = Arc::new(CountedPrice(AtomicUsize::new(0)));
        let runtime = Arc::new(locks::pricing::PricingRuntime::injected(
            source.clone(),
            None,
            None,
        ));
        let runtimes = Arc::new(std::collections::BTreeMap::from([(
            (route.route.clone(), route.version),
            runtime,
        )]));
        let provider: Arc<dyn QuoteProvider> = Arc::new(SimultaneousQuotes {
            provider: locks::ConfiguredQuoteProvider::from_runtimes(runtimes),
            gate: tokio::sync::Barrier::new(10),
        });
        let results = futures_util::future::join_all((0..10).map(|_| {
            locks::price(
                pool,
                &provider,
                &seller.account,
                &customer,
                &route,
                MinorAmount::new(100),
                tokio::time::Instant::now() + std::time::Duration::from_secs(60),
            )
        }))
        .await;
        for result in results {
            let _ = result?;
        }
        ensure!(
            source.0.load(Ordering::SeqCst) == 1,
            "10 quotes must share one source fetch"
        );
        Ok(())
    })
    .await
}

/// A quote is created with its `client_secret` and its saved response in one transaction, so a
/// request that failed while rendering its response created nothing, and is replayed as it
/// failed: a retry with the same `Idempotency-Key` never creates a quote (Stripe saves the result
/// of every executed request, including a `500`).
#[tokio::test]
async fn a_failure_before_the_response_is_saved_creates_no_quote_and_is_replayed() -> Result<()> {
    support::with_database(async |database| {
        let owner = &database.owner_pool;
        let merchant = Seller::open(&database.app_pool, "phala-cloud").await?.api();
        let create = || merchant.post_keyed("/v1/quotes", &pha_quote("retried", 100), "once");
        // Rendering the response fails after the quote is inserted.
        sql::execute(owner, "REVOKE SELECT ON pending_transfers FROM topup_app").await?;
        let failed = create().await?;
        ensure!(!failed.replayed());
        failed.refused(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")?;
        sql::execute(owner, "GRANT SELECT ON pending_transfers TO topup_app").await?;
        let retried = create().await?.expect(StatusCode::INTERNAL_SERVER_ERROR)?;
        ensure!(retried.replayed());
        ensure!(sql::count(owner, "SELECT count(*) FROM quotes").await? == 0);
        Ok(())
    })
    .await
}

/// Prices at $1 a token, the first call only once released.
struct FirstQuoteWaits {
    calls: AtomicUsize,
    entered: Notify,
    release: Notify,
}

#[async_trait]
impl QuoteProvider for FirstQuoteWaits {
    async fn quote(
        &self,
        route: &RouteFile,
        deadline: tokio::time::Instant,
    ) -> Result<ValidatedQuote, Value> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        DOLLAR_QUOTE.quote(route, deadline).await
    }
}

/// A quotes API whose first price fetch waits for the test, and the same quote request with the
/// `Idempotency-Key` `slow`.
struct SlowQuote<'a> {
    pool: &'a PgPool,
    merchant: Merchant,
    prices: Arc<FirstQuoteWaits>,
}

impl<'a> SlowQuote<'a> {
    async fn new(database: &'a TestDatabase) -> Result<Self> {
        let pool = &database.app_pool;
        let prices = Arc::new(FirstQuoteWaits {
            calls: AtomicUsize::new(0),
            entered: Notify::new(),
            release: Notify::new(),
        });
        let mut seller = Seller::open(pool, "phala-cloud").await?;
        seller.prices = prices.clone();
        Ok(Self {
            pool,
            merchant: seller.api(),
            prices,
        })
    }

    /// Sends the request.
    #[track_caller]
    fn create(&self) -> impl Future<Output = Result<Answer>> + use<> {
        self.merchant
            .post_keyed("/v1/quotes", &pha_quote("slow", 100), "slow")
    }

    /// Starts the request; it waits in its price fetch, before its transaction, until
    /// `prices.release`.
    async fn start(&self) -> tokio::task::JoinHandle<Result<Answer>> {
        let request = tokio::spawn(self.create());
        self.prices.entered.notified().await;
        request
    }

    /// Makes the running request's key older than the takeover interval.
    async fn age_key(&self) -> Result<()> {
        sql::execute(
            self.pool,
            "UPDATE idempotency_keys SET created_at = now() - interval '2 minutes' \
             WHERE key = 'slow'",
        )
        .await
    }

    /// Repeats the request, which must replay `created`, the only quote.
    async fn ensure_replays(&self, created: &Value) -> Result<()> {
        let repeat = self.create().await?;
        ensure!(repeat.replayed());
        ensure!(repeat.body["id"] == created["id"]);
        ensure!(sql::count(self.pool, "SELECT count(*) FROM quotes").await? == 1);
        Ok(())
    }
}

/// Holds quote inserts inside their transaction until [`release`](Self::release): a trigger
/// takes an advisory lock this connection holds.
struct InsertGate(sqlx::pool::PoolConnection<sqlx::Postgres>);

const INSERT_GATE: i64 = 704_300_001;

impl InsertGate {
    async fn close(database: &TestDatabase) -> Result<Self> {
        for statement in [
            "CREATE FUNCTION gate_quote_insert() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN PERFORM pg_advisory_xact_lock(704300001); RETURN NEW; END $$",
            "CREATE TRIGGER gate_quote_insert BEFORE INSERT ON quotes FOR EACH ROW \
             EXECUTE FUNCTION gate_quote_insert()",
        ] {
            sqlx::query(statement).execute(&database.owner_pool).await?;
        }
        let mut holder = database.owner_pool.acquire().await?;
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(INSERT_GATE)
            .execute(&mut *holder)
            .await?;
        Ok(Self(holder))
    }

    async fn release(mut self) -> Result<()> {
        sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(INSERT_GATE)
            .execute(&mut *self.0)
            .await?;
        Ok(())
    }
}

/// Waits until a backend of the test database waits on a lock of `kinds` (`pg_stat_activity`'s
/// `wait_event`, such as `advisory` or `transactionid`).
async fn wait_for_lock_wait(database: &TestDatabase, kinds: &[&str]) -> Result<()> {
    let kinds: Vec<String> = kinds.iter().map(|kind| (*kind).to_owned()).collect();
    for _ in 0..1_500 {
        let waiting: i64 = sql::value_for(
            &database.owner_pool,
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
             AND wait_event_type = 'Lock' AND wait_event = ANY($1)",
            &kinds,
        )
        .await?;
        if waiting > 0 {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    anyhow::bail!("no backend waits on {kinds:?}")
}

/// A request slower than the takeover interval is fenced once a repeat takes its key over: the
/// repeat creates the quote, and the slow request, resuming after its price fetch, can no longer
/// commit, so one quote exists and every later repeat replays it.
#[tokio::test]
async fn a_takeover_fences_the_slow_request_it_replaced() -> Result<()> {
    support::with_database(async |database| {
        let slow = SlowQuote::new(database).await?;
        let first = slow.start().await;
        slow.age_key().await?;
        let repeat = slow.create().await?;
        ensure!(!repeat.replayed());
        let created = repeat.ok()?;

        slow.prices.release.notify_one();
        let fenced = first.await??;
        fenced.refused(StatusCode::CONFLICT, "idempotency_key_in_use")?;
        slow.ensure_replays(&created).await
    })
    .await
}

/// A repeat that arrives past the takeover interval while the first request is inside its
/// transaction waits for the key's row lock, and finds the response the first request saved:
/// one quote, and the repeat replays it.
#[tokio::test]
async fn a_repeat_during_the_transaction_waits_and_replays_it() -> Result<()> {
    support::with_database(async |database| {
        let slow = SlowQuote::new(database).await?;
        let gate = InsertGate::close(database).await?;
        let first = slow.start().await;
        slow.age_key().await?;
        slow.prices.release.notify_one();
        wait_for_lock_wait(database, &["advisory"]).await?;

        let repeat = tokio::spawn(slow.create());
        wait_for_lock_wait(database, &["transactionid", "tuple"]).await?;
        gate.release().await?;
        let first = first.await??;
        ensure!(!first.replayed());
        let created = first.ok()?;
        let repeat = repeat.await??;
        ensure!(repeat.replayed());
        ensure!(repeat.ok()? == created);
        ensure!(sql::count(slow.pool, "SELECT count(*) FROM quotes").await? == 1);
        Ok(())
    })
    .await
}

/// A request dropped inside its transaction, as when its client disconnects, commits nothing: a
/// repeat past the takeover interval waits for the transaction to roll back, takes the key over,
/// and creates the one quote.
#[tokio::test]
async fn a_request_dropped_in_its_transaction_commits_nothing() -> Result<()> {
    support::with_database(async |database| {
        let slow = SlowQuote::new(database).await?;
        let gate = InsertGate::close(database).await?;
        let first = slow.start().await;
        slow.age_key().await?;
        slow.prices.release.notify_one();
        wait_for_lock_wait(database, &["advisory"]).await?;
        first.abort();
        ensure!(first.await.is_err_and(|error| error.is_cancelled()));

        let repeat = tokio::spawn(slow.create());
        wait_for_lock_wait(database, &["transactionid", "tuple"]).await?;
        gate.release().await?;
        let repeat = repeat.await??;
        ensure!(!repeat.replayed());
        slow.ensure_replays(&repeat.ok()?).await
    })
    .await
}

/// A transaction PostgreSQL rolled back by a deadlock or a serialization failure (`40P01`,
/// `40001`) changed nothing: the request answers a `503` with `Retry-After` that its key does not
/// save, so a retry with the key runs it.
#[tokio::test]
async fn a_transaction_rolled_back_by_a_conflict_is_an_unsaved_503() -> Result<()> {
    support::with_database(async |database| {
        let owner = &database.owner_pool;
        let slow = SlowQuote::new(database).await?;
        // The first price fetch does not wait.
        slow.prices.release.notify_one();
        sql::execute(
            owner,
            "CREATE FUNCTION conflict_quote_insert() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'conflict' USING ERRCODE = TG_ARGV[0]; END $$",
        )
        .await?;
        for trigger in [
            "CREATE TRIGGER conflict_quote_insert BEFORE INSERT ON quotes FOR EACH ROW \
             EXECUTE FUNCTION conflict_quote_insert('40P01')",
            "CREATE TRIGGER conflict_quote_insert BEFORE INSERT ON quotes FOR EACH ROW \
             EXECUTE FUNCTION conflict_quote_insert('40001')",
        ] {
            sql::execute(owner, trigger).await?;
            let refused = slow.create().await?;
            ensure!(refused.header("retry-after").is_some(), "{trigger}");
            refused.refused(StatusCode::SERVICE_UNAVAILABLE, "unavailable")?;
            sql::execute(owner, "DROP TRIGGER conflict_quote_insert ON quotes").await?;
            let saved = "SELECT count(*) FROM idempotency_keys WHERE key = 'slow'";
            ensure!(
                sql::count(slow.pool, saved).await? == 0,
                "{trigger}: the key was not released"
            );
        }
        let retried = slow.create().await?;
        ensure!(!retried.replayed());
        slow.ensure_replays(&retried.ok()?).await
    })
    .await
}

/// A repeat that waits for its key's row past `lock_timeout` (`55P03`), behind a transaction
/// holding it, answers `409 idempotency_key_in_use` and saves nothing: a later repeat replays.
#[tokio::test]
async fn a_repeat_waiting_past_the_lock_timeout_is_a_409() -> Result<()> {
    support::with_database(async |database| {
        let slow = SlowQuote::new(database).await?;
        // The first price fetch does not wait.
        slow.prices.release.notify_one();
        let created = slow.create().await?.ok()?;
        let mut holder = database.owner_pool.begin().await?;
        sqlx::query("SELECT 1 FROM idempotency_keys WHERE key = 'slow' FOR UPDATE")
            .execute(&mut *holder)
            .await?;
        let repeat = slow.create().await?;
        repeat.refused(StatusCode::CONFLICT, "idempotency_key_in_use")?;
        holder.rollback().await?;
        slow.ensure_replays(&created).await
    })
    .await
}

#[tokio::test]
async fn a_created_quote_is_replayed_by_its_key_and_read_with_its_secret() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let route = test_route();
        let merchant = seller.api();
        let now = Utc::now().timestamp();
        let create = |cents| merchant.post_keyed("/v1/quotes", &pha_quote("payer", cents), "key-1");

        let created = create(100).await?.ok()?;
        let quote_id = created["id"].as_str().context("id")?;
        let address = created["address"].as_str().context("address")?;
        ensure!(quote_id.starts_with("qt_") && quote_id.len() == 35);
        ensure!(created["object"] == "quote" && created["status"] == "open");
        ensure!(created["client_reference_id"] == "payer" && created["amount"] == 100);
        ensure!(created["currency"] == "usd" && created["asset"] == "pha");
        ensure!(created["amount_atomic"] == "100" && created["exchange_rate"] == "1.00000000");
        ensure!(created["expires_at"].as_i64().context("expires_at")? > now);
        ensure!(created["payment"].is_null() && created["deposit"].is_null());
        let token = route.asset.contract;
        ensure!(
            created["payment_uri"]
                == format!("ethereum:{token:#x}@1/transfer?address={address}&uint256=100")
        );
        // Every quote derives the customer's deposit-address network.
        let salt =
            topup_core::address::deposit_address_salt(&seller.account.public_id, true, "payer", 1);
        let expected = topup_core::address::forwarder_address(
            route.chain.contracts.forwarder_factory,
            route.chain.contracts.implementation,
            seed::FIXTURE_TREASURY,
            salt,
        );
        ensure!(address == format!("{expected:#x}"));

        // `{quote_id}_secret_`, then a 16-byte nonce (with its owner tag) and a 16-byte tag in hex.
        let secret = created["client_secret"].as_str().context("client_secret")?;
        let random = secret
            .strip_prefix(&format!("{quote_id}_secret_"))
            .context("client_secret names its quote")?;
        ensure!(random.len() == 64 && random.bytes().all(|byte| byte.is_ascii_hexdigit()));

        // A retry with the same key and request replays the first response, secret included.
        let retried = create(100).await?;
        ensure!(retried.replayed());
        ensure!(retried.ok()? == created);
        let mismatched = create(200)
            .await?
            .refused(StatusCode::BAD_REQUEST, "idempotency_key_reused")?;
        ensure!(mismatched["type"] == "idempotency_error");
        ensure!(sql::count(pool, "SELECT count(*) FROM quotes").await? == 1);

        // The payer's browser reads the public view with the secret alone, from any origin.
        let public = merchant
            .api
            .public_get(&payer_path(quote_id, secret))
            .await?;
        ensure!(public.header("access-control-allow-origin") == Some("*"));
        let public = public.ok()?;
        ensure!(
            public
                == json!({
                    "id": quote_id, "object": "quote", "livemode": true, "status": "open",
                    "amount": 100,
                    "currency": "usd", "asset": "pha", "decimals": route.asset.decimals,
                    "chain_id": 1, "amount_atomic": "100", "address": address,
                    "payment_uri": created["payment_uri"], "expires_at": created["expires_at"],
                    "deposit_address": created["deposit_address"],
                    "deposit_address_version": 1, "replaced_by": null,
                    "window_start": created["window_start"],
                    "cancel_requested_at": null,
                    "payment_status": "none", "confirmations": null,
                    "amount_credited": null, "typical_credit_seconds": 900,
                }),
            "{public}"
        );
        // Unsigned reads need the quote's own secret.
        let other_quote = format!("qt_{}", Uuid::new_v4().simple());
        let other_secret = format!("{quote_id}_secret_{}", "0".repeat(64));
        for path in [
            payer_path(&other_quote, secret),
            payer_path(quote_id, &other_secret),
        ] {
            let refused = merchant.api.public_get(&path).await?;
            ensure!(refused.header("access-control-allow-origin") == Some("*"));
            refused.refused(StatusCode::NOT_FOUND, "resource_missing")?;
        }
        let path = format!("/v1/quotes/{quote_id}");
        merchant
            .api
            .public_get(&path)
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;

        // Signed reads never return the secret.
        let signed = merchant.get(&path).await?.ok()?;
        ensure!(signed["client_reference_id"] == "payer" && signed["status"] == "open");
        ensure!(signed["client_secret"].is_null());
        // The list pages the account's quotes newest first and filters by customer and status.
        let listed = merchant
            .get("/v1/quotes?client_reference_id=payer&status=open")
            .await?
            .ok()?;
        ensure!(listed["object"] == "list" && listed["url"] == "/v1/quotes");
        ensure!(listed["data"][0]["id"] == quote_id, "{listed}");
        ensure!(listed["data"][0]["client_secret"].is_null());
        for query in ["client_reference_id=nobody", "status=expired"] {
            let other = merchant.get(&format!("/v1/quotes?{query}")).await?.ok()?;
            ensure!(other["data"] == json!([]), "{query}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn quote_creations_are_limited_per_customer() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        seller.customer("payer").await?;
        seller.limit_rate(1).await?;
        let merchant = seller.api();
        let create = |payer| merchant.post("/v1/quotes", &pha_quote(payer, 100));

        create("payer").await?.ok()?;
        let limited = create("payer").await?;
        // Retryable once the customer's creation of the last minute leaves it.
        let retry_after: u64 = limited
            .header("retry-after")
            .context("Retry-After")?
            .parse()?;
        ensure!((1..=60).contains(&retry_after), "{retry_after}");
        limited.refused(StatusCode::TOO_MANY_REQUESTS, "customer_rate_limit")?;

        // A quote for a customer the service has not seen creates it, like a checkout session.
        let implicit = create("unseen").await?.ok()?;
        ensure!(implicit["client_reference_id"] == "unseen");
        let customers: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM customers WHERE account_id = $1 \
             AND client_reference_id = 'unseen'",
            seller.account.id,
        )
        .await?;
        ensure!(customers == 1);
        Ok(())
    })
    .await
}

/// The customer's rate is already spent, so the parameters are checked before it.
#[tokio::test]
async fn an_invalid_quote_parameter_is_named() -> Result<()> {
    support::with_database(async |database| {
        let seller = Seller::open(&database.app_pool, "phala-cloud").await?;
        seller.limit_rate(1).await?;
        let merchant = seller.api();
        let valid = pha_quote("payer", 1);
        merchant.post("/v1/quotes", &valid).await?.ok()?;
        for (param, value, code) in [
            ("amount", json!(0), "amount_too_small"),
            ("currency", json!("eur"), "parameter_invalid"),
            ("asset", json!("usdc"), "parameter_invalid"),
            ("amount", Value::Null, "parameter_missing"),
            ("product_lock_ref", json!("x"), "parameter_unknown"),
        ] {
            let mut body = valid.clone();
            let fields = body.as_object_mut().context("quote parameters")?;
            if value.is_null() {
                fields.remove(param);
            } else {
                fields.insert(param.to_owned(), value);
            }
            let error = merchant
                .post("/v1/quotes", &body)
                .await?
                .refused(StatusCode::BAD_REQUEST, code)?;
            ensure!(error["type"] == "invalid_request_error", "{error}");
            ensure!(error["param"] == param, "{error}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn another_account_can_neither_read_nor_cancel_a_quote() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let owner = Seller::open(pool, "phala-cloud").await?;
        let other = Seller::open(pool, "builder").await?;
        let same_reference = other.customer("payer").await?;
        let created = owner
            .api()
            .post("/v1/quotes", &pha_quote("payer", 100))
            .await?
            .ok()?;
        let quote_id = created["id"].as_str().context("id")?;

        let path = format!("/v1/quotes/{quote_id}");
        let intruder = other.api();
        let read = intruder.get(&path).await?;
        read.refused(StatusCode::NOT_FOUND, "resource_missing")?;
        let cancel = intruder
            .post(&format!("{path}/cancel"), &Value::Null)
            .await?;
        cancel.expect(StatusCode::NOT_FOUND)?;
        ensure!(quote_status(pool, quote_id).await? == "open");
        let quotes: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM quotes WHERE customer_id = $1",
            same_reference.id,
        )
        .await?;
        ensure!(quotes == 0);
        Ok(())
    })
    .await
}

/// A pause of the customer, the account or the route refuses new quotes. A repeat creates
/// nothing, so a pause does not hide the quote the account showed. The customer's rate is already
/// spent, so the pause is checked before it.
#[tokio::test]
async fn a_pause_refuses_new_quotes_but_replays_earlier_ones() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let customer = seller.customer("payer").await?;
        seller.limit_rate(1).await?;
        let merchant = seller.api();
        let create =
            |cents, key: &str| merchant.post_keyed("/v1/quotes", &pha_quote("payer", cents), key);
        let created = create(100, "before").await?.ok()?;
        let scopes = ["quotes".to_owned()];

        seed::set_customer_paused_scopes(pool, customer.id, &scopes).await?;
        create(100, "customer")
            .await?
            .refused(StatusCode::BAD_REQUEST, "paused")?;
        let replayed = create(100, "before").await?.ok()?;
        ensure!(replayed["address"] == created["address"]);
        create(200, "before")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        seed::set_customer_paused_scopes(pool, customer.id, &[]).await?;

        seed::set_account_paused_scopes(pool, seller.account.id, &scopes).await?;
        create(100, "account")
            .await?
            .refused(StatusCode::BAD_REQUEST, "paused")?;
        seed::set_account_paused_scopes(pool, seller.account.id, &[]).await?;

        sql::execute_for(
            pool,
            "INSERT INTO route_pauses (route, paused_scopes) VALUES ($1, ARRAY['quotes'])",
            &test_route().route,
        )
        .await?;
        create(100, "route")
            .await?
            .refused(StatusCode::BAD_REQUEST, "paused")?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_unpaid_quote_is_canceled_once_the_chain_is_covered() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?.api();
        let create = async |payer: &str| {
            let created = seller
                .post("/v1/quotes", &pha_quote(payer, 100))
                .await?
                .ok()?;
            anyhow::Ok(created["id"].as_str().context("id")?.to_owned())
        };
        let cancel = |id: &str| seller.post(&format!("/v1/quotes/{id}/cancel"), &Value::Null);

        let unpaid = create("unpaid").await?;
        let requested = cancel(&unpaid).await?.ok()?;
        ensure!(requested["status"] == "open" && requested["cancel_requested_at"].is_number());
        // Completion waits for this address's own complete dual coverage.
        ensure!(expire(pool).await? == 0);
        finalize_chain_past_now(pool).await?;
        ensure!(expire(pool).await? == 1);
        // Canceling again returns the canceled quote.
        ensure!(cancel(&unpaid).await?.ok()?["status"] == "canceled");
        let audited = "SELECT count(*) FROM audit WHERE action = 'quote.cancel'";
        ensure!(sql::count(pool, audited).await? == 1);
        ensure!(quote_status(pool, &unpaid).await? == "cancelled");

        // A quote whose fixed customer address already received funds is no longer unpaid.
        let paid = create("paid").await?;
        let paid_address = quote_address_id(pool, &paid).await?;
        insert_rejected_deposit(pool, &test_route(), paid_address).await?;
        let refused = cancel(&paid).await?;
        refused.refused(StatusCode::BAD_REQUEST, "quote_payment_received")?;
        ensure!(quote_status(pool, &paid).await? == "open");

        // An unpaid quote whose payment window has closed stays open until chain-time expiry,
        // and can no longer be canceled.
        let lapsed = create("lapsed").await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET expires_at = now() - interval '1 second' WHERE id = $1",
            topup::ids::parse(topup::ids::QUOTE, &lapsed).context("quote id")?,
        )
        .await?;
        let refused = cancel(&lapsed).await?;
        refused.refused(StatusCode::BAD_REQUEST, "quote_window_closed")?;
        ensure!(quote_status(pool, &lapsed).await? == "open");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_config_states_the_accounts_caps_and_assets() -> Result<()> {
    support::with_database(async |database| {
        let seller = Seller::open(&database.app_pool, "phala-cloud").await?;
        let merchant = seller.api();
        let read_config = async || merchant.get("/v1/config").await?.ok();

        let config = read_config().await?;
        ensure!(config["object"] == "config" && config["currency"] == "usd");
        // The live defaults, until the operator sets the account's caps.
        ensure!(config["max_open_quotes"] == 1_000, "{config}");
        ensure!(config["max_open_amount_per_account"] == 5_000_000);
        ensure!(config["max_open_amount_per_customer"] == 500_000);
        // The caps of test mode are its own.
        seller.cap(false, Some(7), Some(700), Some(70)).await?;
        ensure!(read_config().await?["max_open_amount_per_account"] == 5_000_000);
        seller.cap(true, Some(3), Some(300), None).await?;
        let adjusted = read_config().await?;
        ensure!(adjusted["max_open_quotes"] == 3, "{adjusted}");
        ensure!(adjusted["max_open_amount_per_account"] == 300);
        ensure!(adjusted["max_open_amount_per_customer"] == 500_000);

        ensure!(
            config["assets"].as_array().map(Vec::len) == Some(1),
            "{config}"
        );
        let asset = &config["assets"][0];
        ensure!(asset["chain_id"] == 1 && asset["asset"] == "pha" && asset["decimals"] == 2);
        ensure!(asset["contract"] == format!("{:#x}", test_route().asset.contract));
        ensure!(asset["min_amount"] == 1 && asset["quote_ttl_seconds"] == 900);
        ensure!(asset["quote_spread_bps"] == 0 && asset["quote_tolerance_bps"] == 100);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn client_secret_reads_are_limited_per_object_and_forgeries_cost_nothing() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let api = Api::new(AppState {
            rate_lock_quotes: Arc::new(DOLLAR_QUOTE),
            // The budget's clock stands still, so no read refills it however slowly the
            // machine answers the flood.
            client_reads: Arc::new(ManualClock::new().client_read_limiter()),
            ..api::state(pool, test_routes())
        });
        let merchant = api.merchant(&seller.key);
        let create = async || {
            let created = merchant
                .post("/v1/quotes", &pha_quote("flooded", 100))
                .await?
                .ok()?;
            let id = created["id"].as_str().context("id")?.to_owned();
            let secret = created["client_secret"]
                .as_str()
                .context("secret")?
                .to_owned();
            anyhow::Ok((id, secret))
        };
        let (flooded, genuine) = create().await?;
        let (other, other_secret) = create().await?;
        let read = |id: &str, secret: &str| api.public_get(&payer_path(id, secret));

        // A new quote's secret reads at once.
        read(&flooded, &genuine).await?.ok()?;

        // Forged secrets, well formed or not, for the quote and for made-up ids are refused
        // before the database and charge no budget: the genuine reader keeps all of its reads.
        for index in 0..2_000_u32 {
            let id = if index % 2 == 0 {
                flooded.clone()
            } else {
                format!("qt_{}", Uuid::new_v4().simple())
            };
            let secret = match index % 3 {
                0 => format!("{id}_secret_{index:064x}"),
                // The genuine secret with its last tag digit changed, or moved to another id.
                1 if id == flooded => format!(
                    "{}{}",
                    &genuine[..genuine.len() - 1],
                    if genuine.ends_with('0') { '1' } else { '0' }
                ),
                1 => genuine.replacen(flooded.as_str(), &id, 1),
                _ => format!("{id}_secret_x"),
            };
            read(&id, &secret).await?.expect(StatusCode::NOT_FOUND)?;
        }

        // A flood with the genuine secret is limited to its quote's budget of 120 a minute (one
        // read spent above), retryable once its next read refills at two a second, and does not
        // starve another quote.
        for _ in 1..120 {
            read(&flooded, &genuine).await?.ok()?;
        }
        let limited = read(&flooded, &genuine).await?;
        ensure!(limited.header("retry-after") == Some("1"), "{limited:?}");
        ensure!(limited.header("access-control-allow-origin") == Some("*"));
        limited.refused(StatusCode::TOO_MANY_REQUESTS, "rate_limit")?;
        read(&other, &other_secret).await?.ok()?;
        Ok(())
    })
    .await
}

/// A cent at $3 a token is 33⅓ ten-thousandths of one: the quote rounds up to 34.
#[tokio::test]
async fn usd_stated_amount_rounds_token_amount_up() -> Result<()> {
    support::with_database(async |database| {
        let mut seller = Seller::open(&database.app_pool, "phala-cloud").await?;
        seller.prices = Arc::new(FixedQuote(300_000_000));
        let customer = seller.customer("round-up").await?;
        let mut route = test_route();
        route.asset.decimals = 4;
        route.asset.quote_amount_decimals = 4;
        let lock = seller.quote(&customer, &route, 1).await?;
        ensure!(lock.amount_atomic.value() == U256::from(34_u64));
        ensure!(lock.credit_minor.value() == 1);
        Ok(())
    })
    .await
}

/// $10.00 at $0.0365 is 273.972602739726027398 PHA at the minimal amount; the quote asks for
/// 273.9727, and the credit stays exactly $10.00.
#[tokio::test]
async fn quoted_amount_rounds_up_to_the_routes_amount_decimals() -> Result<()> {
    support::with_database(async |database| {
        let mut seller = Seller::open(&database.app_pool, "phala-cloud").await?;
        seller.prices = Arc::new(FixedQuote(3_650_000));
        let mut route = test_route();
        route.asset.decimals = 18;
        route.asset.quote_amount_decimals = 4;
        route.merchant.max_deposit_atomic = Bounded::at(AtomicAmount::new(U256::MAX));
        let token = route.asset.contract;
        let merchant = seller.api_with(api::route_set(vec![route]));
        let created = merchant
            .post("/v1/quotes", &pha_quote("payer", 1_000))
            .await?
            .ok()?;
        ensure!(created["amount"] == 1_000);
        ensure!(created["amount_atomic"] == "273972700000000000000");
        let address = created["address"].as_str().context("address")?;
        ensure!(
            created["payment_uri"]
                == format!(
                    "ethereum:{token:#x}@1/transfer?address={address}&uint256=273972700000000000000"
                )
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn caps_are_per_account_and_mode_and_expiry_releases_them() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let first = Seller::open(pool, "phala-cloud").await?;
        let second = Seller::open(pool, "builder").await?;
        let first_customer = first.customer("first").await?;
        let second_customer = first.customer("second").await?;
        let other_customer = second.customer("other").await?;
        let route = test_route();
        let test_customer = seed::customer(pool, first.account.id, false, "tester").await?;
        let mut test_mode_route = test_route();
        test_mode_route.livemode = false;
        seed::set_treasury(pool, first.account.id, false, 1, seed::FIXTURE_TREASURY).await?;
        seed::accept_routes(pool, first.account.id, false, &[&test_mode_route]).await?;

        // One customer's open credit is capped.
        first.cap(true, None, Some(1_000), Some(100)).await?;
        let customer_lock = first.quote(&first_customer, &route, 100).await?;
        ensure!(matches!(
            first.quote(&first_customer, &route, 1).await,
            Err(RateLockError::ExposureCap {
                scope: "customer",
                ..
            })
        ));
        first.cancel(customer_lock.id).await?;
        finalize_chain_past_now(pool).await?;
        ensure!(expire(pool).await? == 1);

        // The account's open credit is capped per mode, and a test quote never uses live
        // headroom: the test cap fills first, and the live cap then still admits its own.
        first.cap(true, None, Some(100), Some(1_000)).await?;
        first.cap(false, None, Some(100), None).await?;
        first.quote(&test_customer, &test_mode_route, 100).await?;
        let expiring = first.quote(&first_customer, &route, 100).await?;
        for (customer, route) in [
            (&second_customer, &route),
            (&test_customer, &test_mode_route),
        ] {
            ensure!(matches!(
                first.quote(customer, route, 1).await,
                Err(RateLockError::ExposureCap {
                    scope: "account",
                    ..
                })
            ));
        }
        // No cap spans accounts.
        second.quote(&other_customer, &route, 1).await?;
        // Nor is the number of open quotes shared: the other account's cap is its own.
        second.cap(true, Some(1), None, None).await?;
        ensure!(matches!(
            second.quote(&other_customer, &route, 1).await,
            Err(RateLockError::QuoteCountCap(1))
        ));

        sql::execute_for(
            pool,
            "UPDATE quotes SET expires_at = now() - interval '1 second' WHERE id = $1",
            expiring.id,
        )
        .await?;
        finalize_chain_past_now(pool).await?;
        ensure!(expire(pool).await? == 1);
        let event: (Uuid, Uuid, Option<String>, Option<Uuid>) = sql::row(
            pool,
            "SELECT id, account_id, object_type, object_id FROM events \
             WHERE type = 'quote.expired'",
        )
        .await?;
        ensure!(
            event
                == (
                    topup_core::identity::event_id("quote.expired", expiring.id),
                    first.account.id,
                    Some("quote".to_owned()),
                    Some(expiring.id),
                )
        );
        // The expiry released the live headroom.
        first.quote(&second_customer, &route, 100).await?;
        ensure!(lock_status(pool, customer_lock.id).await? == "cancelled");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unpaid_lock_expires_only_once_the_finalized_chain_passes_its_window() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let customer = seller.customer("unpaid").await?;
        let lock = seller.quote(&customer, &test_route(), 100).await?;
        let expires_at = Utc::now() - chrono::Duration::minutes(5);
        sqlx::query("UPDATE quotes SET expires_at = $2 WHERE id = $1")
            .bind(lock.id)
            .bind(expires_at)
            .execute(pool)
            .await?;
        let account_key = format!("account:{}", customer.id);
        let expired = "SELECT count(*) FROM events WHERE type = 'quote.expired'";

        // The wall-clock window has closed, but the scanner has not committed a finalized block
        // past it (never, then stalled at the deadline itself): the lock stays open and reserved.
        ensure!(expire(pool).await? == 0);
        set_finalized_time(pool, expires_at).await?;
        ensure!(expire(pool).await? == 0);
        ensure!(lock_status(pool, lock.id).await? == "open");
        // Connected, and the probe prepared, up front: the probe right after the refusal is then
        // a single round trip, which reaches the server before a dropped transaction's queued
        // rollback would.
        let mut probe = sqlx::PgConnection::connect(&database.app_url).await?;
        ensure!(quote_unlocked(&mut probe, lock.id).await?);
        ensure!(matches!(
            seller.cancel(lock.id).await,
            Err(RateLockError::WindowClosed)
        ));
        // The refusal left the quote unlocked for the expiry below, which skips locked quotes.
        ensure!(
            quote_unlocked(&mut probe, lock.id).await?,
            "a refused cancel left the quote locked"
        );
        ensure!(exposure(pool, &account_key).await? == 100);
        ensure!(sql::count(pool, expired).await? == 0);

        set_finalized_time(pool, expires_at + chrono::Duration::seconds(12)).await?;
        ensure!(expire(pool).await? == 1);
        ensure!(lock_status(pool, lock.id).await? == "expired");
        ensure!(matches!(
            seller.cancel(lock.id).await,
            Err(RateLockError::NotOpen(_))
        ));
        ensure!(exposure(pool, &account_key).await? == 0);
        ensure!(sql::count(pool, expired).await? == 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn another_chains_cursor_never_expires_a_lock() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let customer = seller.customer("cross-chain").await?;
        let lock = seller.quote(&customer, &test_route(), 100).await?;
        let expires_at = Utc::now() - chrono::Duration::minutes(5);
        sqlx::query("UPDATE quotes SET expires_at = $2 WHERE id = $1")
            .bind(lock.id)
            .bind(expires_at)
            .execute(pool)
            .await?;

        // The lock is on chain 1, whose cursor is still at the deadline; chain 2 is far past it.
        set_finalized_time(pool, expires_at).await?;
        sql::execute_for(
            pool,
            "INSERT INTO cursors (chain_id, scanned_block, scanned_block_time) VALUES (2, 0, $1)",
            Utc::now(),
        )
        .await?;
        ensure!(expire(pool).await? == 0);
        ensure!(lock_status(pool, lock.id).await? == "open");
        ensure!(exposure(pool, &format!("account:{}", customer.id)).await? == 100);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn new_lock_addresses_start_after_the_agreed_checkpoint_and_reused_ones_keep_their_start()
-> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let customer = seller.customer("cursor").await?;
        let route = test_route();
        let before_cursor = seller.quote(&customer, &route, 100).await?;
        sql::execute(
            pool,
            "UPDATE chain_coverage SET through_block=1234 WHERE chain_id=1",
        )
        .await?;
        let after_cursor = seller.quote(&customer, &route, 100).await?;
        ensure!(before_cursor.address_id == after_cursor.address_id);
        sql::execute(
            pool,
            "UPDATE chain_checkpoints SET block_number=2000 WHERE chain_id=1",
        )
        .await?;
        let new_customer = seller.customer("checkpoint").await?;
        let new = seller.quote(&new_customer, &route, 100).await?;
        for (address_id, start, through) in [
            (before_cursor.address_id, 1, 0),
            (new.address_id, 2001, 2000),
        ] {
            let boundary: (i64, Option<i64>, bool, Option<i64>) = sql::row_for(
                pool,
                "SELECT created_block,dual_covered_through,backfilled,backfilled_through \
                 FROM addresses WHERE id=$1",
                address_id,
            )
            .await?;
            ensure!(
                boundary == (start, Some(through), true, Some(through)),
                "{boundary:?}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn rate_limited_creation_does_not_fetch_a_price() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        struct CountingQuote(AtomicUsize);

        #[async_trait]
        impl QuoteProvider for CountingQuote {
            async fn quote(
                &self,
                route: &RouteFile,
                deadline: tokio::time::Instant,
            ) -> Result<ValidatedQuote, Value> {
                self.0.fetch_add(1, Ordering::SeqCst);
                DOLLAR_QUOTE.quote(route, deadline).await
            }
        }

        let mut seller = Seller::open(pool, "phala-cloud").await?;
        let customer = seller.customer("limited").await?;
        let route = test_route();
        seller.limit_rate(1).await?;
        let counter = Arc::new(CountingQuote(AtomicUsize::new(0)));
        seller.prices = counter.clone();
        seller.quote(&customer, &route, 100).await?;
        // Retryable once the one creation of the last minute leaves it.
        ensure!(matches!(
            seller.quote(&customer, &route, 100).await,
            Err(RateLockError::RateLimited {
                retry_after: 1..=60
            })
        ));
        ensure!(counter.0.load(Ordering::SeqCst) == 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cancel_refuses_a_lock_whose_address_received_any_deposit() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let customer = seller.customer("paid").await?;
        let route = test_route();
        let lock = seller.quote(&customer, &route, 100).await?;
        insert_rejected_deposit(pool, &route, lock.address_id).await?;
        ensure!(matches!(
            seller.cancel(lock.id).await,
            Err(RateLockError::PendingPayment)
        ));
        ensure!(lock_status(pool, lock.id).await? == "open");
        ensure!(exposure(pool, &format!("account:{}", customer.id)).await? == 100);
        Ok(())
    })
    .await
}

/// The payer's view reports what was credited, not what was quoted: an underpayment valued at
/// spot is credited at its own amount. Its typical credit time is that of the confirmation the
/// customer's payments on the chain wait for: Base's default depth 3, then a deeper depth, `safe`,
/// and `finalized` as the customer's policy requires more; a shallower depth is refused.
#[tokio::test]
async fn the_client_view_reports_the_credit_of_a_spot_valued_underpayment() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        seller.customer("underpaid").await?;
        const BASE: u64 = 8_453;
        seed::initialize_dual_chain(pool, BASE).await?;
        seed::set_treasury(pool, seller.account.id, true, BASE, seed::FIXTURE_TREASURY).await?;
        let mut route = test_route();
        route.chain.chain_id = BASE;
        route.pricing.sequencer_uptime = Some(topup_core::price::Sequencer {
            feed: "BASE_SEQUENCER_UPTIME".into(),
            grace_s: 3600,
        });
        route.chain.confirmations = topup_core::route::default_confirmations(BASE);
        seed::accept_routes(pool, seller.account.id, true, &[&route]).await?;
        let merchant = seller.api_with(api::route_set(vec![route]));
        let mut quote = pha_quote("underpaid", 100);
        quote["chain_id"] = json!(BASE);
        let created = merchant.post("/v1/quotes", &quote).await?.ok()?;
        let quote_id = created["id"].as_str().context("id")?;
        let secret = created["client_secret"].as_str().context("client_secret")?;
        let read = || support::client_quote(&merchant.api, secret);

        let unpaid = read().await?;
        ensure!(unpaid["amount_credited"].is_null(), "{unpaid}");
        ensure!(unpaid["typical_credit_seconds"] == 7, "{unpaid}");
        let set_confirmations = |confirmations: &str| {
            let chain = json!({
                "chain_id": BASE, "confirmations": confirmations, "assets": [{"asset": "pha"}],
            });
            merchant.post("/v1/payment_settings", &json!({"chains": [chain]}))
        };
        // Weaker than the chain's floor is refused; a stricter requirement governs later quotes and
        // payments, while this quote keeps the confirmation it was issued with.
        set_confirmations("2")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        set_confirmations("finalized").await?.ok()?;
        ensure!(read().await?["typical_credit_seconds"] == 7);

        // 40 of the quoted 100 atomic units, valued at spot: 40 cents, not the quote's 100.
        let address_id = quote_address_id(pool, quote_id).await?;
        let payment = NewDeposit {
            chain_id: BASE,
            is_final: false,
            block_number: 10,
            amount_atomic: atomic(40),
            ..seed::new_deposit(address_id, 0x81)
        };
        seed::insert_deposit(pool, &payment).await?;
        let confirming = read().await?;
        ensure!(
            confirming["payment_status"] == "confirming" && confirming["amount_credited"].is_null(),
            "{confirming}"
        );
        sql::execute_for(
            pool,
            "UPDATE deposits SET state = 'credited', price_source = 'spot', credit_minor = 40, \
             valuation_at = now() WHERE address_id = $1",
            address_id,
        )
        .await?;
        let credited = read().await?;
        ensure!(
            credited["payment_status"] == "credited"
                && credited["amount"] == 100
                && credited["amount_credited"] == 40,
            "{credited}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[traced_test]
async fn a_creation_reaching_ninety_percent_of_the_account_cap_raises_an_alert() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let customer = seller.customer("exposed").await?;
        let route = test_route();
        seller.cap(true, None, Some(110), Some(110)).await?;
        seller.quote(&customer, &route, 100).await?;

        ensure!(logs_contain("TopupLockExposureNearCap"));
        ensure!(logs_contain("tags.scope=\"account\""));
        ensure!(!logs_contain("tags.scope=\"customer\""));
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_creations_never_exceed_the_shared_exposure_cap() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        const ATTEMPTS: usize = 12;
        let seller = Seller::open(pool, "phala-cloud").await?;
        seller.cap(true, None, Some(500), Some(1_000)).await?;
        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..ATTEMPTS {
            let customer = seller.customer(&format!("racer-{index}")).await?;
            let seller = seller.clone();
            tasks.spawn(async move { seller.quote(&customer, &test_route(), 100).await });
        }
        let mut successes = 0_u64;
        while let Some(joined) = tasks.join_next().await {
            match joined? {
                Ok(_) => successes += 1,
                Err(RateLockError::ExposureCap {
                    scope: "account", ..
                }) => {}
                Err(error) => anyhow::bail!("unexpected creation failure: {error}"),
            }
        }
        ensure!(successes * 100 <= 500);
        ensure!(successes == 5);
        ensure!(exposure(pool, "global").await? == 500);
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expiring_two_accounts_does_not_deadlock_with_a_concurrent_creation() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let first = seller.customer("expiring-a").await?;
        let second = seller.customer("expiring-b").await?;
        let route = test_route();
        let first_lock = seller.quote(&first, &route, 100).await?;
        let second_lock = seller.quote(&second, &route, 100).await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET expires_at = now() - interval '1 second' WHERE id = ANY($1)",
            [first_lock.id, second_lock.id],
        )
        .await?;
        finalize_chain_past_now(pool).await?;
        let (expired, created) = tokio::join!(expire(pool), seller.quote(&second, &route, 100));
        let raced = expired?;
        created?;
        // The expiry skips the second quote while the creation holds its address, and the next
        // pass closes it; nothing ever holds the first.
        ensure!(raced >= 1);
        ensure!(raced + expire(pool).await? == 2);

        ensure!(exposure(pool, &format!("account:{}", first.id)).await? == 0);
        ensure!(exposure(pool, &format!("account:{}", second.id)).await? == 100);
        ensure!(exposure(pool, &format!("product:{}", seller.account.id)).await? == 100);
        ensure!(exposure(pool, "global").await? == 100);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn expiry_skips_a_quote_whose_address_a_creation_holds_and_closes_it_next_pass() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let first = seller.customer("expiring-a").await?;
        let second = seller.customer("expiring-b").await?;
        let route = test_route();
        let first_lock = seller.quote(&first, &route, 100).await?;
        let second_lock = seller.quote(&second, &route, 100).await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET expires_at = now() - interval '1 second' WHERE id = ANY($1)",
            [first_lock.id, second_lock.id],
        )
        .await?;
        finalize_chain_past_now(pool).await?;

        let priced = locks::price(
            pool,
            &seller.prices,
            &seller.account,
            &second,
            &route,
            MinorAmount::new(100),
            tokio::time::Instant::now() + std::time::Duration::from_secs(60),
        )
        .await?;
        let mut creation = pool.begin().await?;
        locks::create_in(
            &mut creation,
            &ClientSecretKey::ephemeral(),
            &seller.account,
            &second,
            locks::Creation {
                route: &route,
                max_issued_addresses: 1000,
                priced: &priced,
                metadata: &Default::default(),
            },
        )
        .await?;
        // The creation is uncommitted: an expiry that waited for it would never return.
        let expired =
            tokio::time::timeout(std::time::Duration::from_secs(30), expire(pool)).await??;
        ensure!(expired == 1);
        ensure!(lock_status(pool, first_lock.id).await? == "expired");
        ensure!(lock_status(pool, second_lock.id).await? == "open");
        creation.commit().await?;

        ensure!(expire(pool).await? == 1);
        ensure!(lock_status(pool, second_lock.id).await? == "expired");
        ensure!(exposure(pool, &format!("account:{}", second.id)).await? == 100);
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_waits_for_an_uncommitted_deposit_to_the_lock_address() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let customer = seller.customer("racing").await?;
        let route = test_route();
        let lock = seller.quote(&customer, &route, 100).await?;

        // A scanner transaction has inserted the payment but not committed yet.
        let mut scanner = pool.begin().await?;
        insert_deposit_in(&mut scanner, lock.address_id, 0x81).await?;
        let cancel = tokio::spawn({
            let seller = seller.clone();
            async move { seller.cancel(lock.id).await }
        });
        for _ in 0..200 {
            if cancel.is_finished() || lock_waiters(pool).await? > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        ensure!(lock_waiters(pool).await? > 0);
        // Creation locks address then quote. Cancellation waiting on the address must not
        // already hold the quote, or the two operations can deadlock.
        sqlx::query("SELECT id FROM quotes WHERE id=$1 FOR UPDATE NOWAIT")
            .bind(lock.id)
            .execute(&mut *scanner)
            .await?;
        scanner.commit().await?;
        ensure!(matches!(cancel.await?, Err(RateLockError::PendingPayment)));
        ensure!(lock_status(pool, lock.id).await? == "open");
        ensure!(exposure(pool, &format!("account:{}", customer.id)).await? == 100);
        Ok(())
    })
    .await
}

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

/// Consumes a lock the way the confirm step does: a leased deposit transition with consumption.
async fn consume_lock(pool: &PgPool, quote_id: Uuid, number: u8) -> Result<()> {
    let block_time = sql::value_for(
        pool,
        "SELECT window_start+interval '1 second' FROM quotes WHERE id=$1",
        quote_id,
    )
    .await?;
    ensure!(
        try_consume_lock(pool, quote_id, number, block_time).await?
            == topup::db::ApplyTransitionResult::Applied
    );
    ensure!(lock_status(pool, quote_id).await? == "consumed");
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

async fn lock_waiters(pool: &PgPool) -> Result<i64> {
    Ok(sql::value(
        pool,
        r#"
        SELECT count(*)
        FROM pg_stat_activity
        WHERE datname = current_database()
          AND wait_event_type = 'Lock'
          AND pid <> pg_backend_pid()
        "#,
    )
    .await?)
}

/// Cancels the customer's quote `quote_id` as its API key does.
/// Whether no other transaction holds quote `id`, taken as the expiry takes quotes: `FOR UPDATE
/// SKIP LOCKED`, which returns nothing for a locked row.
async fn quote_unlocked(probe: &mut sqlx::PgConnection, id: Uuid) -> Result<bool> {
    let row: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM quotes WHERE id = $1 FOR UPDATE SKIP LOCKED")
            .bind(id)
            .fetch_optional(&mut *probe)
            .await?;
    Ok(row == Some(id))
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

async fn quote_status(pool: &PgPool, quote_id: &str) -> Result<String> {
    Ok(sql::value_for(
        pool,
        "SELECT status FROM quotes WHERE id = $1",
        topup::ids::parse(topup::ids::QUOTE, quote_id).context("quote id")?,
    )
    .await?)
}

async fn quote_address_id(pool: &PgPool, quote_id: &str) -> Result<Uuid> {
    Ok(sql::value_for(
        pool,
        "SELECT address_id FROM quotes WHERE id = $1",
        topup::ids::parse(topup::ids::QUOTE, quote_id).context("quote id")?,
    )
    .await?)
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
        let (lock, _) = locks::create(
            &self.pool,
            &self.prices,
            &ClientSecretKey::ephemeral(),
            &self.account,
            customer,
            route,
            1000,
            MinorAmount::new(cents),
            &Default::default(),
        )
        .await?;
        Ok(lock)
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

/// The path a payer's browser reads the quote at.
fn payer_path(quote_id: &str, client_secret: &str) -> String {
    format!("/v1/quotes/{quote_id}?client_secret={client_secret}")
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

/// A batched page shows the same payment as each scoped detail read, without pulling quotes or
/// payments from another tenant/mode or changing cursor direction, filters, or has_more.
#[tokio::test]
async fn quote_pages_preserve_payments_tenant_mode_and_cursor_semantics() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let route = test_route();
        let seller = Seller::open(pool, "batch-quotes").await?;

        let other = Seller::open(pool, "other-batch-quotes").await?;
        let other_customer = other.customer("shared-reference").await?;
        let foreign = other.quote(&other_customer, &route, 100).await?;
        let mut test_route = route.clone();
        test_route.livemode = false;
        seed::configure_payments(
            pool,
            seller.account.id,
            false,
            &topup::payment_config::Document::accepting([&test_route]),
        )
        .await?;
        seed::set_treasury(pool, seller.account.id, false, 1, seed::FIXTURE_TREASURY).await?;
        let test_customer =
            seed::customer(pool, seller.account.id, false, "shared-reference").await?;
        let test_lock = seller.quote(&test_customer, &test_route, 100).await?;
        let mut live = Vec::new();
        for n in 0..4 {
            let page_customer = seller.customer(&format!("page-{n}")).await?;
            let lock = seller.quote(&page_customer, &route, 100).await?;
            sqlx::query(
                "UPDATE quotes SET created_at='2026-01-01'::timestamptz + $2 * interval '1 \
                second' WHERE id=$1",
            )
            .bind(lock.id)
            .bind(n)
            .execute(&database.owner_pool)
            .await?;
            live.push(lock);
        }
        consume_lock(pool, live[0].id, 0x61).await?;
        insert_rejected_deposit(pool, &route, live[1].address_id).await?;
        sqlx::query("UPDATE deposits SET asset_contract=$2 WHERE address_id=$1")
            .bind(live[1].address_id)
            .bind(format!("{:#x}", Address::repeat_byte(0xee)))
            .execute(pool)
            .await?;
        let mut tx = database.owner_pool.begin().await?;
        let earlier = insert_deposit_in(&mut tx, live[0].address_id, 0x60).await?;
        sqlx::query("UPDATE deposits SET block_number=9,asset_contract=$2 WHERE id=$1")
            .bind(earlier)
            .bind(format!("{:#x}", route.asset.contract))
            .execute(&mut *tx)
            .await?;
        let reversed = insert_deposit_in(&mut tx, live[3].address_id, 0x68).await?;
        sqlx::query("UPDATE deposits SET state='reversed',reason=NULL WHERE id=$1")
            .bind(reversed)
            .execute(&mut *tx)
            .await?;
        let wrong_asset = insert_deposit_in(&mut tx, live[3].address_id, 0x69).await?;
        sqlx::query("UPDATE deposits SET asset_contract=$2 WHERE id=$1")
            .bind(wrong_asset)
            .bind(format!("{:#x}", Address::repeat_byte(0xee)))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        // A matching pending transfer beats an unsupported recorded payment; another quote's
        // matching pending payment must never appear on a quote with no observations.
        let mut pending = [
            (&live[1], 0x62),
            (&live[2], 0x63),
            (&foreign, 0x64),
            (&test_lock, 0x65),
            (&live[3], 0x68),
        ]
        .into_iter()
        .map(|(lock, hash)| topup::db::NewPendingTransfer {
            chain_id: 1,
            tx_hash: B256::repeat_byte(hash),
            receipt_log_index: 0,
            log_index: 0,
            block_number: 20,
            block_hash: B256::repeat_byte(0x66),
            block_time: Utc::now(),
            address_id: lock.address_id,
            asset_contract: route.asset.contract,
            from_address: Address::repeat_byte(0x67),
            amount_atomic: lock.amount_atomic,
        })
        .collect::<Vec<_>>();
        // A stale copy of the recorded unsupported transfer must not become a matching payment.
        let mut duplicate = pending[0].clone();
        duplicate.tx_hash = B256::repeat_byte(0x71);
        duplicate.block_number = 19;
        pending.push(duplicate);
        // Neither a recorded nor an unfinalized transfer of another asset belongs on this quote.
        let mut wrong_asset_pending = pending[4].clone();
        wrong_asset_pending.tx_hash = B256::repeat_byte(0x6a);
        wrong_asset_pending.asset_contract = Address::repeat_byte(0xee);
        pending.push(wrong_asset_pending);
        topup::db::commit_head_scan(pool, 1, 19, 21, &pending).await?;
        let merchant = seller.api();
        let get = async |path: String| merchant.get(&path).await?.ok();
        let all = get("/v1/quotes".to_owned()).await?;
        let rows = all["data"].as_array().context("quote data")?;
        ensure!(rows.len() == 4 && all["has_more"] == false, "{all}");
        for (row, lock) in rows.iter().zip(live.iter().rev()) {
            let detail = get(format!("/v1/quotes/{}", locks::quote_id(lock.id))).await?;
            ensure!(
                row == &detail,
                "batched and detail payment differ: {row}, {detail}"
            );
        }
        ensure!(rows[0]["payment"].is_null());
        ensure!(
            rows[1]["payment"]["status"] == "seen" && rows[1]["payment"]["matches_quote"] == true
        );
        ensure!(
            rows[2]["payment"]["status"] == "seen" && rows[2]["payment"]["matches_quote"] == true
        );
        ensure!(
            rows[2]["payment"]["tx_hash"] == format!("{:#x}", B256::repeat_byte(0x62)),
            "pending duplicate selected: {}",
            rows[2]
        );
        ensure!(rows[3]["payment"]["status"] == "recorded");
        ensure!(
            rows[3]["payment"]["tx_hash"] == format!("{:#x}", B256::repeat_byte(0x61)),
            "consumed_by priority lost: {}",
            rows[3]
        );
        let first = get("/v1/quotes?limit=2".to_owned()).await?;
        ensure!(first["has_more"] == true && first["data"] == json!(rows[..2]));
        let next = get(format!(
            "/v1/quotes?limit=2&starting_after={}",
            locks::quote_id(live[2].id)
        ))
        .await?;
        ensure!(next["has_more"] == false && next["data"] == json!(rows[2..]));
        let before = get(format!(
            "/v1/quotes?limit=2&ending_before={}",
            locks::quote_id(live[1].id)
        ))
        .await?;
        ensure!(before["has_more"] == false && before["data"] == first["data"]);
        let completed = get("/v1/quotes?status=complete".to_owned()).await?;
        ensure!(completed["data"] == json!([rows[3]]));
        for id in [foreign.id, test_lock.id] {
            let path = format!("/v1/quotes?starting_after={}", locks::quote_id(id));
            merchant.get(&path).await?.expect(StatusCode::BAD_REQUEST)?;
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn exhausted_database_snapshot_budget_returns_retryable_price_unavailable() -> Result<()> {
    exhausted_snapshot_budget(topup::db::daily_budgets::QUOTE_SNAPSHOTS_PER_DAY).await
}

#[tokio::test]
async fn configured_snapshot_budget_returns_price_unavailable_before_rpc() -> Result<()> {
    for limit in [1, 150] {
        exhausted_snapshot_budget(limit).await?;
    }
    Ok(())
}

async fn exhausted_snapshot_budget(limit: i32) -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let mut route = test_route();
        route.pricing.mode = PricingMode::Stablecoin;
        route.asset.symbol = "usdc".into();
        route.pricing.primary.clear();
        route.pricing.check.clear();
        route.pricing.fx.clear();
        route.pricing.sources = vec![Source::Chainlink {
            feed: "USDC_USD".into(),
            chain_id: 1,
            observation_chain_id: None,
        }];
        route.validate()?;
        seed::accept_routes(pool, seller.account.id, true, &[&route]).await?;
        sql::execute_for(
            pool,
            "INSERT INTO daily_budgets(day,name,used) \
             VALUES ((now() AT TIME ZONE 'UTC')::date,'price:1',$1)",
            limit,
        )
        .await?;
        let node = Node::start().await?;
        let routes = RouteSet::with_rpc(vec![route], node.serving(1000).await?)
            .and_then(|routes| routes.with_daily_budgets(topup::hints::HINTS_PER_DAY, limit))
            .map_err(anyhow::Error::msg)?;
        let routes = Arc::new(routes);
        let runtimes = locks::pricing::PricingRuntime::build_all(&routes, pool.clone())
            .map_err(anyhow::Error::msg)?;
        let merchant = Seller {
            prices: Arc::new(locks::ConfiguredQuoteProvider::from_runtimes(runtimes)),
            ..seller
        }
        .api_with(routes);
        let mut quote = pha_quote("payer", 100);
        quote["asset"] = json!("usdc");
        let refused = merchant.post("/v1/quotes", &quote).await?;
        refused.refused(StatusCode::SERVICE_UNAVAILABLE, "price_unavailable")?;
        ensure!(sql::count(pool, "SELECT count(*) FROM quotes").await? == 0);
        let used = "SELECT used FROM daily_budgets WHERE name='price:1'";
        ensure!(sql::value::<i32>(pool, used).await? == limit);
        ensure!(
            node.requests.load(Ordering::SeqCst) == 1,
            "the exhausted budget must refuse before any price RPC"
        );
        Ok(())
    })
    .await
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

#[tokio::test]
async fn permanent_chain_capacity_counts_closed_history_and_returns_same_nonretryable_error()
-> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "capacity merchant").await?;
        let existing = seller.customer("existing").await?;
        let first = seller.quote(&existing, &test_route(), 100).await?;
        let customer = seller.customer("historical").await?;
        for number in 1..7 {
            let address = NewAddress::of(customer.id, number);
            seed::insert_address(pool, &address).await?;
        }
        let closed = "SELECT count(*) FROM quotes WHERE status='cancelled'";
        ensure!(sql::count(pool, closed).await? == 6);
        let node = Node::start().await?;
        let routes = RouteSet::with_rpc(vec![test_route()], node.serving(7).await?);
        let routes = Arc::new(routes.map_err(anyhow::Error::msg)?);
        let merchant = seller.api_with(routes.clone());

        // A customer who already has an address keeps getting quotes to it.
        let quote = merchant
            .post("/v1/quotes", &pha_quote("existing", 100))
            .await?
            .ok()?;
        ensure!(quote["address"] == format!("{:#x}", first.address));
        ensure!(quote["deposit_address_version"] == 1);
        for (path, body) in address_issuances() {
            let full = merchant.post(path, &body).await?;
            ensure!(full.header("retry-after").is_none(), "{path}");
            let error =
                full.refused(StatusCode::UNPROCESSABLE_ENTITY, "address_capacity_reached")?;
            ensure!(error["type"] == "invalid_request_error");
        }
        ensure!(sql::count(pool, "SELECT count(*) FROM addresses").await? == 7);
        ensure!(sql::count(pool, "SELECT count(*) FROM quotes").await? == 8);

        // Closed quotes still keep their recipients hot.
        let metrics = topup::observability::metrics::render_chain_reads(pool, &routes).await?;
        for sample in [
            "topup_issued_addresses{chain_id=\"1\"} 7",
            "topup_issued_address_cap{chain_id=\"1\"} 7",
            "topup_hot_addresses{chain_id=\"1\"} 7",
            "topup_hot_addresses_budget{chain_id=\"1\"} 2000",
            "topup_address_issuances_24h{chain_id=\"1\"} 7",
            "topup_address_issuances_24h_budget{chain_id=\"1\"} 50",
        ] {
            ensure!(metrics.contains(sample), "{sample}: {metrics}");
        }
        let in_two_days = Utc::now() + chrono::Duration::days(2);
        let later =
            topup::observability::metrics::render_chain_reads_at(pool, &routes, in_two_days)
                .await?;
        ensure!(later.contains("topup_hot_addresses{chain_id=\"1\"} 0"));
        ensure!(later.contains("topup_address_issuances_24h{chain_id=\"1\"} 0"));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn routed_chain_not_ready_returns_chain_unavailable_for_both_issuance_paths() -> Result<()> {
    support::with_database(async |database| {
        let seller = Seller::open(&database.app_pool, "unready merchant").await?;
        let unreachable = ethereum(EvmClient::new("http://127.0.0.1:1")?, 1000);
        let routes = RouteSet::with_rpc(vec![test_route()], unreachable);
        let merchant = seller.api_with(Arc::new(routes.map_err(anyhow::Error::msg)?));
        for (path, body) in address_issuances() {
            let unready = merchant.post(path, &body).await?;
            ensure!(unready.header("retry-after") == Some("30"), "{path}");
            unready.refused(StatusCode::SERVICE_UNAVAILABLE, "chain_unavailable")?;
        }
        Ok(())
    })
    .await
}

/// Concurrent quotes share one network and cut even a consumed window. Reversal must keep
/// that cut, and replacements retain exposure until complete chain coverage.
#[tokio::test]
async fn fixed_address_quotes_replace_windows_without_issuing_more_addresses() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "fixed quotes").await?;
        let customer = seller.customer("fixed").await?;
        let route = test_route();
        let first = seller.quote(&customer, &route, 100).await?;
        ensure!(first.deposit_address_id.is_some() && first.deposit_address_version == Some(1));
        let canonical_time = first.window_start + chrono::Duration::seconds(30);
        ensure!(
            try_consume_lock(pool, first.id, 0x19, canonical_time).await?
                == topup::db::ApplyTransitionResult::Applied
        );
        let (second, third) = tokio::try_join!(
            seller.quote(&customer, &route, 100),
            seller.quote(&customer, &route, 100)
        )?;
        ensure!(first.address_id == second.address_id && second.address_id == third.address_id);
        let count: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM addresses WHERE account_id=$1",
            seller.account.id,
        )
        .await?;
        ensure!(count == 1, "quotes grew the watched address set");
        type Window = (
            Uuid,
            chrono::DateTime<Utc>,
            chrono::DateTime<Utc>,
            Option<Uuid>,
            bool,
        );
        let windows: Vec<Window> = sqlx::query_as(
            "SELECT id,window_start,expires_at,replaced_by,exposure_reserved FROM quotes \
                WHERE customer_id=$1 ORDER BY window_start,expires_at,id",
        )
        .bind(customer.id)
        .fetch_all(pool)
        .await?;
        ensure!(windows.len() == 3);
        let original = windows
            .iter()
            .find(|q| q.0 == first.id)
            .context("original")?;
        ensure!(original.3.is_some(), "consumed window was not cut");
        let mut replacements = windows
            .iter()
            .filter(|q| q.0 != first.id)
            .collect::<Vec<_>>();
        replacements.sort_by_key(|q| q.3.is_none());
        ensure!(
            original.2 >= canonical_time,
            "replacement excluded its consuming payment"
        );
        ensure!(
            original.2 == replacements[0].1,
            "replacement windows overlap"
        );
        ensure!(replacements[0].2 == replacements[1].1);
        ensure!(
            replacements.iter().all(|q| q.4),
            "replacement released exposure early"
        );
        let quote_on_deposit: Option<Uuid> = sql::value_for(
            pool,
            "SELECT quote_id FROM deposits WHERE address_id=$1",
            first.address_id,
        )
        .await?;
        ensure!(quote_on_deposit == Some(first.id));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn consumption_rechecks_a_window_cut_after_the_candidate_was_read() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "window race").await?;
        let customer = seller.customer("racing").await?;
        let route = test_route();
        let first = seller.quote(&customer, &route, 100).await?;
        let canonical_time = first.window_start + chrono::Duration::seconds(5);
        let replacement = seller.quote(&customer, &route, 100).await?;
        use topup::db::ApplyTransitionResult::{Applied, LockUnavailable};
        ensure!(try_consume_lock(pool, first.id, 0x21, canonical_time).await? == LockUnavailable);
        ensure!(
            try_consume_lock(pool, replacement.id, 0x22, replacement.window_start).await?
                == LockUnavailable
        );
        ensure!(
            try_consume_lock(pool, replacement.id, 0x23, replacement.expires_at).await? == Applied
        );
        ensure!(
            try_consume_lock(pool, replacement.id, 0x24, canonical_time).await? == LockUnavailable
        );
        Ok(())
    })
    .await
}

fn stablecoin_test_routes() -> Vec<RouteFile> {
    let config = topup::config::Config::parse(include_str!(
        "../../../../deploy/environments/phala-network/production/topup-okms/topup.yaml"
    ))
    .unwrap();
    config
        .routes
        .into_iter()
        .take(2)
        .map(|mut route| {
            let fixture = test_route();
            route.chain = fixture.chain;
            route.merchant = fixture.merchant;
            route.asset.decimals = 2;
            route.asset.quote_amount_decimals = 2;
            route
        })
        .collect()
}

#[tokio::test]
async fn stablecoin_replacements_discount_customer_amount_but_keep_account_and_count_caps()
-> Result<()> {
    support::with_database(async |db| {
        let pool = &db.app_pool;
        let seller = Seller::open(pool, "stable replacement").await?;
        let customer = seller.customer("payer").await?;
        let routes = stablecoin_test_routes();
        let route = &routes[0];
        seed::configure_payments(
            pool,
            seller.account.id,
            true,
            &topup::payment_config::Document::accepting(routes.iter()),
        )
        .await?;
        seller
            .cap(true, None, Some(2_000_000), Some(1_000_000))
            .await?;
        let first = seller.quote(&customer, route, 600_000).await?;
        let second = seller.quote(&customer, route, 600_000).await?;
        let rows: Vec<(Uuid, Option<String>, Option<Uuid>, bool)> = sqlx::query_as(
            "SELECT id,pricing_mode,replaced_by,exposure_reserved FROM quotes WHERE \
                customer_id=$1 ORDER BY id",
        )
        .bind(customer.id)
        .fetch_all(pool)
        .await?;
        ensure!(
            rows.len() == 2
                && rows
                    .iter()
                    .all(|row| row.1.as_deref() == Some("stablecoin") && row.3)
        );
        ensure!(rows.iter().find(|row| row.0 == first.id).unwrap().2 == Some(second.id));
        sql::execute_for(
            pool,
            "UPDATE quotes SET pricing_mode=pricing_mode WHERE id=$1",
            first.id,
        )
        .await?;
        for changed in [Some("spot"), None] {
            ensure!(
                sqlx::query("UPDATE quotes SET pricing_mode=$2 WHERE id=$1")
                    .bind(first.id)
                    .bind(changed)
                    .execute(pool)
                    .await
                    .is_err()
            );
        }
        seller
            .cap(true, None, Some(1_500_000), Some(1_000_000))
            .await?;
        ensure!(matches!(
            seller.quote(&customer, route, 600_000).await,
            Err(RateLockError::ExposureCap {
                scope: "account",
                ..
            })
        ));
        seller
            .cap(true, Some(2), Some(2_000_000), Some(1_000_000))
            .await?;
        ensure!(matches!(
            seller.quote(&customer, route, 600_000).await,
            Err(RateLockError::QuoteCountCap(2))
        ));
        let replaced: Option<Uuid> = sql::value_for(
            pool,
            "SELECT replaced_by FROM quotes WHERE id=$1",
            second.id,
        )
        .await?;
        ensure!(
            replaced.is_none(),
            "failed creations must roll back their window cuts"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn cancel_requested_stablecoin_quote_allows_another_token_under_customer_cap() -> Result<()> {
    support::with_database(async |db| {
        let pool = &db.app_pool;
        let seller = Seller::open(pool, "token switch").await?;
        let customer = seller.customer("payer").await?;
        let routes = stablecoin_test_routes();
        seed::configure_payments(
            pool,
            seller.account.id,
            true,
            &topup::payment_config::Document::accepting(routes.iter()),
        )
        .await?;
        seller
            .cap(true, None, Some(2_000_000), Some(1_000_000))
            .await?;
        let first = seller.quote(&customer, &routes[0], 600_000).await?;
        let cancelled = locks::cancel(
            pool,
            &topup::routes::RouteSet::new(routes.clone()).unwrap(),
            Scope::new(seller.account.id, true),
            &Actor::system("test"),
            first.id,
        )
        .await?;
        ensure!(cancelled.cancel_requested_at.is_some());
        let second = seller.quote(&customer, &routes[1], 600_000).await?;
        ensure!(first.route != second.route);
        let reserved: String = sql::value_for(
            pool,
            "SELECT sum(credit_minor)::text FROM quotes WHERE customer_id=$1 AND exposure_reserved",
            customer.id,
        )
        .await?;
        ensure!(
            reserved == "1200000",
            "account reservations must retain both payments"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn spot_and_legacy_null_quotes_remain_in_customer_amount() -> Result<()> {
    support::with_database(async |db| {
        let pool = &db.app_pool;
        let seller = Seller::open(pool, "conservative exposure").await?;
        let customer = seller.customer("spot payer").await?;
        seller
            .cap(true, None, Some(2_000_000), Some(1_000_000))
            .await?;
        let first = seller.quote(&customer, &test_route(), 600_000).await?;
        ensure!(matches!(
            seller.quote(&customer, &test_route(), 600_000).await,
            Err(RateLockError::ExposureCap {
                scope: "customer",
                ..
            })
        ));
        let mode: Option<String> = sql::value_for(
            pool,
            "SELECT pricing_mode FROM quotes WHERE id=$1",
            first.id,
        )
        .await?;
        ensure!(mode.as_deref() == Some("spot"));
        let legacy_customer = seller.customer("legacy payer").await?;
        let old = seed::insert_address(
            pool,
            &NewAddress {
                address: Address::repeat_byte(0xc2),
                ..NewAddress::of(legacy_customer.id, 0xc1)
            },
        )
        .await?;
        let old_quote = old.quote_id.context("legacy quote")?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET status='open',closed_at=NULL,exposure_reserved=true,\
            credit_minor=600000,expires_at=now()+interval '1 hour',\
            cancel_requested_at=now() WHERE id=$1",
            old_quote,
        )
        .await?;
        ensure!(
            sqlx::query("UPDATE quotes SET pricing_mode='stablecoin' WHERE id=$1")
                .bind(old_quote)
                .execute(pool)
                .await
                .is_err(),
            "NULL history must stay immutable"
        );
        ensure!(matches!(
            seller.quote(&legacy_customer, &test_route(), 600_000).await,
            Err(RateLockError::ExposureCap {
                scope: "customer",
                ..
            })
        ));
        Ok(())
    })
    .await
}
