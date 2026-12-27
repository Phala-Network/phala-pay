//! The account's own settings through the API: its payment settings (docs/design/payment-settings.md),
//! which accept nothing until configured, bound the merchant's terms, and feed `GET /v1/config`;
//! and the merchant's own `quotes` pause, which never lifts the operator's.

use std::sync::Arc;

use alloy_primitives::U256;
use anyhow::{Context, Result, ensure};
use axum::http::StatusCode;
use serde_json::{Value, json};
use topup::routes::RouteSet;
use topup_core::money::AtomicAmount;
use topup_core::route::{Confirmations, RouteFile};

use crate::support::api::{self, Api, Merchant};
use crate::support::routes;
use crate::support::seed::{self, NewAccount};
use crate::support::sql;
use crate::support::with_database;

const TEST_CHAIN: u64 = 11_155_111;

#[tokio::test]
async fn a_new_account_accepts_nothing_until_it_configures_its_payment_settings() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let settings = fixture.live.get("/v1/payment_settings").await?.ok()?;
        ensure!(settings["status"] == "unconfigured" && settings["chains"] == json!([]));
        ensure!(
            settings["available"][0]["status"] == "not_configured",
            "{settings}"
        );
        ensure!(settings["available"][0]["assets"][0]["accepted"] == false);
        ensure!(fixture.config_assets().await?.is_empty());
        ensure!(fixture.quote_error().await? == "asset_not_accepted");
        fixture
            .live
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-42"}),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "asset_not_accepted")?;

        // Accepting the asset offers it with the merchant's terms, within the route's bounds.
        let terms = json!({
            "chains": [
                {
                    "chain_id": 1,
                    "confirmations": "12",
                    "assets": [{"asset": "pha", "quote_spread_bps": 100}],
                },
            ],
        });
        let settings = fixture
            .live
            .post("/v1/payment_settings", &terms)
            .await?
            .ok()?;
        ensure!(settings["status"] == "configured", "{settings}");
        ensure!(
            settings["chains"]
                == json!([
                    {
                        "chain_id": 1,
                        "confirmations": "12",
                        "assets": [
                            {
                                "asset": "pha",
                                "quote_ttl_seconds": null,
                                "quote_spread_bps": 100,
                                "quote_tolerance_bps": null,
                                "min_amount": null,
                                "min_deposit_atomic": null,
                                "max_deposit_atomic": null,
                                "min_refund_atomic": null,
                            },
                        ],
                    },
                ]),
            "{settings}"
        );
        ensure!(settings["available"][0]["status"] == "active");
        let assets = fixture.config_assets().await?;
        ensure!(assets.len() == 1, "{assets:?}");
        ensure!(assets[0]["confirmations"] == "12" && assets[0]["typical_credit_seconds"] == 150);
        ensure!(assets[0]["quote_spread_bps"] == 100 && assets[0]["quote_ttl_seconds"] == 900);
        ensure!(fixture.quote_error().await? == "price_unavailable");

        // Each change is one revision and one `payment_settings.updated` in the key's mode, with
        // what changed; a repeat writes nothing.
        let revision = settings["revision"].clone();
        let repeated = fixture
            .live
            .post("/v1/payment_settings", &terms)
            .await?
            .ok()?;
        ensure!(repeated["revision"] == revision);
        let changed = fixture
            .live
            .post(
                "/v1/payment_settings",
                &json!({"chains": [{"chain_id": 1, "assets": [{"asset": "pha"}]}]}),
            )
            .await?
            .ok()?;
        ensure!(changed["revision"] != revision);
        let events: Vec<(bool, Value)> = sqlx::query_as(
            "SELECT livemode, data FROM events \
                 WHERE account_id = $1 AND type = 'payment_settings.updated' ORDER BY created, id",
        )
        .bind(fixture.account.id)
        .fetch_all(pool)
        .await?;
        ensure!(events.len() == 2 && events.iter().all(|(livemode, _)| *livemode));
        ensure!(events[0].1["previous_attributes"]["status"] == "unconfigured");
        ensure!(events[1].1["previous_attributes"]["chains"][0]["confirmations"] == "12");
        ensure!(fixture.config_assets().await?[0]["confirmations"] == "2");

        // `[]` accepts nothing again.
        let cleared = fixture
            .live
            .post("/v1/payment_settings", &json!({"chains": []}))
            .await?
            .ok()?;
        ensure!(cleared["status"] == "configured");
        ensure!(fixture.config_assets().await?.is_empty());
        ensure!(fixture.quote_error().await? == "asset_not_accepted");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn payment_settings_are_validated_against_the_catalog_and_its_bounds() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let asset = |extra: Value| {
            let mut asset = json!({"asset": "pha"});
            if let (Some(asset), Some(extra)) = (asset.as_object_mut(), extra.as_object()) {
                asset.extend(extra.clone());
            }
            json!({"chains": [{"chain_id": 1, "assets": [asset]}]})
        };
        for (request, param, message) in [
            (
                json!({"chains": [{"chain_id": TEST_CHAIN, "assets": [{"asset": "pha"}]}]}),
                "chains[0][chain_id]",
                "not a chain of the key's mode",
            ),
            (
                json!({"chains": [{"chain_id": 1, "assets": [{"asset": "usdc"}]}]}),
                "chains[0][assets][0][asset]",
                "routed: pha",
            ),
            (
                json!({"chains": [{"chain_id": 1, "assets": [{"asset": "pha"}]},
                                      {"chain_id": 1, "assets": [{"asset": "pha"}]}]}),
                "chains[1][chain_id]",
                "once",
            ),
            (
                json!({
                    "chains": [
                        {
                            "chain_id": 1,
                            "assets": [{"asset": "pha"}, {"asset": "pha"}],
                        },
                    ],
                }),
                "chains[0][assets][1][asset]",
                "once",
            ),
            (
                json!({"chains": [{"chain_id": 1, "assets": []}]}),
                "chains[0][assets]",
                "at least one",
            ),
            // Weaker than the floor, of another chain family, or malformed.
            (
                json!({
                    "chains": [
                        {
                            "chain_id": 1,
                            "confirmations": "1",
                            "assets": [{"asset": "pha"}],
                        },
                    ],
                }),
                "chains[0][confirmations]",
                "floor",
            ),
            (
                json!({
                    "chains": [
                        {
                            "chain_id": 1,
                            "confirmations": "safe",
                            "assets": [{"asset": "pha"}],
                        },
                    ],
                }),
                "chains[0][confirmations]",
                "Ethereum",
            ),
            (
                json!({
                    "chains": [
                        {
                            "chain_id": 1,
                            "confirmations": "02",
                            "assets": [{"asset": "pha"}],
                        },
                    ],
                }),
                "chains[0][confirmations]",
                "depth",
            ),
            // Outside the route's bounds.
            (
                asset(json!({"quote_spread_bps": 600})),
                "chains[0][assets][0][quote_spread_bps]",
                "between 0 and 500",
            ),
            (
                asset(json!({"quote_ttl_seconds": 10})),
                "chains[0][assets][0][quote_ttl_seconds]",
                "between 30 and 3600",
            ),
            (
                asset(json!({"min_amount": 50})),
                "chains[0][assets][0][min_amount]",
                "between 100",
            ),
            (
                asset(json!({"min_refund_atomic": "1"})),
                "chains[0][assets][0][min_refund_atomic]",
                "between 20 and 20",
            ),
            (
                asset(json!({"max_deposit_atomic": "1e3"})),
                "chains[0][assets][0][max_deposit_atomic]",
                "decimal string",
            ),
            // Terms that cannot be used together.
            (
                asset(json!({"min_deposit_atomic": "200000000000000000000000",
                                 "max_deposit_atomic": "100"})),
                "chains[0][assets][0]",
                "min_deposit_atomic exceeds max_deposit_atomic",
            ),
            (
                json!({"quote_creations_per_customer_per_minute": 61}),
                "quote_creations_per_customer_per_minute",
                "between 1 and 60",
            ),
        ] {
            let body = fixture
                .live
                .post("/v1/payment_settings", &request.clone())
                .await?
                .expect(StatusCode::BAD_REQUEST)?
                .body;
            ensure!(body["error"]["param"] == param, "{request}: {body}");
            ensure!(
                body["error"]["message"]
                    .as_str()
                    .is_some_and(|text| text.contains(message)),
                "{request}: {body}"
            );
        }
        let settings = fixture.live.get("/v1/payment_settings").await?.ok()?;
        ensure!(
            settings["status"] == "unconfigured",
            "nothing was written: {settings}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_chain_is_offered_only_with_both_its_settings_and_a_treasury() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        // The test mode's chain is configured, but has no treasury yet.
        let test_key = seed::create_api_key(pool, fixture.account.id, false).await?;
        let settings = fixture
            .api
            .merchant(&test_key)
            .post(
                "/v1/payment_settings",
                &json!({"chains": [{"chain_id": TEST_CHAIN, "assets": [{"asset": "pha"}]}]}),
            )
            .await?
            .ok()?;
        ensure!(settings["livemode"] == false);
        ensure!(
            settings["available"][0]["status"] == "treasury_not_set",
            "{settings}"
        );
        let config = fixture
            .api
            .merchant(&test_key)
            .get("/v1/config")
            .await?
            .ok()?;
        ensure!(config["assets"] == json!([]), "{config}");
        fixture
            .api
            .merchant(&test_key)
            .post(
                "/v1/quotes",
                &json!({"client_reference_id": "team-42", "amount": 1000, "currency": "usd",
                           "chain_id": TEST_CHAIN, "asset": "pha"}),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "treasury_not_set")?;

        // With a treasury the chain is active; the live mode's settings are untouched.
        seed::set_treasury(
            pool,
            fixture.account.id,
            false,
            TEST_CHAIN,
            seed::FIXTURE_TREASURY,
        )
        .await?;
        let settings = fixture
            .api
            .merchant(&test_key)
            .get("/v1/payment_settings")
            .await?
            .ok()?;
        ensure!(settings["available"][0]["status"] == "active", "{settings}");
        let config = fixture
            .api
            .merchant(&test_key)
            .get("/v1/config")
            .await?
            .ok()?;
        ensure!(config["assets"][0]["chain_id"] == TEST_CHAIN, "{config}");
        ensure!(fixture.config_assets().await?.is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_account_has_no_confirmation_policies_any_more() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool).await?;
        let account = fixture.live.get("/v1/account").await?.ok()?;
        ensure!(account.get("confirmation_policies").is_none(), "{account}");
        fixture
            .live
            .post(
                "/v1/account",
                &json!({"confirmation_policies": [{"chain_id": 1, "confirmations": "12"}]}),
            )
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        Ok(())
    })
    .await
}

