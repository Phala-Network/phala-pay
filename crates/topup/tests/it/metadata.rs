//! Stripe-style `metadata` on quotes, deposits, and refunds, through the API and PostgreSQL.

use crate::support::fakes::{CLEAR, DOLLAR_QUOTE};
use crate::support::sql;
use std::sync::Arc;

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use axum::http::StatusCode;
use serde_json::{Map, Value, json};
use topup::api::AppState;
use topup::db::NewDeposit;
use topup_core::deposit::{DepositState, RejectReason};
use topup_core::identity::deposit_id;
use uuid::Uuid;

use crate::support;
use crate::support::api::{self, Answer, Api};
use crate::support::routes;
use crate::support::seed::{self, NewAccount};

fn quote_body(metadata: Option<Value>) -> Value {
    let mut body = json!({
        "client_reference_id": "team-42",
        "amount": 100,
        "currency": "usd",
        "chain_id": 1,
        "asset": "pha",
    });
    if let Some(metadata) = metadata {
        body["metadata"] = metadata;
    }
    body
}

/// The limits of https://docs.stripe.com/api/metadata, each answered with the parameter it
/// breaks; nothing is created.
fn invalid_metadata() -> Vec<(Value, String)> {
    let fifty_one: Map<String, Value> = (0..51).map(|n| (format!("k{n}"), json!("v"))).collect();
    let long_key = "k".repeat(41);
    vec![
        (Value::Object(fifty_one), "metadata".to_owned()),
        (
            json!({ long_key.clone(): "v" }),
            format!("metadata[{long_key}]"),
        ),
        (
            json!({ "order": "v".repeat(501) }),
            "metadata[order]".to_owned(),
        ),
        (json!({ "order": 6735 }), "metadata[order]".to_owned()),
        (json!({ "order": null }), "metadata[order]".to_owned()),
        (json!({ "a[b]": "v" }), "metadata[a[b]]".to_owned()),
        (json!(null), "metadata".to_owned()),
        (json!("not empty"), "metadata".to_owned()),
    ]
}

/// The answer must refuse the parameter `param`.
#[track_caller]
fn ensure_invalid(answer: Answer, param: &str) -> Result<()> {
    let error = answer.refused(StatusCode::BAD_REQUEST, "parameter_invalid")?;
    ensure!(
        error["type"] == "invalid_request_error" && error["param"] == param,
        "{param}: {error}"
    );
    Ok(())
}

