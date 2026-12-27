//! Caps on the credit and the count of open quotes.

use super::*;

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
            ensure!(!full.headers.contains_key("retry-after"), "{path}");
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

fn stablecoin_test_routes() -> Vec<RouteFile> {
    let config = topup::config::Config::parse(include_str!(
        "../../../../../deploy/environments/phala-network/production/topup-okms/topup.yaml"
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
