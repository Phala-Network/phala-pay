//! Webhook endpoints and events through the API (design D11, §11, §13), in process
//! against PostgreSQL. Delivery itself is tested in `outbox.rs`.

use crate::support;
use crate::support::api::{self, Answer, Api, Merchant};
use crate::support::sql;

use anyhow::{Result, ensure};
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use sqlx::PgPool;
use topup::api::{AppState, PublicOrigin};

use crate::support::seed::{self, NewAccount};

/// A service behind an `https` origin, as deployed: URLs are held to the scheme and port rules.
fn service(pool: &PgPool) -> Result<Api> {
    Ok(Api::new(AppState {
        public_origin: PublicOrigin::parse("https://api.test")?,
        ..api::state(pool, api::route_set(Vec::new()))
    }))
}

async fn create(merchant: &Merchant, url: &str) -> Result<Answer> {
    merchant
        .post(
            "/v1/webhook_endpoints",
            &json!({ "url": url, "enabled_events": ["deposit.credited"] }),
        )
        .await
}

/// A live account and its caller of each mode, live first.
async fn account(pool: &PgPool, api: &Api, name: &str) -> Result<(String, Merchant, Merchant)> {
    let account = seed::create_account(pool, &NewAccount::named(name)).await?;
    let live = seed::create_api_key(pool, account.id, true).await?;
    let test = seed::create_api_key(pool, account.id, false).await?;
    Ok((account.public_id, api.merchant(&live), api.merchant(&test)))
}

