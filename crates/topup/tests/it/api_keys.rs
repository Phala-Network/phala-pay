//! Operator onboarding, API keys, idempotent POSTs, and rate limits (design D7, D8, D12, §12,
//! §13), in process against PostgreSQL.

use crate::support::sql;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use axum::http::{Method, StatusCode};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::PgPool;
use topup::api::{AppState, RateLimits};
use topup::api_keys::{self, KeyKind};
use uuid::Uuid;

use crate::support;
use crate::support::api::{self, ADMIN_KID, Answer, Api};
use crate::support::routes;
use crate::support::seed::{self, NewAccount};
use crate::support::{ManualClock, TEST_ORIGIN, merchant_request, signed_request};

fn service(pool: &PgPool, limits: RateLimits) -> Api {
    Api::new(AppState {
        // The limiter's clock stands still, so no limit refills between a test's requests
        // however slowly the machine answers them.
        rate_limits: Arc::new(ManualClock::new().rate_limiter(limits)),
        ..api::state(pool, api::route_set(vec![routes::pha()]))
    })
}

/// Reads the account with a raw `Authorization` header, or none.
async fn with_authorization(api: &Api, authorization: Option<&str>) -> Result<Answer> {
    let mut request = axum::http::Request::get(format!("{TEST_ORIGIN}/v1/account"));
    if let Some(authorization) = authorization {
        request = request.header("authorization", authorization);
    }
    api.send(request.body(axum::body::Body::empty())?).await
}

fn account_body(name: &str, charges_enabled: bool) -> Value {
    json!({
        "name": name,
        "contact": {"name": "Ada Ops", "email": "security@merchant.test"},
        "due_diligence": {
            "reference": "DD-2026-042",
            "reviewed_at": "2026-09-28",
            "reviewed_by": "operator@phala.network",
        },
        "charges_enabled": charges_enabled,
        "reason": "merchant agreement signed",
    })
}

fn secret(key: &Value) -> Result<String> {
    Ok(key["secret"].as_str().context("secret")?.to_owned())
}

/// A test account and its test key.
async fn seed_test_account(pool: &PgPool, name: &str) -> Result<(Uuid, String)> {
    let account = seed::create_account(pool, &NewAccount::named(name).in_test_mode()).await?;
    Ok((
        account.id,
        seed::create_api_key(pool, account.id, false).await?,
    ))
}

async fn events(pool: &PgPool, account: Uuid) -> Result<Vec<(String, bool, String)>> {
    Ok(sqlx::query_as(
        "SELECT type, livemode, actor FROM events WHERE account_id = $1 ORDER BY created, type",
    )
    .bind(account)
    .fetch_all(pool)
    .await?)
}

async fn audit_actions(pool: &PgPool, account: Uuid) -> Result<Vec<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT action, actor_type FROM audit WHERE account_id = $1 ORDER BY created_at, action",
    )
    .bind(account)
    .fetch_all(pool)
    .await?)
}

