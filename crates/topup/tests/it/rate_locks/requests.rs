//! Quotes as merchants and payers see them.

use super::*;

#[tokio::test]
async fn a_created_quote_is_replayed_by_its_key_and_read_with_its_secret() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        seller.customer("payer").await?;
        // The creation spends the customer's rate, which holds back neither replays nor reads.
        seller.limit_rate(1).await?;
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

/// A pause of the route refuses new quotes only: the merchant still reads and cancels the ones it
/// has. The quotes are one customer's, so they share an address.
#[tokio::test]
async fn an_unpaid_quote_is_canceled_once_the_chain_is_covered() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seller = Seller::open(pool, "phala-cloud").await?;
        let route = test_route().route;
        let merchant = seller.api();
        let create = async || {
            let created = merchant
                .post("/v1/quotes", &pha_quote("payer", 100))
                .await?
                .ok()?;
            anyhow::Ok(created["id"].as_str().context("id")?.to_owned())
        };
        let cancel = |id: &str| merchant.post(&format!("/v1/quotes/{id}/cancel"), &Value::Null);

        let unpaid = create().await?;
        sql::execute_for(
            pool,
            "INSERT INTO route_pauses (route, paused_scopes) VALUES ($1, ARRAY['quotes'])",
            &route,
        )
        .await?;
        let read = merchant.get(&format!("/v1/quotes/{unpaid}")).await?.ok()?;
        ensure!(read["status"] == "open", "{read}");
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
        sql::execute_for(pool, "DELETE FROM route_pauses WHERE route = $1", &route).await?;

        // A quote whose fixed customer address already received funds is no longer unpaid.
        let paid = create().await?;
        let paid_address = quote_address_id(pool, &paid).await?;
        insert_rejected_deposit(pool, &test_route(), paid_address).await?;
        let refused = cancel(&paid).await?;
        refused.refused(StatusCode::BAD_REQUEST, "quote_payment_received")?;
        ensure!(quote_status(pool, &paid).await? == "open");

        // An unpaid quote whose payment window has closed stays open until chain-time expiry,
        // and can no longer be canceled.
        let lapsed = create().await?;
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
        // Open quotes use up the caps, which the config states whole.
        for _ in 0..2 {
            let quote = pha_quote("payer", 100);
            merchant.post("/v1/quotes", &quote).await?.ok()?;
        }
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

async fn quote_status(pool: &PgPool, quote_id: &str) -> Result<String> {
    sql::value_for(
        pool,
        "SELECT status FROM quotes WHERE id = $1",
        topup::ids::parse(topup::ids::QUOTE, quote_id).context("quote id")?,
    )
    .await
}

async fn quote_address_id(pool: &PgPool, quote_id: &str) -> Result<Uuid> {
    sql::value_for(
        pool,
        "SELECT address_id FROM quotes WHERE id = $1",
        topup::ids::parse(topup::ids::QUOTE, quote_id).context("quote id")?,
    )
    .await
}

/// The path a payer's browser reads the quote at.
fn payer_path(quote_id: &str, client_secret: &str) -> String {
    format!("/v1/quotes/{quote_id}?client_secret={client_secret}")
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
