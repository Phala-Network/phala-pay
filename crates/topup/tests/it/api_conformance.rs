//! The API's conformance with Stripe's conventions (docs/design/multi-tenant.md, "API
//! conformance"), in process against PostgreSQL: event snapshots with their request and
//! `previous_attributes`, delivery health, statuses with `doc_url`, `Request-Id`, `Retry-After`,
//! and list parameters.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use axum::http::{Method, StatusCode};
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use topup::api::{AppState, RateLimits};
use topup::db::NewDeposit;
use uuid::Uuid;

use crate::support;
use crate::support::ManualClock;
use crate::support::api::{self, Answer, Api};
use crate::support::routes;
use crate::support::seed::{self, NewAccount, NewAddress};
use crate::support::sql;

struct Harness {
    api: Api,
    docs: topup::api::ApiDocs,
    /// The rate limiter's clock, which moves only when a test advances it.
    clock: ManualClock,
}

impl Harness {
    fn new(pool: &PgPool, limits: RateLimits) -> Self {
        let clock = ManualClock::new();
        let (router, docs) = topup::api::router(AppState {
            rate_limits: Arc::new(clock.rate_limiter(limits)),
            ..api::state(pool, api::route_set(vec![routes::pha()]))
        });
        Self {
            api: Api::of(router),
            docs,
            clock,
        }
    }
}

/// The response's `Request-Id`, checked to be `req_` and 32 hex digits.
fn request_id(answer: &Answer) -> Result<String> {
    let id = answer
        .headers
        .get("request-id")
        .context("Request-Id")?
        .to_str()?
        .to_owned();
    ensure!(
        id.len() == 36
            && id.starts_with("req_")
            && id[4..].bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{id}"
    );
    ensure!(!answer.headers.contains_key("x-request-id"));
    Ok(id)
}

/// A live account and its live key.
async fn live_account(pool: &PgPool, name: &str) -> Result<(Uuid, String)> {
    let account = seed::create_account(pool, &NewAccount::named(name)).await?;
    Ok((
        account.id,
        seed::create_api_key(pool, account.id, true).await?,
    ))
}

/// The one event of `event_type` the key's list returns.
async fn only_event(harness: &Harness, key: &str, event_type: &str) -> Result<Value> {
    let list = harness
        .api
        .merchant(key)
        .get(&format!("/v1/events?type={event_type}"))
        .await?
        .ok()?;
    let data = list["data"].as_array().context("data")?;
    ensure!(data.len() == 1, "{event_type}: {}", list);
    Ok(data[0].clone())
}