/// The operator creates an account with its contact and due diligence and hands over the first
/// test key; live mode (and the first live key) comes only from the operator, and a recovery key
/// can revoke the mode's keys. Every step is audited and is an event naming its actor.
#[tokio::test]
async fn operator_onboards_accounts_enables_live_mode_and_recovers_keys() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool, RateLimits::default());

        for (field, value) in [
            ("name", json!(" ")),
            ("contact", json!({"name": "Ada", "email": "not-an-email"})),
            ("contact", json!({"name": "", "email": "a@b.test"})),
            (
                "due_diligence",
                json!({"reference": "", "reviewed_at": "2026-09-28", "reviewed_by": "op"}),
            ),
            ("reason", json!("")),
            ("webhook_url", json!("ftp://merchant.test/hooks")),
            ("live_access", json!(true)),
        ] {
            let mut body = account_body("Merchant", false);
            body[field] = value;
            api.admin_post("/v1/admin/accounts", &body)
                .await?
                .expect(StatusCode::BAD_REQUEST)?;
        }

        let account = api
            .admin_post("/v1/admin/accounts", &account_body("Merchant", false))
            .await?
            .ok()?;
        let account_id =
            topup::ids::parse(topup::ids::ACCOUNT, account["id"].as_str().context("id")?)
                .context("acct_ id")?;
        ensure!(account["object"] == "account" && account["charges_enabled"] == false);
        ensure!(account["contact"]["email"] == "security@merchant.test");
        ensure!(account["due_diligence"]["reference"] == "DD-2026-042");
        let keys = account["api_keys"].as_array().context("api_keys")?;
        ensure!(keys.len() == 1, "only a test key without live mode");
        let test_key = secret(&keys[0])?;
        ensure!(test_key.starts_with("ppay_sk_test_") && keys[0]["livemode"] == false);
        ensure!(api_keys::check_format(&test_key).is_some());

        // The first key works, and nothing stored reveals it again.
        let me = api.merchant(&test_key).get("/v1/account").await?.ok()?;
        ensure!(me["id"] == account["id"] && me["livemode"] == false);
        let listed = api.merchant(&test_key).get("/v1/api_keys").await?;
        ensure!(listed.body["data"].as_array().map(Vec::len) == Some(1));
        ensure!(listed.body["data"][0].get("secret").is_none());
        ensure!(
            listed.body["data"][0]["redacted"]
                == format!("ppay_sk_test_…{}", &test_key[test_key.len() - 4..])
        );
        let created_by: String = sql::value_for(
            pool,
            "SELECT created_by FROM api_keys WHERE account_id = $1",
            account_id,
        )
        .await?;
        ensure!(created_by == "admin");

        // A merchant key cannot reach the admin API.
        api.merchant(&test_key)
            .post("/v1/admin/accounts", &account_body("Other", true))
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;

        // No live key until the operator enables live mode.
        api.admin_post(
            &format!(
                "/v1/admin/accounts/{}/api_keys",
                account["id"].as_str().context("id")?
            ),
            &json!({"livemode": true, "reason": "asked by the contact"}),
        )
        .await?
        .refused(StatusCode::FORBIDDEN, "testmode_charges_only")?;

        let account_path = format!(
            "/v1/admin/accounts/{}",
            account["id"].as_str().context("id")?
        );
        let enable = json!({"charges_enabled": true, "reason": "due diligence DD-2026-042 passed"});
        let enabled = api.admin_post(&account_path, &enable).await?.ok()?;
        ensure!(enabled["charges_enabled"] == true);
        let live_keys = enabled["api_keys"].as_array().context("api_keys")?;
        ensure!(live_keys.len() == 1 && live_keys[0]["livemode"] == true);
        let live_key = secret(&live_keys[0])?;
        ensure!(live_key.starts_with("ppay_sk_live_"));
        let live_me = api.merchant(&live_key).get("/v1/account").await?.ok()?;
        ensure!(live_me["livemode"] == true);
        // A test key never reaches live keys.
        let test_view = api.merchant(&test_key).get("/v1/api_keys").await?;
        ensure!(
            test_view.body["data"]
                .as_array()
                .is_some_and(|keys| keys.iter().all(|key| key["livemode"] == false))
        );
        let live_key_id = live_keys[0]["id"].as_str().context("key id")?;
        api.merchant(&test_key)
            .get(&format!("/v1/api_keys/{live_key_id}"))
            .await?
            .expect(StatusCode::NOT_FOUND)?;

        // Repeating the update changes nothing and issues no second live key.
        let repeated = api.admin_post(&account_path, &enable).await?.ok()?;
        ensure!(repeated["api_keys"] == json!([]));

        // The operator sets the cap on credit before finality, $1 000 by default.
        ensure!(enabled["max_unfinalized_credit"] == 100_000);
        let capped = api
            .admin_post(
                &account_path,
                &json!({"max_unfinalized_credit": 0, "reason": "sells irreversible goods"}),
            )
            .await?
            .ok()?;
        ensure!(capped["max_unfinalized_credit"] == 0);

        // The operator sets the caps of one mode; the other mode keeps its defaults.
        ensure!(capped["limits"]["live"]["max_open_amount_per_account"] == 5_000_000);
        let limited = api
            .admin_post(
                &account_path,
                &json!({
                    "limits": {
                        "livemode": false,
                        "max_open_quotes": 5,
                        "max_open_amount_per_customer": 900,
                    },
                    "reason": "pilot limits approved",
                }),
            )
            .await?
            .ok()?;
        let test_limits = &limited["limits"]["test"];
        ensure!(
            test_limits["max_open_quotes"] == 5
                && test_limits["max_open_amount_per_customer"] == 900
        );
        ensure!(test_limits["max_open_amount_per_account"] == 1_000_000);
        ensure!(limited["limits"]["live"]["max_open_quotes"] == 1_000);
        let config = api.merchant(&test_key).get("/v1/config").await?;
        ensure!(config.body["max_open_quotes"] == 5, "{}", config.body);
        ensure!(config.body["max_open_amount_per_customer"] == 900);
        let invalid = api
            .admin_post(
                &account_path,
                &json!({"limits": {"livemode": true, "max_open_quotes": 0}, "reason": "typo"}),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(invalid["error"]["param"] == "limits.max_open_quotes");

        // Turning live mode off stops live keys at once.
        api.admin_post(
            &account_path,
            &json!({"charges_enabled": false, "reason": "incident review"}),
        )
        .await?
        .ok()?;
        let refused = api
            .merchant(&live_key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::FORBIDDEN)?;
        ensure!(refused.body["error"]["code"] == "testmode_charges_only");

        // Recovery: the operator revokes the mode's keys and issues a new one.
        let recovered = api
            .admin_post(
                &format!("{account_path}/api_keys"),
                &json!({
                    "livemode": false,
                    "revoke_existing": true,
                    "reason": "contact reported a leak; verified by phone",
                }),
            )
            .await?
            .ok()?;
        let recovery_key = secret(&recovered)?;
        api.merchant(&test_key)
            .get("/v1/account")
            .await?
            .refused(StatusCode::UNAUTHORIZED, "api_key_invalid")?;
        api.merchant(&recovery_key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::OK)?;

        let audit = audit_actions(pool, account_id).await?;
        for action in [
            "account.create",
            "account.update",
            "api_key.created",
            "api_key.revoked",
        ] {
            ensure!(
                audit
                    .iter()
                    .any(|(stored, actor)| stored == action && actor == "admin"),
                "{action}: {audit:?}"
            );
        }
        let updates = audit
            .iter()
            .filter(|(action, _)| action == "account.update")
            .count();
        // Enabling live mode, the cap, the limits, and disabling it; neither the repeat nor the
        // refused limits are audited.
        ensure!(updates == 4, "the repeat is not audited: {audit:?}");

        let events = events(pool, account_id).await?;
        ensure!(
            events.iter().all(|(_, _, actor)| actor == "admin"),
            "{events:?}"
        );
        for expected in [
            ("api_key.created", false),
            ("api_key.created", true),
            ("account.updated", false),
            ("account.updated", true),
            ("api_key.revoked", false),
        ] {
            ensure!(
                events
                    .iter()
                    .any(|(kind, livemode, _)| (kind.as_str(), *livemode) == expected),
                "{expected:?}: {events:?}"
            );
        }

        // Creating with live mode hands over both keys at once.
        let both = api
            .admin_post("/v1/admin/accounts", &account_body("Phala Cloud", true))
            .await?
            .ok()?;
        let modes: Vec<Value> = both["api_keys"]
            .as_array()
            .context("api_keys")?
            .iter()
            .map(|key| key["livemode"].clone())
            .collect();
        ensure!(modes == [json!(false), json!(true)]);
        Ok(())
    })
    .await
}