fn id(answer: &Answer) -> String {
    answer.body["id"].as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn endpoints_are_created_listed_updated_and_deleted() -> Result<()> {
    support::with_database(async |context| {
        let pool = &context.app_pool;
        let api = service(pool)?;
        let (account, live, test) = account(pool, &api, "merchant").await?;

        // Live mode takes https on 443 only; test mode also http on 80.
        for url in [
            "http://merchant.example/hooks",
            "https://merchant.example:8443/hooks",
            "https://user:secret@merchant.example/hooks",
        ] {
            let refused = create(&live, url).await?;
            ensure!(
                refused.status == StatusCode::BAD_REQUEST,
                "{url}: {}",
                refused.body
            );
            ensure!(refused.body["error"]["param"] == "url", "{}", refused.body);
        }
        let unknown = live
            .post(
                "/v1/webhook_endpoints",
                &json!({"url": "https://merchant.example/hooks", "enabled_events": ["deposit.*"]}),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(unknown["error"]["param"] == "enabled_events");
        let test_endpoint = create(&test, "http://merchant.example/hooks").await?;
        ensure!(
            test_endpoint.status == StatusCode::OK,
            "{}",
            test_endpoint.body
        );
        ensure!(test_endpoint.body["livemode"] == false);

        let created = live
            .post(
                "/v1/webhook_endpoints",
                &json!({
                    "url": "https://merchant.example/hooks",
                    "enabled_events": ["deposit.credited", "refund.failed"],
                    "description": "orders",
                    "metadata": { "team": "payments" },
                }),
            )
            .await?
            .expect(StatusCode::OK)?;
        let endpoint = id(&created);
        ensure!(endpoint.starts_with("we_"));
        ensure!(created.body["object"] == "webhook_endpoint" && created.body["livemode"] == true);
        ensure!(created.body["status"] == "enabled" && created.body["disabled_reason"].is_null());
        ensure!(created.body["enabled_events"] == json!(["deposit.credited", "refund.failed"]));
        ensure!(created.body["metadata"] == json!({ "team": "payments" }));
        ensure!(created.body.get("deleted").is_none());

        let listed = live.get("/v1/webhook_endpoints").await?;
        ensure!(
            listed.body["data"].as_array().map(Vec::len) == Some(1),
            "{}",
            listed.body
        );
        ensure!(
            live.get(&format!("/v1/webhook_endpoints/{endpoint}"))
                .await?
                .body
                == created.body
        );

        let updated = live
            .post(
                &format!("/v1/webhook_endpoints/{endpoint}"),
                &json!({
                    "url": "https://hooks.merchant.example/v2",
                    "description": "",
                    "metadata": { "team": "", "tier": "1" },
                    "disabled": true,
                }),
            )
            .await?
            .ok()?;
        ensure!(updated["url"] == "https://hooks.merchant.example/v2");
        ensure!(updated["description"].is_null());
        ensure!(updated["metadata"] == json!({ "tier": "1" }));
        ensure!(updated["status"] == "disabled" && updated["disabled_reason"].is_null());

        let deleted = live
            .call(
                Method::DELETE,
                &format!("/v1/webhook_endpoints/{endpoint}"),
                &Value::Null,
            )
            .await?;
        ensure!(
            deleted.body
                == json!({ "id": endpoint, "object": "webhook_endpoint", "deleted": true })
        );
        live.get(&format!("/v1/webhook_endpoints/{endpoint}"))
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        ensure!(live.get("/v1/webhook_endpoints").await?.body["data"] == json!([]));

        // The audit log: every change is an event naming the key that made it.
        let events = live
            .get("/v1/events?type=webhook_endpoint.*")
            .await?
            .expect(StatusCode::OK)?;
        let data = events.body["data"].as_array().cloned().unwrap_or_default();
        let types: Vec<&str> = data
            .iter()
            .filter_map(|event| event["type"].as_str())
            .collect();
        ensure!(
            types
                == [
                    "webhook_endpoint.deleted",
                    "webhook_endpoint.updated",
                    "webhook_endpoint.created"
                ],
            "{types:?}"
        );
        let key_id: String = sql::value_for(
            pool,
            "SELECT 'key_' || replace(id::text, '-', '') FROM api_keys \
         WHERE key_hash = sha256($1::bytea)",
            live.key.as_bytes(),
        )
        .await?;
        for event in &data {
            ensure!(event["actor"] == key_id.as_str() && event["account"] == account.as_str());
            ensure!(
                event["livemode"] == true && event["data"]["object"]["id"] == endpoint.as_str()
            );
        }
        let update = data.get(1).cloned().unwrap_or_default();
        ensure!(update["data"]["previous_attributes"]["url"] == "https://merchant.example/hooks");
        ensure!(update["data"]["previous_attributes"]["status"] == "enabled");
        ensure!(
            data.first()
                .is_some_and(|event| event["data"]["object"]["deleted"] == true)
        );
        let one = live
            .get(&format!(
                "/v1/events/{}",
                data.first()
                    .map(|event| event["id"].clone())
                    .unwrap_or_default()
                    .as_str()
                    .unwrap_or_default()
            ))
            .await?
            .ok()?;
        ensure!(Some(&one) == data.first());

        // Pagination and the other mode's events.
        let page = live
            .get("/v1/events?type=webhook_endpoint.*&limit=1")
            .await?;
        ensure!(page.body["has_more"] == true);
        let after = page.body["data"][0]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let next = live
            .get(&format!(
                "/v1/events?type=webhook_endpoint.*&limit=5&starting_after={after}"
            ))
            .await?;
        ensure!(
            next.body["data"].as_array().map(Vec::len) == Some(2) && next.body["has_more"] == false
        );
        let test_events = test.get("/v1/events").await?;
        ensure!(
            test_events.body["data"].as_array().map(Vec::len) == Some(1),
            "{}",
            test_events.body
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_mode_has_at_most_sixteen_endpoints() -> Result<()> {
    support::with_database(async |context| {
        let pool = &context.app_pool;
        let api = service(pool)?;
        let (_, live, test) = account(pool, &api, "merchant").await?;
        let mut first = String::new();
        for number in 0..16 {
            let created =
                create(&live, &format!("https://merchant.example/hooks/{number}")).await?;
            ensure!(created.status == StatusCode::OK, "{}", created.body);
            if number == 0 {
                first = id(&created);
            }
        }
        let over = create(&live, "https://merchant.example/hooks/16").await?;
        ensure!(over.status == StatusCode::BAD_REQUEST);
        ensure!(
            over.body["error"]["code"] == "webhook_endpoint_cap_exceeded",
            "{}",
            over.body
        );
        // The limit is per mode, and a deleted endpoint frees its place.
        ensure!(
            create(&test, "https://merchant.example/hooks")
                .await?
                .status
                == StatusCode::OK
        );
        live.call(
            Method::DELETE,
            &format!("/v1/webhook_endpoints/{first}"),
            &Value::Null,
        )
        .await?;
        create(&live, "https://merchant.example/hooks/16")
            .await?
            .expect(StatusCode::OK)?;
        Ok(())
    })
    .await
}

/// Another account's, or the other mode's, endpoints and events answer like missing ones.
#[tokio::test]
async fn endpoints_and_events_are_not_found_across_accounts_and_modes() -> Result<()> {
    support::with_database(async |context| {
        let pool = &context.app_pool;
        let api = service(pool)?;
        let (_, own, own_test) = account(pool, &api, "own").await?;
        let (_, other, _) = account(pool, &api, "other").await?;
        let endpoint = id(&create(&own, "https://own.example/hooks").await?);
        let other_endpoint = id(&create(&other, "https://other.example/hooks").await?);
        let events = own.get("/v1/events").await?;
        let event = events.body["data"][0]["id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        ensure!(event.starts_with("evt_"));

        for key in [&other, &own_test] {
            let path = format!("/v1/webhook_endpoints/{endpoint}");
            ensure!(key.get(&path).await?.status == StatusCode::NOT_FOUND);
            key.post(&path, &json!({ "disabled": true }))
                .await?
                .expect(StatusCode::NOT_FOUND)?;
            key.call(Method::DELETE, &path, &Value::Null)
                .await?
                .expect(StatusCode::NOT_FOUND)?;
            key.post(&format!("{path}/test"), &json!({}))
                .await?
                .expect(StatusCode::NOT_FOUND)?;
            ensure!(key.get(&format!("/v1/events/{event}")).await?.status == StatusCode::NOT_FOUND);
            key.post(
                &format!("/v1/events/{event}/resend"),
                &json!({ "webhook_endpoint": endpoint }),
            )
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        }
        // Nor may an account resend its event to another account's endpoint.
        let foreign = own
            .post(
                &format!("/v1/events/{event}/resend"),
                &json!({ "webhook_endpoint": other_endpoint }),
            )
            .await?
            .expect(StatusCode::NOT_FOUND)?
            .body;
        ensure!(
            foreign["error"]["param"] == "webhook_endpoint",
            "{}",
            foreign
        );
        let listed = own_test.get("/v1/webhook_endpoints").await?;
        ensure!(listed.body["data"] == json!([]));
        let unchanged = own
            .get(&format!("/v1/webhook_endpoints/{endpoint}"))
            .await?;
        ensure!(unchanged.body["status"] == "enabled");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn events_are_resent_and_endpoints_tested_through_the_api() -> Result<()> {
    support::with_database(async |context| {
        let pool = &context.app_pool;
        let api = service(pool)?;
        let (_, live, _) = account(pool, &api, "merchant").await?;
        let endpoint = id(&create(&live, "https://merchant.example/hooks").await?);
        let created = live.get("/v1/events").await?.body["data"][0].clone();
        ensure!(created["type"] == "webhook_endpoint.created" && created["pending_webhooks"] == 1);
        let event = created["id"].as_str().unwrap_or_default().to_owned();

        let tested = live
            .post(
                &format!("/v1/webhook_endpoints/{endpoint}/test"),
                &json!({}),
            )
            .await?
            .ok()?;
        ensure!(tested["type"] == "webhook_endpoint.test" && tested["pending_webhooks"] == 1);
        ensure!(tested["data"]["object"]["id"] == endpoint.as_str());

        sql::execute(pool, "UPDATE webhook_deliveries SET delivered_at = now()").await?;
        let resent = live
            .post(
                &format!("/v1/events/{event}/resend"),
                &json!({ "webhook_endpoint": endpoint }),
            )
            .await?
            .ok()?;
        ensure!(resent["id"] == event.as_str() && resent["pending_webhooks"] == 1);

        live.post(
            "/v1/events/evt_00000000000000000000000000000000/resend",
            &json!({ "webhook_endpoint": endpoint }),
        )
        .await?
        .expect(StatusCode::NOT_FOUND)?;
        live.post(
            &format!("/v1/webhook_endpoints/{endpoint}"),
            &json!({ "disabled": true }),
        )
        .await?;
        live.post(
            &format!("/v1/events/{event}/resend"),
            &json!({ "webhook_endpoint": endpoint }),
        )
        .await?
        .refused(StatusCode::BAD_REQUEST, "webhook_endpoint_disabled")?;
        Ok(())
    })
    .await
}

/// The notice of a URL change goes to the former URL (`crates/topup/src/webhook_endpoints.rs`). Until
/// it is delivered it is pending, but not in the endpoint's backlog: a former URL the merchant
/// took down must not leave the endpoint looking unhealthy.
#[tokio::test]
async fn a_notice_to_a_former_url_is_not_in_the_endpoints_backlog() -> Result<()> {
    support::with_database(async |context| {
        let pool = &context.app_pool;
        let api = service(pool)?;
        let (_, _, test) = account(pool, &api, "merchant").await?;
        let created = create(&test, "http://old.example/hooks").await?;
        ensure!(created.status == StatusCode::OK, "{}", created.body);
        let path = format!("/v1/webhook_endpoints/{}", id(&created));
        let before = test.get(&path).await?.body["pending_deliveries"].clone();

        test.post(&path, &json!({ "url": "http://new.example/hooks" }))
            .await?
            .ok()?;
        let notices: i64 = sql::value(
            pool,
            "SELECT count(*) FROM webhook_deliveries \
         WHERE url = 'http://old.example/hooks' AND delivered_at IS NULL",
        )
        .await?;
        ensure!(notices == 1);
        let after = test.get(&path).await?;
        ensure!(
            after.body["pending_deliveries"] == before,
            "{} vs {before}",
            after.body
        );
        Ok(())
    })
    .await
}