/// Historical legacy revisions continue to govern bound deposits after the account changes.
#[tokio::test]
async fn legacy_revisions_keep_the_terms_of_their_bound_deposits() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        sqlx::query("UPDATE accounts SET contact = $2, due_diligence = $3 WHERE id = $1")
            .bind(fixture.account.id)
            .bind(json!({"name": "Merchant", "email": "security@merchant.example"}))
            .bind(json!({"reference": "DD-1", "reviewed_at": "2026-10-01", "reviewed_by": "ops"}))
            .execute(&database.owner_pool)
            .await?;
        let route = fixture
            .routes
            .current_in(true)
            .next()
            .context("live route")?;
        let (_, deposit) = seed_payment(pool, fixture.account.id, route, 0x35).await?;
        let mut document = topup::payment_config::Document::accepting_all(&fixture.routes, true);
        document
            .chains
            .first_mut()
            .context("accepted chain")?
            .confirmations = Some(Confirmations::Depth(12));
        let legacy = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO payment_settings_revisions \
                 (id, account_id, livemode, kind, document, created_by) \
                 VALUES ($1, $2, true, 'legacy', $3, 'system')",
        )
        .bind(legacy)
        .bind(fixture.account.id)
        .bind(sqlx::types::Json(&document))
        .execute(&database.owner_pool)
        .await?;
        sqlx::query("UPDATE deposits SET settings_revision_id = $2 WHERE id = $1")
            .bind(deposit)
            .bind(legacy)
            .execute(&database.owner_pool)
            .await?;
        fixture.accept_the_live_route().await?;
        let mut connection = pool.acquire().await?;
        let binding = topup::payment_config::deposit_binding(&mut connection, deposit).await?;
        ensure!(
            binding
                == topup::payment_config::Binding::Revision {
                    id: legacy,
                    document
                }
        );
        let terms = topup::payment_config::deposit_terms(&mut connection, &fixture.routes, deposit)
            .await?
            .context("the legacy revision accepts the deposit")?;
        ensure!(terms.confirmations == Confirmations::Depth(12));
        let path = format!("/v1/admin/accounts/{}", fixture.account.public_id);
        let account = fixture.api.admin_get(&path).await?.ok()?;
        let settings = account["payment_settings"]
            .as_object()
            .context("payment settings")?;
        ensure!(
            settings.len() == 2 && settings.contains_key("live") && settings.contains_key("test")
        );
        Ok(())
    })
    .await
}