/// Events are rendered when they happen and never change: a later change of the object leaves
/// them as they were, `*.updated` events carry what changed, and an event caused by a request
/// names the request and its `Idempotency-Key`.
#[tokio::test]
async fn events_are_snapshots_with_their_request_and_previous_attributes() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(pool, RateLimits::default());
        let (_, key) = live_account(pool, "snapshots").await?;

        let created = harness
            .api
            .merchant(&key)
            .post_keyed(
                "/v1/webhook_endpoints",
                &json!({
                    "url": "https://merchant.example/a",
                    "enabled_events": ["deposit.credited"],
                    "metadata": {"team": "payments"},
                }),
                "endpoint-1",
            )
            .await?
            .expect(StatusCode::OK)?;
        let request = request_id(&created)?;
        let endpoint = created.body["id"].as_str().context("id")?.to_owned();
        let updated = harness
            .api
            .merchant(&key)
            .post(
                &format!("/v1/webhook_endpoints/{endpoint}"),
                &json!({
                    "url": "https://merchant.example/b",
                    "metadata": {"team": "", "on_call": "ops"},
                }),
            )
            .await?
            .expect(StatusCode::OK)?;

        // The creation's event still shows the endpoint as it was created, and its request.
        let creation = only_event(&harness, &key, "webhook_endpoint.created").await?;
        ensure!(creation["data"]["object"]["url"] == "https://merchant.example/a");
        ensure!(creation["data"].get("previous_attributes").is_none());
        ensure!(creation["request"] == json!({"id": request, "idempotency_key": "endpoint-1"}));
        let event = creation["id"].as_str().context("event id")?;
        let read = harness
            .api
            .merchant(&key)
            .get(&format!("/v1/events/{event}"))
            .await?;
        ensure!(read.body == creation, "{}", read.body);

        let update = only_event(&harness, &key, "webhook_endpoint.updated").await?;
        ensure!(update["data"]["object"]["url"] == "https://merchant.example/b");
        ensure!(update["request"]["id"] == request_id(&updated)?.as_str());
        ensure!(update["request"]["idempotency_key"].is_null());
        // Only what changed, with its former value; a changed `metadata` only its changed keys.
        let previous = &update["data"]["previous_attributes"];
        ensure!(
            previous["url"] == "https://merchant.example/a",
            "{previous}"
        );
        ensure!(
            previous["metadata"] == json!({"team": "payments", "on_call": null}),
            "{previous}"
        );
        ensure!(previous.get("created").is_none(), "{previous}");

        // The account's pause, and a key's roll, carry what they changed.
        harness
            .api
            .merchant(&key)
            .post("/v1/account/pause", &json!({"scopes": ["quotes"]}))
            .await?
            .ok()?;
        let account = only_event(&harness, &key, "account.updated").await?;
        ensure!(account["data"]["object"]["paused_scopes"] == json!(["quotes"]));
        ensure!(account["data"]["previous_attributes"] == json!({"paused_scopes": []}));

        let keys = harness.api.merchant(&key).get("/v1/api_keys").await?;
        let key_id = keys.body["data"][0]["id"]
            .as_str()
            .context("key id")?
            .to_owned();
        harness
            .api
            .merchant(&key)
            .post(
                &format!("/v1/api_keys/{key_id}/roll"),
                &json!({"expires_in": 3600}),
            )
            .await?
            .ok()?;
        let roll = only_event(&harness, &key, "api_key.updated").await?;
        ensure!(roll["data"]["object"]["status"] == "expiring");
        ensure!(
            roll["data"]["previous_attributes"] == json!({"status": "active", "expires_at": null}),
            "{roll}"
        );

        // A worker's event names no request.
        let system: Option<Option<String>> =
            sqlx::query_scalar("SELECT request_id FROM events WHERE actor = 'system' LIMIT 1")
                .fetch_optional(pool)
                .await?;
        ensure!(system.flatten().is_none());

        // The service can neither change nor delete an event.
        for statement in ["UPDATE events SET data = '{}'", "DELETE FROM events"] {
            let refused = sqlx::query(statement).execute(pool).await;
            ensure!(
                refused
                    .as_ref()
                    .err()
                    .and_then(|error| error.as_database_error())
                    .and_then(|error| error.code())
                    .as_deref()
                    == Some("42501"),
                "{statement}: {refused:?}"
            );
        }
        let unchanged = harness
            .api
            .merchant(&key)
            .get(&format!("/v1/events/{event}"))
            .await?;
        ensure!(unchanged.body == creation);
        Ok(())
    })
    .await
}