/// Bearer keys only: valid, missing, other schemes, malformed, bad checksum, unknown, revoked,
/// expired, and rolled keys within and after their overlap.
#[tokio::test]
async fn keys_authenticate_by_bearer_and_expire_or_revoke() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool, RateLimits::default());
        let (account, key) = seed_test_account(pool, "auth").await?;

        let valid = with_authorization(&api, Some(&format!("Bearer {key}"))).await?;
        ensure!(valid.status == StatusCode::OK, "{}", valid.body);
        let lowercase = with_authorization(&api, Some(&format!("bearer {key}"))).await?;
        ensure!(lowercase.status == StatusCode::OK);
        let last_used: Option<chrono::DateTime<Utc>> = sql::value_for(
            pool,
            "SELECT last_used_at FROM api_keys WHERE account_id = $1",
            account,
        )
        .await?;
        ensure!(last_used.is_some());

        let missing = with_authorization(&api, None).await?;
        ensure!(missing.status == StatusCode::UNAUTHORIZED);
        ensure!(missing.body["error"]["code"] == "api_key_missing");
        ensure!(missing.headers["www-authenticate"] == "Bearer realm=\"Phala Pay\"");

        let basic = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            format!("{key}:"),
        );
        let mut checksum_flipped = key.clone();
        let last = checksum_flipped.pop().context("key")?;
        checksum_flipped.push(if last == 'A' { 'B' } else { 'A' });
        let unknown = api_keys::generate(KeyKind::Secret, false)?;
        for authorization in [
            format!("Basic {basic}"),
            format!("Token {key}"),
            "Bearer".to_owned(),
            // Another vendor's key shape, built so no scanner mistakes it for a real key.
            format!("Bearer sk_{}_{}", "test", "x".repeat(24)),
            format!("Bearer {}", &key[..key.len() - 1]),
            format!("Bearer {checksum_flipped}"),
            format!("Bearer {}", unknown.as_str()),
        ] {
            let refused = with_authorization(&api, Some(&authorization)).await?;
            ensure!(
                refused.status == StatusCode::UNAUTHORIZED
                    && refused.body["error"]["code"] == "api_key_invalid",
                "{authorization}: {} {}",
                refused.status,
                refused.body
            );
        }

        // A rolled key keeps working until its expiry, then answers `api_key_expired`.
        let key_id = api.merchant(&key).get("/v1/api_keys").await?.body["data"][0]["id"]
            .as_str()
            .context("key id")?
            .to_owned();
        let rolled = api
            .merchant(&key)
            .post(
                &format!("/v1/api_keys/{key_id}/roll"),
                &json!({"expires_in": 3600}),
            )
            .await?
            .ok()?;
        let new_key = secret(&rolled)?;
        api.merchant(&key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::OK)?;
        api.merchant(&new_key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::OK)?;
        let old = api
            .merchant(&new_key)
            .get(&format!("/v1/api_keys/{key_id}"))
            .await?;
        ensure!(old.body["status"] == "expiring", "{}", old.body);
        ensure!(old.body["expires_at"].as_i64() > Some(Utc::now().timestamp() + 3500));
        sql::execute_for(
            &database.owner_pool,
            "UPDATE api_keys SET expires_at = now() - interval '1 second' WHERE id = $1",
            topup::ids::parse(topup::ids::API_KEY, &key_id).context("key id")?,
        )
        .await?;
        api.merchant(&key)
            .get("/v1/account")
            .await?
            .refused(StatusCode::UNAUTHORIZED, "api_key_expired")?;

        // A key rolling itself keeps working for at least an hour, so a roll whose response is
        // lost can be recovered with it: the replay names the new key, without its secret, and
        // the old key rolls that new key with no overlap, revoking it at once.
        let new_id = rolled["id"].as_str().context("id")?.to_owned();
        let self_roll = format!("/v1/api_keys/{new_id}/roll");
        for body in [json!({}), json!({"expires_in": 3599})] {
            let refused = api
                .merchant(&new_key)
                .post_keyed(&self_roll, &body, "self")
                .await?
                .refused(StatusCode::BAD_REQUEST, "parameter_invalid")?;
            ensure!(refused["param"] == "expires_in");
        }
        let hour = json!({"expires_in": 3600});
        let lost = api
            .merchant(&new_key)
            .post_keyed(&self_roll, &hour, "self")
            .await?
            .ok()?;
        let replayed = api
            .merchant(&new_key)
            .post_keyed(&self_roll, &hour, "self")
            .await?;
        ensure!(replayed.replayed());
        ensure!(replayed.body.get("secret").is_none());
        let lost_id = replayed.body["id"].as_str().context("id")?.to_owned();
        ensure!(lost_id == lost["id"]);
        let recovered = api
            .merchant(&new_key)
            .post(&format!("/v1/api_keys/{lost_id}/roll"), &json!({}))
            .await?
            .ok()?;
        let revoked = api.merchant(&secret(&lost)?).get("/v1/account").await?;
        ensure!(revoked.body["error"]["code"] == "api_key_invalid");
        api.merchant(&secret(&recovered)?)
            .get("/v1/account")
            .await?
            .expect(StatusCode::OK)?;
        Ok(())
    })
    .await
}