/// Two writes of one account and mode apply one after the other: the second waits for the
/// first's commit and then reads the revision it wrote (design §4, §7).
#[tokio::test]
async fn concurrent_payment_settings_writes_apply_one_after_the_other() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let scope = topup::tenancy::Scope::new(fixture.account.id, true);
        // Queue two real POSTs behind a recorder's state lock, in a known order.
        let mut recorder = pool.begin().await?;
        topup::payment_config::load_for_share(&mut recorder, scope).await?;
        let post = |document: Value| {
            let live = fixture.live.clone();
            tokio::spawn(async move { live.post("/v1/payment_settings", &document).await?.ok() })
        };
        let first = post(json!({"chains": [{"chain_id": 1,
                                                 "assets": [{"asset": "pha"}]}]}));
        wait_for_settings_writers(&database.owner_pool, 1).await?;
        let second = post(json!({"chains": []}));
        wait_for_settings_writers(&database.owner_pool, 2).await?;
        recorder.commit().await?;
        let settings = tokio::time::timeout(std::time::Duration::from_secs(5), first).await???;
        ensure!(settings["chains"][0]["chain_id"] == 1, "{settings}");
        let settings = tokio::time::timeout(std::time::Duration::from_secs(5), second).await???;
        ensure!(settings["chains"] == json!([]), "{settings}");
        let current = fixture.live.get("/v1/payment_settings").await?.ok()?;
        ensure!(current["revision"] == settings["revision"], "{current}");
        ensure!(current["chains"] == json!([]), "{current}");
        let events: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM events WHERE account_id = $1 AND livemode \
                 AND type = 'payment_settings.updated'",
            fixture.account.id,
        )
        .await?;
        ensure!(events == 2);
        let written: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM payment_settings_revisions \
                 WHERE account_id = $1 AND livemode AND kind = 'configured'",
            fixture.account.id,
        )
        .await?;
        ensure!(written == 2);
        Ok(())
    })
    .await
}