/// A refund's life is its events: `refund.created`, and `refund.updated` with what changed; the
/// creation's event keeps the refund as it was created.
#[tokio::test]
async fn refunds_are_created_and_updated_as_events() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(pool, RateLimits::default());
        let (account, key) = live_account(pool, "refunds").await?;
        let deposit = seed_deposit(pool, account, Utc::now()).await?;
        // Refunds are recorded directly: destination screening is unavailable in this harness.
        let refund = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO refunds (id, account_id, livemode, chain_id, deposit_id, \
                amount_atomic, destination_address, status) VALUES ($1, $2, true, 1, $3, 10, \
                '0x4343434343434343434343434343434343434343', 'pending')",
        )
        .bind(refund)
        .bind(account)
        .bind(deposit)
        .execute(pool)
        .await?;
        let refund = topup::ids::format(topup::ids::REFUND, refund);

        harness
            .api
            .merchant(&key)
            .post(
                &format!("/v1/refunds/{refund}"),
                &json!({"metadata": {"ticket": "311"}}),
            )
            .await?
            .ok()?;
        let canceled = harness
            .api
            .merchant(&key)
            .post(&format!("/v1/refunds/{refund}/cancel"), &json!({}))
            .await?
            .ok()?;
        ensure!(canceled["status"] == "canceled");

        let list = harness
            .api
            .merchant(&key)
            .get("/v1/events?types[]=refund.*")
            .await?;
        let events = list.body["data"].as_array().context("data")?;
        ensure!(events.len() == 2, "{}", list.body);
        // Newest first: the cancel, then the metadata update.
        ensure!(
            events[0]["data"]["previous_attributes"] == json!({"status": "pending"}),
            "{}",
            list.body
        );
        ensure!(events[0]["data"]["object"]["status"] == "canceled");
        ensure!(
            events[1]["data"]["previous_attributes"] == json!({"metadata": {"ticket": null}}),
            "{}",
            list.body
        );
        ensure!(events[1]["data"]["object"]["status"] == "pending");
        let actions: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit WHERE account_id = $1 ORDER BY created_at",
        )
        .bind(account)
        .fetch_all(pool)
        .await?;
        ensure!(actions.contains(&"refund.cancel".to_owned()), "{actions:?}");

        // A second cancel changes nothing and announces nothing.
        harness
            .api
            .merchant(&key)
            .post(&format!("/v1/refunds/{refund}/cancel"), &json!({}))
            .await?
            .ok()?;
        let list = harness
            .api
            .merchant(&key)
            .get("/v1/events?types[]=refund.updated")
            .await?;
        ensure!(list.body["data"].as_array().map(Vec::len) == Some(2));
        Ok(())
    })
    .await
}

/// An endpoint that has not received its events shows it, `GET /v1/events` lists what it missed,
/// and the operator's daily report lists it once it has failed longer than the threshold.
#[tokio::test]
async fn delivery_health_is_visible_to_the_merchant_and_the_operator() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(pool, RateLimits::default());
        let (account, key) = live_account(pool, "failing").await?;
        let created = harness
            .api
            .merchant(&key)
            .post(
                "/v1/webhook_endpoints",
                &json!({"url": "https://merchant.example/hooks", "enabled_events": ["*"]}),
            )
            .await?
            .ok()?;
        let endpoint = created["id"].as_str().context("id")?.to_owned();
        let endpoint_id =
            topup::ids::parse(topup::ids::WEBHOOK_ENDPOINT, &endpoint).context("we_ id")?;
        // It is told of its own creation first; nothing was attempted yet.
        ensure!(created["pending_deliveries"] == 1, "{}", created);
        ensure!(created["oldest_pending_at"].is_i64());
        ensure!(created["last_attempt"].is_null());

        // Its deliveries have failed for two days; the last attempt got a 503.
        sql::execute_for(
            &database.owner_pool,
            "UPDATE events SET created = now() - interval '2 days' WHERE account_id = $1",
            account,
        )
        .await?;
        sql::execute_for(
            pool,
            "UPDATE webhook_endpoints SET last_attempt_at = now(), last_attempt_status = 503 \
             WHERE id = $1",
            endpoint_id,
        )
        .await?;
        let read = harness
            .api
            .merchant(&key)
            .get(&format!("/v1/webhook_endpoints/{endpoint}"))
            .await?;
        ensure!(read.body["pending_deliveries"] == 1, "{}", read.body);
        ensure!(
            read.body["last_attempt"]["status_code"] == 503,
            "{}",
            read.body
        );
        ensure!(read.body["last_attempt"]["at"].is_i64());
        let listed = harness
            .api
            .merchant(&key)
            .get("/v1/webhook_endpoints")
            .await?;
        ensure!(listed.body["data"][0]["pending_deliveries"] == 1);

        let missed = harness
            .api
            .merchant(&key)
            .get("/v1/events?delivery_success=false")
            .await?;
        let missed = missed.body["data"].as_array().context("data")?.clone();
        ensure!(missed.len() == 1 && missed[0]["type"] == "webhook_endpoint.created");
        let delivered = harness
            .api
            .merchant(&key)
            .get("/v1/events?delivery_success=true")
            .await?;
        ensure!(delivered.body["data"] == json!([]), "{}", delivered.body);
        let invalid = harness
            .api
            .merchant(&key)
            .get("/v1/events?delivery_success=maybe")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        ensure!(invalid.body["error"]["param"] == "delivery_success");

        let report = harness
            .api
            .admin_get("/v1/admin/reports/daily")
            .await?
            .ok()?;
        ensure!(report["failing_for_hours"] == 24);
        let failing = &report["failing_webhook_endpoints"];
        ensure!(failing.as_array().map(Vec::len) == Some(1), "{failing}");
        ensure!(failing[0]["id"] == endpoint.as_str() && failing[0]["last_attempt_status"] == 503);
        ensure!(failing[0]["pending_deliveries"] == 1 && failing[0]["livemode"] == true);
        let longer = harness
            .api
            .admin_get("/v1/admin/reports/daily?failing_for_hours=72")
            .await?;
        ensure!(longer.body["failing_webhook_endpoints"] == json!([]));
        harness
            .api
            .admin_get("/v1/admin/reports/daily?failing_for_hours=0")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        Ok(())
    })
    .await
}

