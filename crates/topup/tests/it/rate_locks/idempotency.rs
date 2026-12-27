//! Repeated and concurrent quote requests under one idempotency key.

use super::*;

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