async fn wait_for_settings_writers(pool: &sqlx::PgPool, count: i64) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let waiting: i64 = sql::value(
                pool,
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND query LIKE '%FROM payment_settings_state AS state%'",
            )
            .await?;
            if waiting == count {
                return anyhow::Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .context("settings POSTs did not reach the state lock")?
}

/// A quote shows the terms it was issued with, confirmation included, whatever the catalog says
/// now (design §8).
#[tokio::test]
async fn a_quote_shows_the_terms_it_was_issued_with_after_the_floor_rises() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let (account, live_key) = Fixture::seed_account(pool).await?;
        let issued = live_route(1, 2);
        let (address_id, _) = seed_payment(pool, account.id, &issued, 0x31).await?;
        let quote: uuid::Uuid = sql::value_for(
            pool,
            "SELECT quote_id FROM addresses WHERE id = $1",
            address_id,
        )
        .await?;
        sqlx::query("UPDATE quotes SET terms = $2 WHERE id = $1")
            .bind(quote)
            .bind(serde_json::to_value(
                topup::payment_config::Terms::defaults(&issued),
            )?)
            .execute(&database.owner_pool)
            .await?;
        // The operator now credits the chain at five confirmations.
        let fixture = Fixture::for_account(
            pool,
            account,
            &live_key,
            Fixture::catalog(vec![live_route(1, 5)]),
        );
        let object = fixture
            .live
            .get(&format!("/v1/quotes/{}", topup::locks::quote_id(quote)))
            .await?
            .ok()?;
        ensure!(object["terms"]["confirmations"] == "2", "{object}");
        Ok(())
    })
    .await
}