/// A secret key creates, lists, rolls, and revokes its mode's keys; the last active key cannot
/// be revoked, and every change is an event naming the acting key.
#[tokio::test]
async fn merchants_manage_their_keys_and_cannot_lock_themselves_out() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool, RateLimits::default());
        let (account, key) = seed_test_account(pool, "manage").await?;
        let first_id = api.merchant(&key).get("/v1/api_keys").await?.body["data"][0]["id"]
            .as_str()
            .context("id")?
            .to_owned();

        api.merchant(&key)
            .call(
                Method::DELETE,
                &format!("/v1/api_keys/{first_id}"),
                &Value::Null,
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "last_api_key")?;

        let long_name = "n".repeat(201);
        api.merchant(&key)
            .post("/v1/api_keys", &json!({"name": long_name}))
            .await?
            .expect(StatusCode::BAD_REQUEST)?;

        let created = api
            .merchant(&key)
            .post("/v1/api_keys", &json!({"name": "ci deploys"}))
            .await?
            .ok()?;
        ensure!(created["name"] == "ci deploys" && created["status"] == "active");
        ensure!(created["type"] == "secret" && created["livemode"] == false);
        let second = secret(&created)?;
        let second_id = created["id"].as_str().context("id")?.to_owned();
        let created_by: String = sql::value_for(
            pool,
            "SELECT created_by FROM api_keys WHERE id = $1",
            topup::ids::parse(topup::ids::API_KEY, &second_id).context("id")?,
        )
        .await?;
        ensure!(created_by == first_id);

        for body in [json!({"expires_in": 604_801}), json!({"expires_in": -1})] {
            api.merchant(&key)
                .post(&format!("/v1/api_keys/{second_id}/roll"), &body)
                .await?
                .expect(StatusCode::BAD_REQUEST)?;
        }
        let rolled = api
            .merchant(&key)
            .post(
                &format!("/v1/api_keys/{second_id}/roll"),
                &json!({"expires_in": 604_800}),
            )
            .await?
            .ok()?;
        ensure!(rolled["name"] == "ci deploys");
        api.merchant(&key)
            .post(&format!("/v1/api_keys/{second_id}/roll"), &json!({}))
            .await?
            .refused(StatusCode::BAD_REQUEST, "api_key_inactive")?;

        // With other active keys, a key may revoke itself; revoking twice returns it unchanged.
        let revoked = api
            .merchant(&key)
            .call(
                Method::DELETE,
                &format!("/v1/api_keys/{first_id}"),
                &Value::Null,
            )
            .await?
            .ok()?;
        ensure!(revoked["status"] == "revoked");
        api.merchant(&key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        let twice = api
            .merchant(&second)
            .call(
                Method::DELETE,
                &format!("/v1/api_keys/{first_id}"),
                &Value::Null,
            )
            .await?
            .ok()?;
        ensure!(twice["status"] == "revoked");

        let listed = api.merchant(&second).get("/v1/api_keys").await?;
        let statuses: Vec<Value> = listed.body["data"]
            .as_array()
            .context("data")?
            .iter()
            .map(|key| key["status"].clone())
            .collect();
        ensure!(
            statuses == [json!("active"), json!("expiring"), json!("revoked")],
            "{statuses:?}"
        );

        let events = events(pool, account).await?;
        let kinds: Vec<&str> = events.iter().map(|(kind, _, _)| kind.as_str()).collect();
        ensure!(
            kinds
                .iter()
                .filter(|kind| **kind == "api_key.created")
                .count()
                == 2
        );
        ensure!(kinds.contains(&"api_key.updated") && kinds.contains(&"api_key.revoked"));
        ensure!(
            events
                .iter()
                .all(|(_, livemode, actor)| !livemode && actor.starts_with("key_")),
            "{events:?}"
        );
        Ok(())
    })
    .await
}

/// Every merchant POST is idempotent per account and mode: a repeat of the same request replays
/// the first response, a different request with the same key is refused, and a key's secret is
/// never stored for replay.
#[tokio::test]
async fn posts_are_idempotent_per_account_and_mode() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool, RateLimits::default());
        let (account, key) = seed_test_account(pool, "idempotent").await?;
        let (_, other_key) = seed_test_account(pool, "other").await?;
        let create = |body: Value, key: String, idempotency_key: &'static str| {
            let api = &api;
            async move {
                api.merchant(&key)
                    .post_keyed("/v1/api_keys", &body, idempotency_key)
                    .await
            }
        };
        let count = || async {
            anyhow::Ok(
                sql::value_for::<i64, _>(
                    pool,
                    "SELECT count(*) FROM api_keys WHERE account_id = $1",
                    account,
                )
                .await?,
            )
        };

        let first = create(json!({"name": "a"}), key.clone(), "retry-1").await?;
        ensure!(first.status == StatusCode::OK && first.body.get("secret").is_some());
        ensure!(!first.headers.contains_key("idempotent-replayed"));
        let replay = create(json!({"name": "a"}), key.clone(), "\"retry-1\"").await?;
        ensure!(replay.status == StatusCode::OK);
        ensure!(replay.replayed());
        ensure!(replay.body["id"] == first.body["id"]);
        ensure!(
            replay.body.get("secret").is_none(),
            "secrets are never stored"
        );
        ensure!(count().await? == 2);
        let stored: String = sql::value_for(
            pool,
            "SELECT response::text FROM idempotency_keys WHERE account_id = $1 AND key = 'retry-1'",
            account,
        )
        .await?;
        ensure!(!stored.contains(&secret(&first.body)?), "{stored}");

        let other_body = create(json!({"name": "b"}), key.clone(), "retry-1").await?;
        ensure!(other_body.status == StatusCode::BAD_REQUEST);
        ensure!(other_body.body["error"]["type"] == "idempotency_error");
        ensure!(other_body.body["error"]["code"] == "idempotency_key_reused");
        let other_path = api
            .merchant(&key)
            .post_keyed("/v1/quotes", &json!({"name": "a"}), "retry-1")
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(other_path["error"]["type"] == "idempotency_error");

        // Keys are scoped per account and mode.
        let other_account = create(json!({"name": "a"}), other_key.clone(), "retry-1").await?;
        ensure!(other_account.status == StatusCode::OK);
        ensure!(!other_account.headers.contains_key("idempotent-replayed"));
        let live_key = seed::create_api_key(pool, account, true).await?;
        sql::execute_for(
            pool,
            "UPDATE accounts SET charges_enabled = true WHERE id = $1",
            account,
        )
        .await?;
        let other_mode = create(json!({"name": "a"}), live_key, "retry-1").await?;
        ensure!(other_mode.status == StatusCode::OK && other_mode.body["livemode"] == true);
        ensure!(!other_mode.headers.contains_key("idempotent-replayed"));

        // A request that failed validation did not execute and is not saved (Stripe): the same
        // key then runs a corrected request.
        let long = json!({"name": "n".repeat(201)});
        let refused = create(long.clone(), key.clone(), "retry-2").await?;
        ensure!(refused.status == StatusCode::BAD_REQUEST);
        ensure!(refused.body["error"]["code"] == "parameter_invalid");
        let refused_again = create(long, key.clone(), "retry-2").await?;
        ensure!(refused_again.status == StatusCode::BAD_REQUEST);
        ensure!(!refused_again.headers.contains_key("idempotent-replayed"));
        let corrected = create(json!({"name": "b"}), key.clone(), "retry-2").await?;
        ensure!(corrected.status == StatusCode::OK, "{}", corrected.body);

        // A request that executed and failed is saved and replayed as it failed.
        let revoked = corrected.body["id"].as_str().context("id")?.to_owned();
        api.merchant(&key)
            .call(
                Method::DELETE,
                &format!("/v1/api_keys/{revoked}"),
                &Value::Null,
            )
            .await?
            .ok()?;
        let roll = format!("/v1/api_keys/{revoked}/roll");
        let inactive = api
            .merchant(&key)
            .post_keyed(&roll, &json!({}), "retry-3")
            .await?
            .refused(StatusCode::BAD_REQUEST, "api_key_inactive")?;
        let replayed = api
            .merchant(&key)
            .post_keyed(&roll, &json!({}), "retry-3")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        ensure!(replayed.replayed());
        ensure!(replayed.body["error"] == inactive);

        // A request still running holds its key; one that never finished frees it after a
        // minute; after 24 hours a key may be used for anything.
        let before = count().await?;
        sqlx::query(
            "INSERT INTO idempotency_keys (account_id, livemode, key, fingerprint) \
             VALUES ($1, false, 'running', $2)",
        )
        .bind(account)
        .bind(vec![0_u8; 32])
        .execute(pool)
        .await?;
        let running = create(json!({"name": "a"}), key.clone(), "running").await?;
        ensure!(
            running.status == StatusCode::BAD_REQUEST,
            "another fingerprint"
        );
        let fingerprint: Vec<u8> = {
            let mut digest = <sha2::Sha256 as sha2::Digest>::new();
            sha2::Digest::update(&mut digest, b"POST\0/v1/api_keys\0{\"name\":\"a\"}");
            sha2::Digest::finalize(digest).to_vec()
        };
        sqlx::query(
            "UPDATE idempotency_keys SET fingerprint = $2 WHERE account_id = $1 AND key = \
                'running'",
        )
        .bind(account)
        .bind(&fingerprint)
        .execute(pool)
        .await?;
        let in_use = create(json!({"name": "a"}), key.clone(), "running").await?;
        ensure!(in_use.status == StatusCode::CONFLICT, "{}", in_use.body);
        ensure!(in_use.body["error"]["code"] == "idempotency_key_in_use");
        sql::execute_for(
            pool,
            "UPDATE idempotency_keys SET created_at = now() - interval '2 minutes' \
             WHERE account_id = $1 AND key = 'running'",
            account,
        )
        .await?;
        let taken_over = create(json!({"name": "a"}), key.clone(), "running").await?;
        ensure!(taken_over.status == StatusCode::OK, "{}", taken_over.body);
        ensure!(count().await? == before + 1);
        sql::execute_for(
            pool,
            "UPDATE idempotency_keys SET created_at = now() - interval '25 hours' \
             WHERE account_id = $1 AND key = 'running'",
            account,
        )
        .await?;
        let reused = create(json!({"name": "c"}), key.clone(), "running").await?;
        ensure!(reused.status == StatusCode::OK && reused.body["name"] == "c");
        let pruned: i64 = sql::value(
            pool,
            "SELECT count(*) FROM idempotency_keys WHERE created_at < now() - interval '24 hours'",
        )
        .await?;
        ensure!(pruned == 0);
        Ok(())
    })
    .await
}