#[tokio::test]
async fn metadata_is_set_merged_unset_and_copied_from_deposit_address() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        let route = routes::in_cents(routes::pha());
        let (_, key) = seed::merchant(
            pool,
            &NewAccount::named("metadata").with_webhook("https://product.test/webhooks"),
            &route,
        )
        .await?;
        let merchant = Api::new(AppState {
            rate_lock_quotes: Arc::new(DOLLAR_QUOTE),
            screening: Arc::new(CLEAR),
            ..api::state(pool, api::route_set(vec![route.clone()]))
        })
        .merchant(&key);

        for (metadata, param) in invalid_metadata() {
            ensure_invalid(
                merchant
                    .post("/v1/quotes", &quote_body(Some(metadata)))
                    .await?,
                &param,
            )?;
        }
        let quotes = sql::count(pool, "SELECT count(*) FROM quotes").await?;
        ensure!(quotes == 0);

        // Set on create; a key whose value is empty is not stored.
        let body = quote_body(Some(json!({ "order_id": "6735", "unset": "" })));
        let quote = merchant
            .post_keyed("/v1/quotes", &body, "order-6735")
            .await?
            .ok()?;
        ensure!(
            quote["metadata"] == json!({ "order_id": "6735" }),
            "{quote}"
        );
        let quote_id = quote["id"].as_str().context("id")?.to_owned();
        let path = format!("/v1/quotes/{quote_id}");

        // An Idempotency-Key repeat must carry the same metadata.
        let repeat = merchant
            .post_keyed("/v1/quotes", &body, "order-6735")
            .await?
            .ok()?;
        ensure!(repeat["id"] == quote_id.as_str());
        ensure!(repeat["metadata"] == json!({ "order_id": "6735" }));
        // The repeat's secret replaced the first one.
        let client_secret = repeat["client_secret"]
            .as_str()
            .context("secret")?
            .to_owned();
        let other = quote_body(Some(json!({ "order_id": "6736" })));
        let conflict = merchant
            .post_keyed("/v1/quotes", &other, "order-6735")
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(
            conflict["error"]["type"] == "idempotency_error",
            "{conflict}"
        );

        // Updates merge: a value sets its key, `""` unsets it, other keys stay.
        let updated = merchant
            .post(
                &path,
                &json!({ "metadata": { "cart": "9", "order_id": "" } }),
            )
            .await?
            .ok()?;
        ensure!(updated["metadata"] == json!({ "cart": "9" }), "{updated}");
        ensure!(updated["id"] == quote_id.as_str() && updated["client_secret"].is_null());
        let unchanged = merchant.post(&path, &json!({})).await?.ok()?;
        ensure!(unchanged["metadata"] == json!({ "cart": "9" }));
        let unchanged = merchant
            .post(&path, &json!({ "metadata": {} }))
            .await?
            .ok()?;
        ensure!(unchanged["metadata"] == json!({ "cart": "9" }));
        let updated = merchant
            .post(&path, &json!({ "metadata": { "order_id": "6735" } }))
            .await?
            .ok()?;
        let quoted = json!({ "cart": "9", "order_id": "6735" });
        ensure!(updated["metadata"] == quoted);
        let read = merchant.get(&path).await?.ok()?;
        ensure!(read["metadata"] == quoted);

        for (metadata, param) in invalid_metadata() {
            ensure_invalid(
                merchant
                    .post(&path, &json!({ "metadata": metadata }))
                    .await?,
                &param,
            )?;
        }
        // The 50-key limit applies to the merged metadata.
        let forty_nine: Map<String, Value> =
            (0..49).map(|n| (format!("k{n}"), json!("v"))).collect();
        ensure_invalid(
            merchant
                .post(&path, &json!({ "metadata": forty_nine }))
                .await?,
            "metadata",
        )?;
        merchant
            .post(&path, &json!({ "amount": 5 }))
            .await?
            .refused(StatusCode::BAD_REQUEST, "parameter_unknown")?;
        let read = merchant.get(&path).await?.ok()?;
        ensure!(
            read["metadata"] == quoted,
            "a refused update changes nothing"
        );

        // The payer's view by client secret carries no metadata, as Stripe redacts it from
        // publishable-key reads.
        let public = merchant
            .api
            .public_get(&format!("{path}?client_secret={client_secret}"))
            .await?
            .ok()?;
        ensure!(public.get("metadata").is_none(), "{public}");

        // A transfer starts with address metadata; quote metadata is copied only on consumption.
        let address_path = format!(
            "/v1/deposit_addresses/{}",
            quote["deposit_address"]
                .as_str()
                .context("deposit address")?
        );
        merchant
            .post(&address_path, &json!({"metadata": quoted}))
            .await?
            .ok()?;
        let address_id: Uuid = sql::value_for(
            pool,
            "SELECT address_id FROM quotes WHERE id = $1",
            topup::ids::parse(topup::ids::QUOTE, &quote_id).context("quote id")?,
        )
        .await?;
        let tx_hash = B256::repeat_byte(0x81);
        seed::insert_deposit(
            pool,
            &NewDeposit {
                chain_id: route.chain.chain_id,
                tx_hash,
                block_number: 10,
                asset_contract: Address::repeat_byte(0x83),
                state: DepositState::Rejected,
                reason: Some(RejectReason::OutOfBounds),
                ..seed::new_deposit(address_id, 1)
            },
        )
        .await?;
        let deposit = topup::ids::format(
            topup::ids::DEPOSIT,
            deposit_id(route.chain.chain_id, tx_hash, 0),
        );
        let deposit_path = format!("/v1/deposits/{deposit}");
        let read = merchant.get(&deposit_path).await?.ok()?;
        ensure!(read["metadata"] == quoted, "{read}");
        let listed = merchant.get("/v1/deposits").await?.ok()?;
        ensure!(listed["data"][0]["metadata"] == quoted);

        // From then on the two are independent.
        let updated = merchant
            .post(
                &deposit_path,
                &json!({ "metadata": { "fulfilled": "yes", "cart": "" } }),
            )
            .await?
            .ok()?;
        let deposited = json!({ "fulfilled": "yes", "order_id": "6735" });
        ensure!(updated["metadata"] == deposited, "{updated}");
        let read = merchant.get(&path).await?.ok()?;
        ensure!(read["metadata"] == quoted);
        let cleared = merchant
            .post(&path, &json!({ "metadata": "" }))
            .await?
            .ok()?;
        ensure!(cleared["metadata"] == json!({}));
        let read = merchant
            .get(&format!("{deposit_path}?expand[]=quote"))
            .await?
            .ok()?;
        ensure!(read["metadata"] == deposited && read["quote"].is_null());

        // Refunds: set on create, part of an Idempotency-Key repeat, updated like the others.
        let refund_body = |metadata: Value| {
            json!({
                "deposit": deposit,
                "destination_address": format!("{:#x}", Address::repeat_byte(0x85)),
                "amount_atomic": "10",
                "metadata": metadata,
            })
        };
        for (metadata, param) in invalid_metadata() {
            ensure_invalid(
                merchant.post("/v1/refunds", &refund_body(metadata)).await?,
                &param,
            )?;
        }
        let body = refund_body(json!({ "reason": "duplicate" }));
        let refund = merchant
            .post_keyed("/v1/refunds", &body, "refund-1")
            .await?
            .ok()?;
        ensure!(refund["metadata"] == json!({ "reason": "duplicate" }));
        let refund_id = refund["id"].as_str().context("refund id")?.to_owned();
        let repeat = merchant
            .post_keyed("/v1/refunds", &body, "refund-1")
            .await?
            .ok()?;
        ensure!(repeat["id"] == refund_id.as_str());
        let conflict = merchant
            .post_keyed(
                "/v1/refunds",
                &refund_body(json!({ "reason": "other" })),
                "refund-1",
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(
            conflict["error"]["type"] == "idempotency_error",
            "{conflict}"
        );
        let refund_path = format!("/v1/refunds/{refund_id}");
        let updated = merchant
            .post(&refund_path, &json!({ "metadata": { "ticket": "T-1" } }))
            .await?
            .ok()?;
        ensure!(updated["metadata"] == json!({ "reason": "duplicate", "ticket": "T-1" }));
        let cleared = merchant
            .post(&refund_path, &json!({ "metadata": "" }))
            .await?
            .ok()?;
        ensure!(cleared["metadata"] == json!({}));

        // An update of an object that does not exist is `404`.
        for missing in [
            format!(
                "/v1/quotes/{}",
                topup::ids::format(topup::ids::QUOTE, Uuid::new_v4())
            ),
            format!(
                "/v1/deposits/{}",
                topup::ids::format(topup::ids::DEPOSIT, Uuid::new_v4())
            ),
            format!(
                "/v1/refunds/{}",
                topup::ids::format(topup::ids::REFUND, Uuid::new_v4())
            ),
            "/v1/quotes/not-an-id".to_owned(),
        ] {
            merchant
                .post(&missing, &json!({ "metadata": { "a": "b" } }))
                .await?
                .refused(StatusCode::NOT_FOUND, "resource_missing")?;
        }

        // The database holds the same rules as the API.
        for table in ["quotes", "deposits", "refunds"] {
            for invalid in [
                json!({ "order": 6735 }),
                json!({ "order": "" }),
                json!({ "a[b]": "v" }),
                json!({ "k".repeat(41): "v" }),
                json!({ "order": "v".repeat(501) }),
                json!([]),
                Value::Object((0..51).map(|n| (format!("k{n}"), json!("v"))).collect()),
            ] {
                let error = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE {table} SET metadata = $1"
                )))
                .bind(&invalid)
                .execute(pool)
                .await
                .err()
                .context("invalid metadata was stored")?;
                let code = error
                    .as_database_error()
                    .and_then(|error| error.code().map(|code| code.into_owned()));
                ensure!(
                    code.as_deref() == Some("23514"),
                    "{table} {invalid}: {error}"
                );
            }
        }
        Ok(())
    })
    .await
}