/// The design's floor-tightening scenario (§12): a new route version raises the chain's floor and
/// tightens a bound. The historical version keeps its terms; the chain's floor is the current
/// version's; a deposit not credited yet waits for the stricter of it and its bound requirement;
/// and the pair whose terms the new bound breaks is disabled and reported.
#[tokio::test]
async fn the_operator_tightens_the_floor_and_a_bound_in_a_new_route_version() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let (account, live_key) = Fixture::seed_account(pool).await?;
        let pha = |tokens: u128| AtomicAmount::new(U256::from(tokens * 10_u128.pow(18)));
        let mut v1 = live_route(1, 2);
        v1.merchant.min_deposit_atomic.max = pha(1_000);
        let mut v2 = v1.clone();
        v2.version = 2;
        v2.chain.confirmations = Confirmations::Depth(5);
        v2.merchant.max_deposit_atomic.default = pha(100);
        v2.merchant.max_deposit_atomic.max = pha(100);
        let before = Fixture::for_account(
            pool,
            account.clone(),
            &live_key,
            Fixture::catalog(vec![v1.clone()]),
        );
        before
            .live
            .post(
                "/v1/payment_settings",
                &json!({"chains": [{"chain_id": 1, "confirmations": "3", "assets": [
                        {"asset": "pha", "min_deposit_atomic": "500000000000000000000"}]}]}),
            )
            .await?
            .ok()?;
        let (_, deposit) = seed_payment(pool, account.id, &v1, 0x32).await?;

        let after = Fixture::for_account(
            pool,
            account.clone(),
            &live_key,
            Fixture::catalog(vec![v1.clone(), v2.clone()]),
        );
        let floor = after.routes.chain(1).context("chain 1")?.confirmations;
        ensure!(floor == Confirmations::Depth(5));
        let mut connection = pool.acquire().await?;
        let binding = topup::payment_config::deposit_binding(&mut connection, deposit).await?;
        ensure!(binding.confirmations(1) == Some(Confirmations::Depth(3)));
        ensure!(
            topup::payment_config::required_confirmations(floor, binding.confirmations(1))
                == Confirmations::Depth(5)
        );
        // The deposit keeps its version's terms: v1 accepts its merchant's minimum.
        let terms = topup::payment_config::deposit_terms(&mut connection, &after.routes, deposit)
            .await?
            .context("the deposit's version accepts it")?;
        ensure!(terms.max_deposit_atomic == v1.merchant.max_deposit_atomic.default);

        let settings = after.live.get("/v1/payment_settings").await?.ok()?;
        ensure!(
            settings["available"][0]["confirmations"]["floor"] == "5",
            "{settings}"
        );
        ensure!(
            settings["available"][0]["assets"][0]["enabled"] == false,
            "{settings}"
        );
        ensure!(after.config_assets().await?.is_empty());
        let invalid = topup::payment_config::invalid_pairs(pool, &after.routes).await?;
        ensure!(
            invalid
                .iter()
                .any(|(id, livemode, route, _)| *id == account.id
                    && *livemode
                    && *route == v2.route),
            "{invalid:?}"
        );
        // A requirement below the new floor is refused.
        let refused = after
            .live
            .post(
                "/v1/payment_settings",
                &json!({"chains": [{"chain_id": 1, "confirmations": "3",
                                       "assets": [{"asset": "pha"}]}]}),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(
            refused["error"]["param"] == "chains[0][confirmations]",
            "{refused}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_merchant_pauses_its_own_quotes_and_never_lifts_the_operators_pause() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        fixture.accept_the_live_route().await?;
        let account = fixture
            .live
            .post("/v1/account/pause", &json!({"scopes": ["quotes"]}))
            .await?
            .ok()?;
        ensure!(account["paused_scopes"] == json!(["quotes"]), "{account}");
        ensure!(fixture.quote_error().await? == "paused");
        fixture
            .live
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-42"}),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "paused")?;

        // The operator pauses too; the merchant's resume lifts only its own pause.
        seed::set_account_paused_scopes(pool, fixture.account.id, &["quotes".to_owned()]).await?;
        let account = fixture
            .live
            .post("/v1/account/resume", &json!({"scopes": ["quotes"]}))
            .await?
            .ok()?;
        ensure!(account["paused_scopes"] == json!(["quotes"]), "{account}");
        ensure!(fixture.quote_error().await? == "paused");
        let own: Vec<String> =
            sqlx::query_scalar("SELECT self_paused_scopes FROM accounts WHERE id = $1")
                .bind(fixture.account.id)
                .fetch_one(pool)
                .await
                .map(|scopes: Vec<String>| scopes)?;
        ensure!(own.is_empty());
        seed::set_account_paused_scopes(pool, fixture.account.id, &[]).await?;
        ensure!(fixture.quote_error().await? != "paused");

        // Only `quotes` is the merchant's to pause.
        for scopes in [
            json!(["settlement"]),
            json!([]),
            json!(["quotes", "refunds"]),
        ] {
            let body = fixture
                .live
                .post("/v1/account/pause", &json!({"scopes": scopes}))
                .await?
                .expect(StatusCode::BAD_REQUEST)?
                .body;
            ensure!(body["error"]["param"] == "scopes");
        }
        Ok(())
    })
    .await
}