/// Keys older than 24 hours are pruned in the background, every account's, not by a request's
/// claim; a key a claim holds is skipped, not waited for.
#[tokio::test]
async fn expired_idempotency_keys_are_pruned_off_the_request_path() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool, RateLimits::default());
        let (account, key) = seed_test_account(pool, "pruned").await?;
        let (other, _) = seed_test_account(pool, "other").await?;
        for (owner, key, age) in [
            (account, "old", "25 hours"),
            (other, "old", "25 hours"),
            (other, "held", "25 hours"),
            (other, "fresh", "23 hours"),
        ] {
            sqlx::query(
                "INSERT INTO idempotency_keys (account_id, livemode, key, fingerprint, created_at) \
                 VALUES ($1, false, $2, $3, now() - $4::interval)",
            )
            .bind(owner)
            .bind(key)
            .bind(vec![0_u8; 32])
            .bind(age)
            .execute(pool)
            .await?;
        }
        let keys = || async {
            let mut keys = sqlx::query_scalar::<_, String>(
                "SELECT account_id::text || '/' || key FROM idempotency_keys",
            )
            .fetch_all(pool)
            .await?;
            keys.sort();
            anyhow::Ok(keys)
        };

        // A claim leaves the other account's expired keys alone.
        api.merchant(&key)
            .post_keyed("/v1/api_keys", &json!({"name": "a"}), "new")
            .await?
            .ok()?;
        let mut expected = vec![
            format!("{account}/new"),
            format!("{account}/old"),
            format!("{other}/fresh"),
            format!("{other}/held"),
            format!("{other}/old"),
        ];
        expected.sort();
        ensure!(keys().await? == expected);

        let pruner = topup::api::IdempotencyKeyPruner::new(pool.clone(), Duration::from_secs(600));
        let mut claim = pool.begin().await?;
        sqlx::query(
            "SELECT 1 FROM idempotency_keys WHERE account_id = $1 AND key = 'held' FOR UPDATE",
        )
        .bind(other)
        .execute(&mut *claim)
        .await?;
        let pruned = tokio::time::timeout(Duration::from_secs(5), pruner.prune_once()).await??;
        ensure!(pruned == 2, "{pruned}");
        let mut expected = vec![
            format!("{account}/new"),
            format!("{other}/fresh"),
            format!("{other}/held"),
        ];
        expected.sort();
        ensure!(keys().await? == expected);
        claim.rollback().await?;
        ensure!(pruner.prune_once().await? == 1);
        ensure!(keys().await?.len() == 2);
        Ok(())
    })
    .await
}