/// Business-state failures are `400` with a `doc_url`; every response names its request; a `429`
/// says when to retry.
#[tokio::test]
async fn errors_carry_stripe_statuses_request_ids_and_retry_after() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(
            pool,
            RateLimits {
                live: 1,
                test: 25,
                test_platform: 500,
            },
        );
        let (_, key) = live_account(pool, "errors").await?;
        let keys = harness
            .api
            .merchant(&key)
            .get("/v1/api_keys")
            .await?
            .expect(StatusCode::OK)?;
        request_id(&keys)?;
        let own = keys.body["data"][0]["id"]
            .as_str()
            .context("key id")?
            .to_owned();

        // The account's only key cannot be revoked: a 400, documented at its `doc_url`.
        // A second later the account's one request per second is available again.
        harness.clock.advance(std::time::Duration::from_secs(1));
        let last = harness
            .api
            .merchant(&key)
            .call(Method::DELETE, &format!("/v1/api_keys/{own}"), &Value::Null)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        ensure!(last.body["error"]["code"] == "last_api_key");
        ensure!(
            last.body["error"]["doc_url"]
                == "https://phala-network.github.io/phala-pay/#section/Errors/last_api_key"
        );
        request_id(&last)?;

        // Over the account's rate limit: retry after a second.
        let limited = harness
            .api
            .merchant(&key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::TOO_MANY_REQUESTS)?;
        ensure!(limited.body["error"]["code"] == "rate_limit");
        ensure!(limited.headers["retry-after"] == "1");
        request_id(&limited)?;

        // Failures before authentication and unknown paths name their request too.
        let unauthenticated = harness
            .api
            .merchant("ppay_sk_live_unknown")
            .get("/v1/account")
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        request_id(&unauthenticated)?;
        Ok(())
    })
    .await
}