/// The largest integer JavaScript reads exactly, and so the largest amount in cents of the API.
const MAX_CENTS: u64 = 9_007_199_254_740_991;

/// An amount in cents above [`MAX_CENTS`] is refused, and one v0.15.0 stored is sent as
/// [`MAX_CENTS`].
#[tokio::test]
async fn no_amount_in_cents_exceeds_what_javascript_reads_exactly() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let owner = &database.owner_pool;
        let fixture = Fixture::new(pool).await?;
        let terms = |min_amount: u64| {
            json!({"chains": [{"chain_id": 1,
                               "assets": [{"asset": "pha", "min_amount": min_amount}]}]})
        };
        let error = fixture
            .live
            .post("/v1/payment_settings", &terms(MAX_CENTS + 1))
            .await?
            .refused(StatusCode::BAD_REQUEST, "parameter_invalid")?;
        ensure!(
            error["param"] == "chains[0][assets][0][min_amount]",
            "{error}"
        );
        let saved = fixture
            .live
            .post_keyed("/v1/payment_settings", &terms(MAX_CENTS), "largest")
            .await?
            .ok()?;
        ensure!(saved["available"][0]["assets"][0]["min_amount"]["max"] == MAX_CENTS);
        fixture.accept_the_live_route().await?;
        let quote = json!({"client_reference_id": "team-42", "amount": MAX_CENTS + 1,
                           "currency": "usd", "chain_id": 1, "asset": "pha"});
        fixture
            .live
            .post("/v1/quotes", &quote)
            .await?
            .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;
        let account = format!("/v1/admin/accounts/{}", fixture.account.public_id);
        for (change, param) in [
            (
                json!({"max_unfinalized_credit": MAX_CENTS + 1}),
                "max_unfinalized_credit",
            ),
            (
                json!({"limits": {"livemode": true,
                                  "max_open_amount_per_account": MAX_CENTS + 1}}),
                "limits.max_open_amount_per_account",
            ),
        ] {
            let mut change = change;
            change["reason"] = json!("no limit");
            let body = fixture
                .api
                .admin_post(&account, &change)
                .await?
                .expect(StatusCode::BAD_REQUEST)?
                .body;
            ensure!(body["error"]["param"] == param, "{body}");
        }

        // What v0.15.0 could store: a revision, its event, a saved response, and the caps.
        let mut document = topup::payment_config::Document::accepting_all(&fixture.routes, true);
        document.chains[0].assets[0].min_amount = Some(u64::MAX);
        let revision = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO payment_settings_revisions \
                 (id, account_id, livemode, kind, document, created_by) \
                 VALUES ($1, $2, true, 'configured', $3, 'system')",
        )
        .bind(revision)
        .bind(fixture.account.id)
        .bind(sqlx::types::Json(&document))
        .execute(owner)
        .await?;
        sqlx::query(
            "UPDATE payment_settings_state SET current_revision_id = $2 \
             WHERE account_id = $1 AND livemode",
        )
        .bind(fixture.account.id)
        .bind(revision)
        .execute(owner)
        .await?;
        for statement in [
            "UPDATE events SET data = jsonb_set(data, \
                 '{object,available,0,assets,0,min_amount,max}', '18446744073709551615') \
             WHERE account_id = $1 AND type = 'payment_settings.updated'",
            "UPDATE idempotency_keys SET response = jsonb_set(response, \
                 '{body,available,0,assets,0,min_amount,max}', '18446744073709551615') \
             WHERE account_id = $1 AND key = 'largest'",
            "INSERT INTO account_limits \
                 (account_id, livemode, max_open_minor_account, max_open_minor_customer) \
             VALUES ($1, true, 9223372036854775807, 9223372036854775807)",
            // The admin view also needs the records of an account an operator created.
            "UPDATE accounts SET max_unfinalized_credit = 9223372036854775807, \
                 contact = '{\"name\": \"Merchant\", \"email\": \"security@merchant.example\"}', \
                 due_diligence = '{\"reference\": \"DD-1\", \"reviewed_at\": \"2026-10-01\", \
                                   \"reviewed_by\": \"ops\"}' \
             WHERE id = $1",
        ] {
            let changed = sqlx::query(statement)
                .bind(fixture.account.id)
                .execute(owner)
                .await?
                .rows_affected();
            ensure!(changed > 0, "{statement}");
        }

        let settings = fixture.live.get("/v1/payment_settings").await?.ok()?;
        ensure!(
            settings["chains"][0]["assets"][0]["min_amount"] == MAX_CENTS,
            "{settings}"
        );
        let config = fixture.live.get("/v1/config").await?.ok()?;
        ensure!(config["assets"][0]["min_amount"] == MAX_CENTS, "{config}");
        ensure!(config["max_open_amount_per_account"] == MAX_CENTS);
        ensure!(config["max_open_amount_per_customer"] == MAX_CENTS);
        let events = fixture
            .live
            .get("/v1/events?type=payment_settings.updated")
            .await?
            .ok()?;
        let events = events["data"].as_array().context("events")?;
        ensure!(events.len() == 2);
        for event in events {
            let asset = &event["data"]["object"]["available"][0]["assets"][0];
            ensure!(asset["min_amount"]["max"] == MAX_CENTS, "{event}");
        }
        let replay = fixture
            .live
            .post_keyed("/v1/payment_settings", &terms(MAX_CENTS), "largest")
            .await?;
        ensure!(replay.replayed() && replay.ok()? == saved);
        let admin = fixture.api.admin_get(&account).await?.ok()?;
        ensure!(admin["max_unfinalized_credit"] == MAX_CENTS, "{admin}");
        ensure!(admin["limits"]["live"]["max_open_amount_per_account"] == MAX_CENTS);
        Ok(())
    })
    .await
}