/// A request's changes and its saved response commit in one transaction (Brandur Leach,
/// "Implementing Stripe-like Idempotency Keys in Postgres"): when the response cannot be saved,
/// nothing is created, and a repeat after the takeover interval runs the request once. A
/// response the client never received is replayed, never run again.
#[tokio::test]
async fn a_saved_result_commits_with_the_changes_it_reports() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool, RateLimits::default());
        let (account, key) = seed_test_account(pool, "atomic").await?;
        let body = json!({"name": "atomic"});
        let create = || {
            api.merchant(&key)
                .post_keyed("/v1/api_keys", &body, "atomic")
        };
        let count = || async {
            anyhow::Ok(
                sql::value_for::<i64, _>(
                    pool,
                    "SELECT count(*) FROM api_keys WHERE account_id = $1",
                    account,
                )
                .await?,
            )
        };
        let age_key = || async {
            sqlx::query(
                "UPDATE idempotency_keys SET created_at = now() - interval '2 minutes' \
                 WHERE account_id = $1 AND key = 'atomic'",
            )
            .bind(account)
            .execute(pool)
            .await
        };
        let before = count().await?;

        // Saving the response fails, as when the process stops before it: the key the request
        // created is rolled back with it, and the request keeps holding its idempotency key.
        for statement in [
            "CREATE FUNCTION fail_save() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'response not saved'; END $$",
            "CREATE TRIGGER fail_save BEFORE UPDATE ON idempotency_keys FOR EACH ROW \
             WHEN (NEW.response IS NOT NULL) EXECUTE FUNCTION fail_save()",
        ] {
            sqlx::query(statement).execute(&database.owner_pool).await?;
        }
        let failed = create().await?;
        ensure!(
            failed.status == StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            failed.body
        );
        ensure!(
            count().await? == before,
            "nothing commits without its saved response"
        );
        sql::execute(&database.owner_pool, "DROP FUNCTION fail_save() CASCADE").await?;
        let in_use = create().await?;
        ensure!(in_use.status == StatusCode::CONFLICT, "{}", in_use.body);
        ensure!(count().await? == before);

        // After the takeover interval the repeat runs the request, once.
        age_key().await?;
        let ran = create().await?;
        ensure!(ran.status == StatusCode::OK, "{}", ran.body);
        ensure!(!ran.headers.contains_key("idempotent-replayed"));
        ensure!(count().await? == before + 1);

        // Its response is lost on the way back: a repeat, however late, replays it.
        age_key().await?;
        let replayed = create().await?;
        ensure!(replayed.status == StatusCode::OK, "{}", replayed.body);
        ensure!(replayed.replayed());
        ensure!(replayed.body["id"] == ran.body["id"]);
        ensure!(count().await? == before + 1, "the request ran once");
        Ok(())
    })
    .await
}

/// Cancellation while saving a response rolls back the business write with the result. A
/// cancelled claim is recoverable after the existing takeover interval; a committed result
/// remains replayable if the client disappears just after commit.
#[tokio::test]
async fn cancelled_idempotent_handler_rolls_back_and_can_be_retried() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool, RateLimits::default());
        let (account, key) = seed_test_account(pool, "cancelled").await?;
        let before: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM api_keys WHERE account_id=$1",
            account,
        )
        .await?;
        for statement in [
            "CREATE FUNCTION pause_save() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
                PERFORM pg_advisory_xact_lock(987654321); RETURN NEW; END $$",
            "CREATE TRIGGER pause_save BEFORE UPDATE ON idempotency_keys FOR EACH ROW WHEN \
                (NEW.response IS NOT NULL) EXECUTE FUNCTION pause_save()",
        ] {
            sqlx::query(statement).execute(&database.owner_pool).await?;
        }
        let mut gate = database.owner_pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(987654321)")
            .execute(&mut *gate)
            .await?;
        let body = json!({"name":"cancelled"});
        let mut request = merchant_request(
            Method::POST,
            "/v1/api_keys",
            serde_json::to_vec(&body)?,
            &key,
        );
        request
            .headers_mut()
            .insert("idempotency-key", "cancelled".parse()?);
        let running = tokio::spawn(api.send(request));
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let blocked: bool = sql::value(
                    &database.owner_pool,
                    "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype='advisory' AND NOT \
                    granted AND objid=987654321 AND database=(SELECT oid FROM pg_database WHERE \
                    datname=current_database()))",
                )
                .await?;
                if blocked {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            anyhow::Ok(())
        })
        .await??;
        running.abort();
        ensure!(running.await.unwrap_err().is_cancelled());
        gate.rollback().await?;
        // Drain the cancelled connection's queued rollback before inspecting the result.
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let locked: bool = sql::value(
                    &database.owner_pool,
                    "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype='advisory' AND \
                    objid=987654321 AND database=(SELECT oid FROM pg_database WHERE \
                    datname=current_database()))",
                )
                .await?;
                if !locked {
                    break;
                }
                sql::execute(pool, "SELECT 1").await?;
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            anyhow::Ok(())
        })
        .await??;
        let after: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM api_keys WHERE account_id=$1",
            account,
        )
        .await?;
        ensure!(after == before, "cancelled business write committed");
        let response: Option<Value> = sql::value_for(
            pool,
            "SELECT response FROM idempotency_keys WHERE account_id=$1 AND key='cancelled'",
            account,
        )
        .await?;
        ensure!(response.is_none(), "cancelled response committed");
        sql::execute(&database.owner_pool, "DROP FUNCTION pause_save() CASCADE").await?;
        sql::execute_for(
            pool,
            "UPDATE idempotency_keys SET created_at=now()-interval '2 minutes' WHERE \
            account_id=$1 AND key='cancelled'",
            account,
        )
        .await?;
        let retried = api
            .merchant(&key)
            .post_keyed("/v1/api_keys", &body, "cancelled")
            .await?;
        ensure!(retried.status == StatusCode::OK, "{}", retried.body);
        let replay = api
            .merchant(&key)
            .post_keyed("/v1/api_keys", &body, "cancelled")
            .await?;
        ensure!(replay.headers["idempotent-replayed"] == "true");
        ensure!(replay.body["id"] == retried.body["id"]);
        let count: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM api_keys WHERE account_id=$1",
            account,
        )
        .await?;
        ensure!(count == before + 1);
        Ok(())
    })
    .await
}

