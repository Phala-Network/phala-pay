//! A quote's price, window, address, expiry and cancellation.

use super::*;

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