struct Fixture {
    api: Api,
    routes: Arc<RouteSet>,
    account: topup::db::Account,
    live: Merchant,
}

impl Fixture {
    async fn new(pool: &sqlx::PgPool) -> Result<Self> {
        let (account, live_key) = Self::seed_account(pool).await?;
        Ok(Self::for_account(pool, account, &live_key, Self::routes()))
    }

    /// A live merchant account with a key and a treasury on chain 1.
    async fn seed_account(pool: &sqlx::PgPool) -> Result<(topup::db::Account, String)> {
        let account = seed::create_account(pool, &NewAccount::named("merchant")).await?;
        let live_key = seed::create_api_key(pool, account.id, true).await?;
        seed::set_treasury(pool, account.id, true, 1, seed::FIXTURE_TREASURY).await?;
        Ok((account, live_key))
    }

    /// The catalog: the fixture's PHA route on chain 1 (live) and on Sepolia (test).
    fn routes() -> Arc<RouteSet> {
        Self::catalog(vec![live_route(1, 2)])
    }

    /// `live` and the test route on Sepolia.
    fn catalog(mut live: Vec<RouteFile>) -> Arc<RouteSet> {
        live.push(routes::named("phala-cloud-sepolia-pha", TEST_CHAIN, false));
        api::route_set(live)
    }