/// Every list takes `limit`, `starting_after`, and `ending_before`, and a list with a `created`
/// filter takes all four bounds.
#[tokio::test]
async fn lists_take_stripes_pagination_and_created_bounds() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(pool, RateLimits::default());
        let (account, key) = live_account(pool, "lists").await?;

        // API keys: the seeded one and two more, newest first.
        for name in ["second", "third"] {
            harness
                .api
                .merchant(&key)
                .post("/v1/api_keys", &json!({"name": name}))
                .await?
                .ok()?;
        }
        let all = harness.api.merchant(&key).get("/v1/api_keys").await?;
        let ids: Vec<String> = all.body["data"]
            .as_array()
            .context("data")?
            .iter()
            .filter_map(|key| key["id"].as_str().map(str::to_owned))
            .collect();
        ensure!(ids.len() == 3, "{}", all.body);
        let first = harness
            .api
            .merchant(&key)
            .get("/v1/api_keys?limit=2")
            .await?;
        ensure!(
            first.body["has_more"] == true
                && first.body["data"].as_array().map(Vec::len) == Some(2)
        );
        let next = harness
            .api
            .merchant(&key)
            .get(&format!("/v1/api_keys?starting_after={}", ids[1]))
            .await?;
        ensure!(next.body["has_more"] == false && next.body["data"][0]["id"] == ids[2].as_str());
        let before = harness
            .api
            .merchant(&key)
            .get(&format!("/v1/api_keys?limit=1&ending_before={}", ids[2]))
            .await?;
        ensure!(before.body["has_more"] == true && before.body["data"][0]["id"] == ids[1].as_str());
        let unknown = harness
            .api
            .merchant(&key)
            .get(&format!(
                "/v1/api_keys?starting_after=key_{}",
                Uuid::new_v4().simple()
            ))
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(unknown["error"]["param"] == "starting_after");
        harness
            .api
            .merchant(&key)
            .get(&format!(
                "/v1/api_keys?starting_after={}&ending_before={}",
                ids[0], ids[2]
            ))
            .await?
            .expect(StatusCode::BAD_REQUEST)?;

        // Treasuries: two active ones and a pending change.
        let treasury = alloy_primitives::Address::repeat_byte(0x71);
        seed::set_treasury(pool, account, true, 1, treasury).await?;
        seed::set_treasury(pool, account, true, 10, treasury).await?;
        seed::schedule_treasury(
            pool,
            account,
            true,
            1,
            alloy_primitives::Address::repeat_byte(0x72),
            Utc::now() + Duration::hours(48),
        )
        .await?;
        let page = harness
            .api
            .merchant(&key)
            .get("/v1/treasuries?limit=2")
            .await?
            .ok()?;
        ensure!(page["has_more"] == true);
        let last = page["data"][1]["id"].as_str().context("trs_ id")?;
        let rest = harness
            .api
            .merchant(&key)
            .get(&format!("/v1/treasuries?starting_after={last}"))
            .await?;
        ensure!(
            rest.body["has_more"] == false && rest.body["data"].as_array().map(Vec::len) == Some(1)
        );
        let back = harness
            .api
            .merchant(&key)
            .get(&format!(
                "/v1/treasuries?ending_before={}",
                rest.body["data"][0]["id"].as_str().context("trs_ id")?
            ))
            .await?;
        ensure!(back.body["data"] == page["data"], "{}", back.body);

        // Deposits: `created[gt|gte|lt|lte]`.
        let created = Utc::now() - Duration::minutes(10);
        seed_deposit(pool, account, created).await?;
        let at = created.timestamp();
        for (query, expected) in [
            (format!("created[gte]={at}"), 1),
            (format!("created[gt]={at}"), 0),
            (format!("created[lte]={at}"), 1),
            (format!("created[lt]={at}"), 0),
            (format!("created[gt]={}&created[lt]={}", at - 1, at + 1), 1),
        ] {
            let listed = harness
                .api
                .merchant(&key)
                .get(&format!("/v1/deposits?{query}"))
                .await?
                .ok()?;
            ensure!(
                listed["data"].as_array().map(Vec::len) == Some(expected),
                "{query}: {}",
                listed
            );
        }
        Ok(())
    })
    .await
}