/// Authorization runs before the idempotency layer, as Stripe's: a restricted key cannot replay
/// the response to a request it may not make, and its `403` does not take the key, so the same
/// request by a secret key then runs.
#[tokio::test]
async fn authorization_runs_before_an_idempotent_replay() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool, RateLimits::default());
        let (_, key) = seed_test_account(pool, "authorized").await?;
        let restricted = api
            .merchant(&key)
            .post(
                "/v1/api_keys",
                &json!({"type": "restricted", "permissions": ["quotes.read"]}),
            )
            .await?
            .expect(StatusCode::OK)?;
        let restricted = secret(&restricted.body)?;
        let create = |name: &'static str, key: String, idempotency_key: &'static str| {
            let api = &api;
            async move {
                api.merchant(&key)
                    .post_keyed("/v1/api_keys", &json!({"name": name}), idempotency_key)
                    .await
            }
        };

        // A `HEAD` needs what its `GET` needs.
        api.merchant(&key)
            .call(Method::HEAD, "/v1/account", &Value::Null)
            .await?
            .expect(StatusCode::OK)?;
        api.merchant(&restricted)
            .call(Method::HEAD, "/v1/api_keys", &Value::Null)
            .await?
            .expect(StatusCode::FORBIDDEN)?;

        let created = create("ci", key.clone(), "shared").await?;
        ensure!(created.status == StatusCode::OK, "{}", created.body);
        let refused = create("ci", restricted.clone(), "shared").await?;
        ensure!(refused.status == StatusCode::FORBIDDEN, "{}", refused.body);
        ensure!(refused.body["error"]["code"] == "permission_denied");
        ensure!(!refused.headers.contains_key("idempotent-replayed"));

        let denied = create("later", restricted, "fresh").await?;
        ensure!(denied.status == StatusCode::FORBIDDEN, "{}", denied.body);
        let ran = create("later", key.clone(), "fresh").await?;
        ensure!(ran.status == StatusCode::OK, "{}", ran.body);
        ensure!(!ran.headers.contains_key("idempotent-replayed"));
        ensure!(ran.body["name"] == "later" && ran.body.get("secret").is_some());
        Ok(())
    })
    .await
}

/// Each account and mode has its own rate limit, and test mode shares a platform ceiling. The
/// harness's limiter clock stands still, so every request lands in the same instant: with limits
/// of a few per second, a real clock refills a token within the test's own requests.
#[tokio::test]
async fn requests_are_rate_limited_per_account_and_mode() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(
            pool,
            RateLimits {
                live: 3,
                test: 2,
                test_platform: 3,
            },
        );
        let (account, test_key) = seed_test_account(pool, "limited").await?;
        sql::execute_for(
            pool,
            "UPDATE accounts SET charges_enabled = true WHERE id = $1",
            account,
        )
        .await?;
        let live_key = seed::create_api_key(pool, account, true).await?;
        let (_, other_key) = seed_test_account(pool, "neighbour").await?;

        let mut statuses = Vec::new();
        for _ in 0..3 {
            statuses.push(api.merchant(&test_key).get("/v1/account").await?.status);
        }
        ensure!(
            statuses
                == [
                    StatusCode::OK,
                    StatusCode::OK,
                    StatusCode::TOO_MANY_REQUESTS
                ],
            "{statuses:?}"
        );
        let limited = api.merchant(&test_key).get("/v1/account").await?;
        ensure!(limited.body["error"]["code"] == "rate_limit");
        // The live mode of the same account has its own limit.
        for _ in 0..3 {
            api.merchant(&live_key)
                .get("/v1/account")
                .await?
                .expect(StatusCode::OK)?;
        }
        api.merchant(&live_key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::TOO_MANY_REQUESTS)?;
        // Another test account has its own limit but shares the test-mode ceiling of 3, of
        // which the first account used 2.
        api.merchant(&other_key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::OK)?;
        api.merchant(&other_key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::TOO_MANY_REQUESTS)?;
        Ok(())
    })
    .await
}