    fn for_account(
        pool: &sqlx::PgPool,
        account: topup::db::Account,
        live_key: &str,
        routes: Arc<RouteSet>,
    ) -> Self {
        let api = Api::new(api::state(pool, Arc::clone(&routes)));
        Self {
            live: api.merchant(live_key),
            api,
            routes,
            account,
        }
    }

    async fn accept_the_live_route(&self) -> Result<()> {
        self.live
            .post(
                "/v1/payment_settings",
                &json!({"chains": [{"chain_id": 1, "assets": [{"asset": "pha"}]}]}),
            )
            .await?
            .ok()?;
        Ok(())
    }

    async fn config_assets(&self) -> Result<Vec<Value>> {
        let config = self.live.get("/v1/config").await?.ok()?;
        config["assets"].as_array().cloned().context("assets")
    }

    /// The error code of a quote request; pricing is unavailable in these tests, so an accepted,
    /// unpaused request fails later with `unavailable`.
    async fn quote_error(&self) -> Result<String> {
        let answer = self
            .live
            .post(
                "/v1/quotes",
                &json!({"client_reference_id": "team-42", "amount": 1000, "currency": "usd",
                        "chain_id": 1, "asset": "pha"}),
            )
            .await?;
        ensure!(!answer.status.is_success(), "{answer:?}");
        answer.body["error"]["code"]
            .as_str()
            .map(str::to_owned)
            .context("error code")
    }
}

/// Version `version` of the fixture's live PHA route, crediting `depth` blocks deep.
fn live_route(version: u64, depth: u64) -> RouteFile {
    let mut route = routes::pha();
    route.version = version;
    route.chain.confirmations = Confirmations::Depth(depth);
    route
}

/// A customer's forwarder on `route` (with a canceled quote, as `seed::insert_address` gives it)
/// and a detected deposit to it; returns their ids.
async fn seed_payment(
    pool: &sqlx::PgPool,
    account_id: uuid::Uuid,
    route: &RouteFile,
    byte: u8,
) -> Result<(uuid::Uuid, uuid::Uuid)> {
    let customer = seed::customer(pool, account_id, true, &format!("team-{byte}")).await?;
    let address = seed::insert_address(pool, &seed::NewAddress::of(customer.id, byte)).await?;
    let deposit = topup::db::NewDeposit {
        route_version: Some(route.version),
        is_final: false,
        ..seed::new_deposit(address.id, byte.wrapping_add(1))
    };
    Ok((address.id, seed::insert_deposit(pool, &deposit).await?))
}