/// A credited, final live deposit of a new customer of `account`, created at `created`; returns
/// its id.
async fn seed_deposit(
    pool: &PgPool,
    account: Uuid,
    created: chrono::DateTime<Utc>,
) -> Result<Uuid> {
    let customer = seed::customer(
        pool,
        account,
        true,
        &format!("customer-{}", Uuid::new_v4().simple()),
    )
    .await?;
    let unique = alloy_primitives::keccak256(Uuid::new_v4().as_bytes());
    let address = seed::insert_address(
        pool,
        &NewAddress {
            salt: unique,
            address: alloy_primitives::Address::from_word(unique),
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;
    let deposit = NewDeposit {
        tx_hash: alloy_primitives::keccak256(unique),
        block_hash: unique,
        block_time: created,
        route: None,
        route_version: None,
        asset_contract: alloy_primitives::Address::repeat_byte(0x42),
        next_attempt_at: Utc::now() + Duration::hours(1),
        ..seed::new_deposit(address.id, 1)
    };
    let id = seed::insert_deposit(pool, &deposit).await?;
    sqlx::query("UPDATE deposits SET state = 'credited', created_at = $2 WHERE id = $1")
        .bind(id)
        .bind(created)
        .execute(pool)
        .await?;
    Ok(id)
}

/// Shared documented errors match responses produced by authentication, rate admission and
/// restore middleware, including optional 503 retry delays and tenant cache protection.
#[tokio::test]
async fn shared_error_and_cache_contracts_match_http_responses() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(
            pool,
            RateLimits {
                live: 1,
                test: 25,
                test_platform: 500,
            },
        );
        let (account, key) = live_account(pool, "contracts").await?;
        for document in [&harness.docs.merchant, &harness.docs.admin] {
            for (_, path) in document["paths"].as_object().context("paths")? {
                for (method, operation) in path.as_object().context("operations")? {
                    if !["get", "post", "delete", "patch", "put"].contains(&method.as_str()) {
                        continue;
                    }
                    if matches!(
                        operation["operationId"].as_str(),
                        Some(
                            "submit_quote_transaction"
                                | "submit_deposit_address_transaction"
                                | "check_quote"
                        )
                    ) {
                        ensure!(operation["responses"].as_object().is_some_and(|responses| {
                            responses.len() == 1 && responses.contains_key("202")
                        }));
                        continue;
                    }
                    let unavailable = &operation["responses"]["503"];
                    ensure!(
                        unavailable["content"]["application/json"]["schema"]["$ref"]
                            == "#/components/schemas/ErrorResponse"
                    );
                    ensure!(unavailable["headers"]["Retry-After"]["required"] == false);
                    ensure!(unavailable["headers"]["Retry-After"]["schema"]["minimum"] == 1);
                    if document == &harness.docs.merchant
                        && operation["operationId"] != "get_guest_info"
                    {
                        ensure!(
                            operation["responses"]["403"]["content"]["application/json"]["schema"]
                                ["$ref"]
                                == "#/components/schemas/ErrorResponse"
                        );
                        ensure!(
                            operation["responses"]["429"]["headers"]["Retry-After"]["required"]
                                == true
                        );
                    }
                }
            }
        }
        let ok = harness
            .api
            .merchant(&key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::OK)?;
        ensure!(ok.headers["cache-control"] == "no-store");
        let limited = harness
            .api
            .merchant(&key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::TOO_MANY_REQUESTS)?;
        ensure!(limited.headers["retry-after"] == "1");
        ensure!(limited.headers["cache-control"] == "no-store");
        let invalid = harness
            .api
            .merchant("ppay_sk_live_invalid")
            .get("/v1/account")
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        ensure!(invalid.headers["cache-control"] == "no-store");
        sql::execute_for(
            pool,
            "UPDATE accounts SET charges_enabled=false WHERE id=$1",
            account,
        )
        .await?;
        let forbidden = harness
            .api
            .merchant(&key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::FORBIDDEN)?;
        ensure!(forbidden.body["error"]["code"] == "testmode_charges_only");
        ensure!(forbidden.headers["cache-control"] == "no-store");
        sql::execute_for(
            pool,
            "UPDATE accounts SET charges_enabled=true WHERE id=$1",
            account,
        )
        .await?;
        sql::execute_for(
            pool,
            "INSERT INTO restores(id,detected_by,timeline_id) VALUES($1,'restore_check',1)",
            Uuid::new_v4(),
        )
        .await?;
        let restoring = harness
            .api
            .merchant(&key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        ensure!(restoring.body["error"]["code"] == "service_restoring");
        ensure!(restoring.headers["retry-after"] == "300");
        ensure!(restoring.headers["cache-control"] == "no-store");
        // A handler's temporary unavailability is allowed to omit Retry-After.
        let admin = harness
            .api
            .admin_get(&format!(
                "/v1/admin/attestation?account=acct_{}&livemode=true&nonce=01",
                account.simple()
            ))
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        ensure!(!admin.headers.contains_key("retry-after"));
        ensure!(admin.headers["cache-control"] == "no-store");
        Ok(())
    })
    .await
}