/// Restricted keys (design PR 12, Stripe's restricted keys): a secret key creates one with a
/// subset of the grantable permissions, a `write` includes its `read`, and the key reaches only
/// what it holds. No grant lets it manage keys, treasuries, webhook endpoints, webhook keys, or
/// account settings, and it cannot create keys itself.
#[tokio::test]
async fn restricted_keys_hold_only_their_grants() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let limits = RateLimits {
            live: 1_000,
            test: 1_000,
            test_platform: 1_000,
        };
        let api = service(pool, limits);
        let (account, key) = seed_test_account(pool, "restricted").await?;

        let create = |body: Value| {
            let api = &api;
            let key = key.clone();
            async move { api.merchant(&key).post("/v1/api_keys", &body).await }
        };
        for (body, param) in [
            (
                json!({"type": "restricted", "permissions": ["api_keys.write"]}),
                "permissions",
            ),
            (
                json!({"type": "restricted", "permissions": ["treasury.write"]}),
                "permissions",
            ),
            (
                json!({"type": "restricted", "permissions": ["endpoints.write"]}),
                "permissions",
            ),
            (
                json!({"type": "restricted", "permissions": ["account.write"]}),
                "permissions",
            ),
            (
                json!({"type": "restricted", "permissions": ["quotes.admin"]}),
                "permissions",
            ),
            (
                json!({"type": "restricted", "permissions": []}),
                "permissions",
            ),
            (json!({"type": "restricted"}), "permissions"),
            (json!({"permissions": ["quotes.read"]}), "permissions"),
            (json!({"type": "publishable"}), "type"),
        ] {
            let refused = create(body.clone()).await?;
            ensure!(
                refused.status == StatusCode::BAD_REQUEST,
                "{body}: {}",
                refused.body
            );
            ensure!(
                refused.body["error"]["param"] == param,
                "{body}: {}",
                refused.body
            );
        }

        let created = create(json!({
            "name": "checkout server",
            "type": "restricted",
            "permissions": ["quotes.write", "deposit_addresses.write", "deposits.read",
                            "events.read", "refunds.read", "account.read"],
        }))
        .await?;
        ensure!(created.status == StatusCode::OK, "{}", created.body);
        ensure!(created.body["type"] == "restricted");
        let runtime = secret(&created.body)?;
        ensure!(runtime.starts_with("ppay_rk_test_"));
        ensure!(
            api_keys::check_format(&runtime).map(|format| format.kind) == Some(KeyKind::Restricted)
        );
        ensure!(
            created.body["permissions"]
                == json!([
                    "account.read",
                    "deposit_addresses.read",
                    "deposit_addresses.write",
                    "deposits.read",
                    "events.read",
                    "quotes.read",
                    "quotes.write",
                    "refunds.read",
                ]),
            "{}",
            created.body
        );
        let runtime_id = created.body["id"].as_str().context("id")?.to_owned();

        // What the runtime key reaches.
        for path in [
            "/v1/account",
            "/v1/payment_settings",
            "/v1/config",
            "/v1/quotes",
            "/v1/deposit_addresses",
            "/v1/deposits",
            "/v1/refunds",
            "/v1/events",
        ] {
            api.merchant(&runtime).get(path).await?.ok()?;
        }
        // What it does not: reads it was not granted, and every management write.
        let treasury = "trs_4d8a2c6e0b1f47a3c5e7d9b1a3c5e7f9";
        let denied: Vec<(Method, String, Option<Value>)> = vec![
            (Method::GET, "/v1/webhook_endpoints".to_owned(), None),
            (Method::GET, "/v1/treasuries".to_owned(), None),
            (Method::GET, "/v1/balance".to_owned(), None),
            (Method::GET, "/v1/api_keys".to_owned(), None),
            (
                Method::POST,
                "/v1/api_keys".to_owned(),
                Some(json!({"name": "escalate"})),
            ),
            (
                Method::POST,
                format!("/v1/api_keys/{runtime_id}/roll"),
                Some(json!({"expires_in": 0})),
            ),
            (Method::DELETE, format!("/v1/api_keys/{runtime_id}"), None),
            (
                Method::POST,
                "/v1/treasuries/challenge".to_owned(),
                Some(json!({"chain_id": 11_155_111,
                            "address": "0x936c1991f8da9a919fa11b557a3514719f5a4504"})),
            ),
            (
                Method::POST,
                format!("/v1/treasuries/{treasury}/cancel"),
                None,
            ),
            (
                Method::POST,
                format!("/v1/treasuries/{treasury}/pause"),
                None,
            ),
            (
                Method::POST,
                format!("/v1/treasuries/{treasury}/resume"),
                None,
            ),
            (
                Method::POST,
                "/v1/webhook_endpoints".to_owned(),
                Some(json!({"url": "https://attacker.example/hook",
                            "enabled_events": ["*"]})),
            ),
            (
                Method::POST,
                "/v1/account/webhook_keys/roll".to_owned(),
                Some(json!({"expires_in": 0})),
            ),
            // A restricted key reads the payment settings but never widens what is accepted.
            (
                Method::POST,
                "/v1/payment_settings".to_owned(),
                Some(json!({"chains": []})),
            ),
            (
                Method::POST,
                "/v1/account/pause".to_owned(),
                Some(json!({"scopes": ["quotes"]})),
            ),
            (
                Method::POST,
                "/v1/refunds".to_owned(),
                Some(json!({"deposit": "dep_8a1f4e2b6c3d49e0a7b5c1d2e3f40516",
                            "destination_address": "0x0f45147a02e4c9d91aff20024e22095536fd5053"})),
            ),
        ];
        for (method, path, body) in denied {
            let refused = api
                .merchant(&runtime)
                .call(method.clone(), &path, &body.unwrap_or_default())
                .await?
                .expect(StatusCode::FORBIDDEN)?;
            ensure!(
                refused.body["error"]["code"] == "permission_denied",
                "{method} {path}: {} {}",
                refused.status,
                refused.body
            );
        }

        // A grantable read is reachable once granted.
        let reader =
            create(json!({"type": "restricted", "permissions": ["endpoints.read"]})).await?;
        ensure!(reader.status == StatusCode::OK, "{}", reader.body);
        let reader = secret(&reader.body)?;
        api.merchant(&reader)
            .get("/v1/webhook_endpoints")
            .await?
            .expect(StatusCode::OK)?;
        api.merchant(&reader)
            .get("/v1/quotes")
            .await?
            .expect(StatusCode::FORBIDDEN)?;

        // Rolling a restricted key keeps its kind and grants; it never counts as the mode's
        // last lasting key, so the secret key cannot be revoked in its favour.
        let rolled = api
            .merchant(&key)
            .post(
                &format!("/v1/api_keys/{runtime_id}/roll"),
                &json!({"expires_in": 0}),
            )
            .await?
            .ok()?;
        ensure!(rolled["type"] == "restricted");
        ensure!(rolled["permissions"] == created.body["permissions"]);
        ensure!(secret(&rolled)?.starts_with("ppay_rk_test_"));
        let secret_id = api.merchant(&key).get("/v1/api_keys").await?.body["data"]
            .as_array()
            .context("data")?
            .iter()
            .find(|listed| listed["type"] == "secret")
            .and_then(|listed| listed["id"].as_str())
            .context("secret key id")?
            .to_owned();
        let last = api
            .merchant(&key)
            .call(
                Method::DELETE,
                &format!("/v1/api_keys/{secret_id}"),
                &Value::Null,
            )
            .await?;
        ensure!(
            last.body["error"]["code"] == "last_api_key",
            "{}",
            last.body
        );

        let created_events = events(pool, account)
            .await?
            .into_iter()
            .filter(|(kind, _, _)| kind == "api_key.created")
            .count();
        ensure!(created_events == 3, "{created_events}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn slow_bodies_do_not_shed_database_health_checks() -> Result<()> {
    support::with_database(async |database| {
        use std::future::Future as _;
        use std::task::Poll;
        let api = service(&database.app_pool, RateLimits::default());
        let stalled = || {
            // Only a signed request waits for its body.
            let mut request = signed_request(
                Method::POST,
                "/v1/admin/accounts",
                Vec::new(),
                ADMIN_KID,
                &api::admin_key(),
                Utc::now().timestamp(),
            );
            *request.body_mut() = axum::body::Body::from_stream(futures_util::stream::pending::<
                Result<axum::body::Bytes, std::io::Error>,
            >());
            request
        };
        let mut requests = (0..256)
            .map(|_| Box::pin(api.send(stalled())))
            .collect::<Vec<_>>();
        std::future::poll_fn(|cx| {
            for request in &mut requests {
                assert!(
                    request.as_mut().poll(cx).is_pending(),
                    "slow body unexpectedly completed before saturation"
                );
            }
            Poll::Ready(())
        })
        .await;
        api.send(stalled())
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        let started = std::time::Instant::now();
        api.public_get("/healthz").await?.ok()?;
        println!(
            "SLOW BODY admitted=256 health_status=200 health_elapsed={:?}",
            started.elapsed()
        );
        drop(requests);
        Ok(())
    })
    .await
}
