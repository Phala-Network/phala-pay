//! In-process C9 API tests backed by PostgreSQL.

mod support;

use std::str::FromStr;
use std::sync::Arc;

use alloy_primitives::{Address, B256, U256};
use anyhow::{Context, Result, ensure};
use axum::body::{Body, to_bytes};
use axum::http::{Method, StatusCode};
use base64::Engine as _;
use chrono::{Duration, Utc};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use topup::api::{
    AppState, AttestationEvidence, AttestationFuture, AttestationRequest, Attestor, PublicOrigin,
    VerificationKey,
};
use topup::db::{Account, NewDeposit};
use topup_adapters::attestation::{AttestedWebhookKey, DstackAttestor, report_data};
use topup_core::deposit::DepositState;
use topup_core::identity::deposit_id;
use topup_core::money::AtomicAmount;
use topup_core::route::RouteFile;
use topup_core::{Ed25519PublicKey, WebhookKeyId};
use tower::ServiceExt;
use uuid::Uuid;

use support::seed::{self, NewAccount, NewAddress, NewCustomer};
use support::{
    SignatureOptions, SignatureParameter, TEST_ORIGIN, TestDatabase, merchant_request,
    public_key_base64, signed_request, signed_request_with_options,
};

const ADMIN_KID: &str = "admin/v1";

/// Saturated authentication slots refuse well-formed keys promptly, while malformed keys,
/// payer reads, health checks, and admin requests keep their independent admission paths.
#[tokio::test]
async fn pre_auth_database_gate_bounds_bearer_work_and_preserves_other_requests() -> Result<()> {
    support::with_database(|database| {
        Box::pin(async move {
            let pool = &database.app_pool;
            let admin = SigningKey::from_bytes(&[39; 32]);
            let (account, key) = seed_product(pool, "pre-auth-gate").await?;
            let customer = seed_customer(pool, account.id, "payer").await?;
            let address = seed::insert_address(
                pool,
                &NewAddress {
                    id: Uuid::new_v4(),
                    customer_id: customer.id,
                    chain_id: 1,
                    route: "phala-cloud-ethereum-pha-usd".to_owned(),
                    salt: B256::repeat_byte(0x71),
                    address: Address::repeat_byte(0x72),
                },
            )
            .await?;
            let quote = address.quote_id.context("seeded quote")?;
            let state = app_state(pool.clone(), &admin);
            let secret = support::issue_client_secret(pool, &state.client_reads, quote).await?;
            let quote_path = format!("/v1/quotes/{}", topup::locks::quote_id(quote));
            let app = topup::api::router(state).0;
            let unknown = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
            ensure!(topup::api_keys::check_format(&unknown).is_some());

            // Block the first authentication query without occupying the application's pool.
            let mut lock = database.owner_pool.begin().await?;
            sqlx::query("LOCK TABLE restores IN ACCESS EXCLUSIVE MODE")
                .execute(&mut *lock)
                .await?;
            let slots = pool.options().get_max_connections() / 2;
            let mut pending = tokio::task::JoinSet::new();
            for index in 0..slots {
                let request = merchant_request(
                    Method::GET,
                    if index % 2 == 0 {
                        "/v1/account"
                    } else {
                        &quote_path
                    },
                    vec![],
                    &unknown,
                );
                pending.spawn(app.clone().oneshot(request));
            }
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let waiting: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                     AND wait_event_type = 'Lock' \
                     AND query LIKE 'SELECT EXISTS (SELECT 1 FROM restores%'",
                    )
                    .fetch_one(&database.owner_pool)
                    .await?;
                    if waiting == i64::from(slots) {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .context("authentication queries did not occupy half the pool")??;

            for path in ["/v1/account", quote_path.as_str()] {
                let started = std::time::Instant::now();
                let response = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    app.clone()
                        .oneshot(merchant_request(Method::GET, path, vec![], &unknown)),
                )
                .await
                .context("authentication slot wait exceeded its bound")??;
                ensure!(started.elapsed() >= std::time::Duration::from_millis(250));
                ensure!(response.status() == StatusCode::SERVICE_UNAVAILABLE);
                ensure!(response.headers()["retry-after"] == "1");
                ensure!(response_json(response).await?["error"]["code"] == "unavailable");

                let mut bad_checksum = unknown.to_string();
                let last = bad_checksum.pop().context("key checksum")?;
                bad_checksum.push(if last == '0' { '1' } else { '0' });
                for invalid in ["malformed", bad_checksum.as_str()] {
                    ensure!(topup::api_keys::check_format(invalid).is_none());
                    let response = tokio::time::timeout(
                        std::time::Duration::from_millis(200),
                        app.clone()
                            .oneshot(merchant_request(Method::GET, path, vec![], invalid)),
                    )
                    .await
                    .context("invalid key waited for a database slot")??;
                    ensure!(response.status() == StatusCode::UNAUTHORIZED);
                    ensure!(response.headers().contains_key("www-authenticate"));
                    ensure!(response_json(response).await?["error"]["code"] == "api_key_invalid");
                }
            }
            let metrics = topup::observability::metrics::render(pool)?;
            let shed: u64 = metrics
                .lines()
                .find_map(|line| line.strip_prefix("topup_merchant_auth_shed_total "))
                .context("missing authentication admission metric")?
                .parse()?;
            ensure!(
                shed >= 2,
                "both Bearer entry points must report load shedding"
            );
            let view = support::client_quote(&app, &secret).await?;
            ensure!(view["id"] == topup::locks::quote_id(quote));
            ensure!(
                app.clone()
                    .oneshot(axum::http::Request::get("/healthz").body(Body::empty())?)
                    .await?
                    .status()
                    == StatusCode::OK
            );
            ensure!(
                app.clone()
                    .oneshot(signed_request(
                        Method::GET,
                        "/v1/admin/instance/pause",
                        vec![],
                        ADMIN_KID,
                        &admin,
                        Utc::now().timestamp()
                    ))
                    .await?
                    .status()
                    == StatusCode::OK
            );

            lock.rollback().await?;
            while let Some(response) = pending.join_next().await {
                ensure!(response??.status() == StatusCode::UNAUTHORIZED);
            }
            // Every failed authentication releases its slot; genuine Bearer requests work again.
            ensure!(
                app.clone()
                    .oneshot(merchant_request(Method::GET, "/v1/account", vec![], &key))
                    .await?
                    .status()
                    == StatusCode::OK
            );
            ensure!(
                app.oneshot(merchant_request(Method::GET, &quote_path, vec![], &key))
                    .await?
                    .status()
                    == StatusCode::OK
            );
            Ok(())
        })
    })
    .await
}

/// Exercise every documented admin route, including new ones, against the same narrow key.
#[tokio::test]
async fn maintenance_keys_are_scoped_audited_and_replay_protected() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let admin = SigningKey::from_bytes(&[9; 32]);
        let maintenance = SigningKey::from_bytes(&[7; 32]);
        let rotated = SigningKey::from_bytes(&[8; 32]);
        let mut state = app_state(database.app_pool.clone(), &admin);
        state.maintenance_keys = vec![
            VerificationKey::from_base64("maintenance/v1".to_owned(), &public_key_base64(&maintenance)).map_err(anyhow::Error::msg)?,
            VerificationKey::from_base64("maintenance/v2".to_owned(), &public_key_base64(&rotated)).map_err(anyhow::Error::msg)?,
        ];
        let (app, docs) = topup::api::router(state);
        let now = Utc::now().timestamp();
        let pause_body = serde_json::to_vec(&json!({"owner":"deploy-scoped", "reason":"upgrade", "duration_seconds":900}))?;
        let pause = || signed_request(Method::POST, "/v1/admin/instance/pause", pause_body.clone(), "maintenance/v1", &maintenance, now);
        ensure!(app.clone().oneshot(pause()).await?.status() == StatusCode::OK);
        // Authentication replay protection is shared with the full admin key.
        ensure!(app.clone().oneshot(pause()).await?.status() == StatusCode::UNAUTHORIZED);
        // Renaming the maintenance key to the admin key id cannot elevate authority.
        ensure!(app.clone().oneshot(signed_request(Method::GET, "/v1/admin/reports/daily", vec![],
            ADMIN_KID, &maintenance, now)).await?.status() == StatusCode::UNAUTHORIZED);
        let mut denied = 0;
        for (template, methods) in docs.admin["paths"].as_object().context("admin paths")? {
            let path = template.split('/').map(|segment| if segment.starts_with('{') { "test" } else { segment }).collect::<Vec<_>>().join("/");
            for method in methods.as_object().context("path methods")?.keys() {
                let Ok(method) = Method::from_bytes(method.to_uppercase().as_bytes()) else { continue; };
                if method == Method::POST && matches!(template.as_str(), "/v1/admin/instance/pause" | "/v1/admin/instance/resume") { continue; }
                let response = app.clone().oneshot(signed_request(method, &path, vec![], "maintenance/v1", &maintenance, now)).await?;
                ensure!(response.status() == StatusCode::FORBIDDEN, "{template}: expected 403, got {}", response.status());
                let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await?)?;
                ensure!(body["error"]["code"] == "permission_denied");
                denied += 1;
                let count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit WHERE actor_id = 'maintenance/v1' AND action = 'permission_denied'").fetch_one(&database.app_pool).await?;
                ensure!(count == denied, "every refused route must be audited");
            }
        }
        ensure!(denied >= 29, "must exercise the entire admin surface");
        // A rotated maintenance key can clear the deployment's lease.
        ensure!(app.clone().oneshot(signed_request(Method::POST, "/v1/admin/instance/resume",
            serde_json::to_vec(&json!({"owner":"deploy-scoped", "reason":"healthy"}))?, "maintenance/v2", &rotated, now)).await?.status() == StatusCode::OK);
        let actors: Vec<String> = sqlx::query_scalar("SELECT actor_id FROM audit WHERE subject = 'instance' ORDER BY created_at, id").fetch_all(&database.app_pool).await?;
        ensure!(actors.contains(&"maintenance/v1".to_owned()) && actors.contains(&"maintenance/v2".to_owned()));
        // Full operator authority remains valid, including inspection and mutations.
        for path in ["/v1/admin/instance/pause", "/v1/admin/reports/daily"] {
            ensure!(app.clone().oneshot(signed_request(Method::GET, path, vec![], ADMIN_KID, &admin, now)).await?.status() == StatusCode::OK);
        }
        for path in ["/v1/admin/instance/pause", "/v1/admin/instance/resume"] {
            ensure!(app.clone().oneshot(signed_request(Method::POST, path, pause_body.clone(), ADMIN_KID, &admin, now)).await?.status() == StatusCode::OK);
        }
        // Tampering, stale signatures and foreign origins still fail authentication.
        let mut tampered = signed_request(Method::POST, "/v1/admin/instance/pause", pause_body.clone(), "maintenance/v1", &maintenance, now);
        *tampered.body_mut() = Body::from("{}");
        ensure!(app.clone().oneshot(tampered).await?.status() == StatusCode::UNAUTHORIZED);
        ensure!(app.clone().oneshot(signed_request(Method::POST, "/v1/admin/instance/pause", pause_body.clone(), "maintenance/v1", &maintenance, now - 301)).await?.status() == StatusCode::UNAUTHORIZED);
        let foreign = signed_request_with_options(Method::POST, "/v1/admin/instance/pause", pause_body,
            "maintenance/v1", &maintenance, now, &SignatureOptions {
                origin: "https://foreign.example".to_owned(), origin_form: true,
                ..SignatureOptions::default()
            });
        ensure!(app.oneshot(foreign).await?.status() == StatusCode::UNAUTHORIZED);
        Ok(())
    }.await;
    database.cleanup().await?;
    result
}

/// The admin API keeps RFC 9421 request signatures (design D7).
#[tokio::test]
async fn admin_signature_verification_vectors() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let admin_key = SigningKey::from_bytes(&[9; 32]);
        let app = test_router(&database.app_pool, &admin_key);
        let path = "/v1/admin/reports/daily".to_owned();
        let body = serde_json::to_vec(&json!({"external_id": "signed-account"}))?;
        let now = Utc::now().timestamp();

        let response = app
            .clone()
            .oneshot(signed_request_with_options(
                Method::GET,
                &path,
                body.clone(),
                ADMIN_KID,
                &admin_key,
                now,
                &SignatureOptions {
                    parameters: vec![SignatureParameter::Created, SignatureParameter::KeyId],
                    ..SignatureOptions::default()
                },
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);

        let response = app
            .clone()
            .oneshot(signed_request_with_options(
                Method::GET,
                &path,
                serde_json::to_vec(&json!({"external_id": "with-idempotency"}))?,
                ADMIN_KID,
                &admin_key,
                now,
                &SignatureOptions {
                    idempotency_key: Some("\"deposit:test\"".to_owned()),
                    ..SignatureOptions::default()
                },
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);

        let response = app
            .clone()
            .oneshot(signed_request(
                Method::GET,
                &path,
                serde_json::to_vec(&json!({"external_id": "with-alg"}))?,
                ADMIN_KID,
                &admin_key,
                now,
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);

        let response = app
            .clone()
            .oneshot(signed_request_with_options(
                Method::GET,
                &path,
                serde_json::to_vec(&json!({"external_id": "reordered-parameters"}))?,
                ADMIN_KID,
                &admin_key,
                now,
                &SignatureOptions {
                    parameters: vec![
                        SignatureParameter::Algorithm("ed25519".to_owned()),
                        SignatureParameter::KeyId,
                        SignatureParameter::Created,
                    ],
                    ..SignatureOptions::default()
                },
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);

        let response = app
            .clone()
            .oneshot(signed_request_with_options(
                Method::GET,
                &path,
                serde_json::to_vec(&json!({"external_id": "different-label"}))?,
                ADMIN_KID,
                &admin_key,
                now,
                &SignatureOptions {
                    label: "checkout".to_owned(),
                    ..SignatureOptions::default()
                },
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);

        let origin_path = format!("{path}?failing_for_hours=48");
        let response = app
            .clone()
            .oneshot(signed_request_with_options(
                Method::GET,
                &origin_path,
                serde_json::to_vec(&json!({"external_id": "origin-form-query"}))?,
                ADMIN_KID,
                &admin_key,
                now,
                &SignatureOptions {
                    origin_form: true,
                    ..SignatureOptions::default()
                },
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);

        let response = app
            .clone()
            .oneshot(signed_request_with_options(
                Method::GET,
                &path,
                serde_json::to_vec(&json!({"external_id": "wrong-algorithm"}))?,
                ADMIN_KID,
                &admin_key,
                now,
                &SignatureOptions {
                    parameters: vec![
                        SignatureParameter::Created,
                        SignatureParameter::KeyId,
                        SignatureParameter::Algorithm("rsa-pss-sha512".to_owned()),
                    ],
                    ..SignatureOptions::default()
                },
            ))
            .await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);

        let wrong_key = SigningKey::from_bytes(&[8; 32]);
        let response = app
            .clone()
            .oneshot(signed_request(
                Method::GET,
                &path,
                body.clone(),
                ADMIN_KID,
                &wrong_key,
                now,
            ))
            .await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(signed_request(
                Method::GET,
                &path,
                serde_json::to_vec(&json!({"external_id": "future-created"}))?,
                ADMIN_KID,
                &admin_key,
                (Utc::now() + Duration::minutes(6)).timestamp(),
            ))
            .await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);

        let mut tampered = signed_request(
            Method::GET,
            &path,
            body.clone(),
            ADMIN_KID,
            &admin_key,
            now,
        );
        *tampered.body_mut() = Body::from(r#"{"external_id":"tampered"}"#);
        let response = app.clone().oneshot(tampered).await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(signed_request(
                Method::GET,
                &path,
                body.clone(),
                ADMIN_KID,
                &admin_key,
                (Utc::now() - Duration::minutes(6)).timestamp(),
            ))
            .await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);

        let mut missing_component = signed_request(
            Method::GET,
            &path,
            serde_json::to_vec(&json!({"external_id": "missing-component"}))?,
            ADMIN_KID,
            &admin_key,
            now,
        );
        missing_component.headers_mut().insert(
            "signature-input",
            format!(
                "sig1=(\"@method\" \"@target-uri\");created={now};keyid=\"{ADMIN_KID}\";alg=\"ed25519\""
            )
            .parse()?,
        );
        let response = app.clone().oneshot(missing_component).await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);

        let replay_body = serde_json::to_vec(&json!({"external_id": "replay"}))?;
        let response = app
            .clone()
            .oneshot(signed_request(
                Method::GET,
                &path,
                replay_body.clone(),
                ADMIN_KID,
                &admin_key,
                now,
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);
        let response = app
            .oneshot(signed_request(
                Method::GET,
                &path,
                replay_body,
                ADMIN_KID,
                &admin_key,
                now,
            ))
            .await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);
        ensure!(response_json(response).await?["error"]["code"] == "signature_replayed");
        Ok(())
    }
    .await;
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

/// A signature that expires while its body arrives is refused, whether it was accepted before or
/// not: its first use cannot be forgotten in time for a second one.
#[tokio::test]
async fn a_signature_that_expires_while_its_body_arrives_is_refused() -> Result<()> {
    support::with_database(|database| {
        Box::pin(async move {
            let admin_key = SigningKey::from_bytes(&[10; 32]);
            let app = test_router(&database.app_pool, &admin_key);
            let created = Utc::now().timestamp() - 297;
            let request = |body: &'static str| {
                signed_request(
                    Method::GET,
                    "/v1/admin/reports/daily",
                    body.into(),
                    ADMIN_KID,
                    &admin_key,
                    created,
                )
            };
            let delayed = |body: &'static str| {
                let mut request = request(body);
                *request.body_mut() = Body::from_stream(futures_util::stream::once(async move {
                    let expired = created + 302 - Utc::now().timestamp();
                    tokio::time::sleep(std::time::Duration::from_secs(
                        u64::try_from(expired).unwrap_or(0),
                    ))
                    .await;
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(body.as_bytes()))
                }));
                app.clone().oneshot(request)
            };
            let first = app.clone().oneshot(request("{}")).await?;
            ensure!(first.status() == StatusCode::OK);
            let (replayed, unseen) = tokio::join!(delayed("{}"), delayed("{ }"));
            for response in [replayed?, unseen?] {
                ensure!(response.status() == StatusCode::UNAUTHORIZED);
                ensure!(response_json(response).await?["error"]["code"] != "signature_replayed");
            }
            let seen: i64 = sqlx::query_scalar("SELECT count(*) FROM seen_signatures")
                .fetch_one(&database.app_pool)
                .await?;
            ensure!(seen == 1, "{seen}");
            Ok(())
        })
    })
    .await
}

/// A header the signature covers must be sent once, though the signature covers its first value.
#[tokio::test]
async fn a_repeated_idempotency_key_is_refused() -> Result<()> {
    support::with_database(|database| {
        Box::pin(async move {
            let admin_key = SigningKey::from_bytes(&[11; 32]);
            let app = test_router(&database.app_pool, &admin_key);
            let mut request = support::signed_request_with_key(
                Method::GET,
                "/v1/admin/reports/daily",
                Vec::new(),
                ADMIN_KID,
                &admin_key,
                Utc::now().timestamp(),
                "first",
            );
            request
                .headers_mut()
                .append("idempotency-key", "second".parse()?);
            let response = app.oneshot(request).await?;
            ensure!(response.status() == StatusCode::UNAUTHORIZED);
            Ok(())
        })
    })
    .await
}

/// Behind the gateway `Host` and `X-Forwarded-*` describe the internal hop; only the configured
/// public origin determines an admin request's `@target-uri`.
#[tokio::test]
async fn admin_target_uri_uses_the_configured_public_origin() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let admin_key = SigningKey::from_bytes(&[9; 32]);
        let app = test_router(&database.app_pool, &admin_key);
        let path = "/v1/admin/reports/daily".to_owned();
        let now = Utc::now().timestamp();
        let request = |external_id: &str, origin: &str| -> Result<_> {
            let mut request = signed_request_with_options(
                Method::GET,
                &path,
                serde_json::to_vec(&json!({"external_id": external_id}))?,
                ADMIN_KID,
                &admin_key,
                now,
                &SignatureOptions {
                    origin_form: true,
                    origin: origin.to_owned(),
                    ..SignatureOptions::default()
                },
            );
            let headers = request.headers_mut();
            headers.insert("host", "topup-internal:8080".parse()?);
            headers.insert("x-forwarded-proto", "https".parse()?);
            headers.insert("x-forwarded-host", "attacker.example".parse()?);
            Ok(request)
        };

        let response = app
            .clone()
            .oneshot(request("public-origin", TEST_ORIGIN)?)
            .await?;
        ensure!(response.status() == StatusCode::OK);

        for (external_id, origin) in [
            ("internal-host", "http://topup-internal:8080"),
            ("forwarded-proto", "https://api.test"),
            ("forwarded-host", "https://attacker.example"),
            ("other-port", "http://api.test:8080"),
        ] {
            let response = app.clone().oneshot(request(external_id, origin)?).await?;
            ensure!(
                response.status() == StatusCode::UNAUTHORIZED,
                "a signature for {origin} must not verify"
            );
        }

        // A signature for one path must not authorize a request to another route.
        let mut tampered = request("tampered-path", TEST_ORIGIN)?;
        *tampered.uri_mut() = "/v1/admin/deposits/dep_00000000000000000000000000000000".parse()?;
        let response = app.clone().oneshot(tampered).await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);
        Ok(())
    }
    .await;
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

#[tokio::test]
async fn tenant_isolation_and_operator_pauses() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let admin_key = SigningKey::from_bytes(&[19; 32]);
        let (product, product_key) = seed_product(&database.app_pool, "phala-cloud").await?;
        let (other, _) = seed_product(&database.app_pool, "builder").await?;
        let app = test_router(&database.app_pool, &admin_key);
        let now = Utc::now().timestamp();

        let customer_id = seed_customer(&database.app_pool, product.id, "account-001")
            .await?
            .id;

        let other_deposit = seed_other_tenant_deposit(&database.app_pool, other.id).await?;
        let cross_tenant_path = format!("/v1/deposits/dep_{}", other_deposit.simple());
        let response = app
            .clone()
            .oneshot(merchant_request(
                Method::GET,
                &cross_tenant_path,
                Vec::new(),
                &product_key,
            ))
            .await?;
        ensure!(response.status() == StatusCode::NOT_FOUND);

        // Pausing a customer is an operator action.
        let pause_path = format!(
            "/v1/admin/accounts/{}/customers/account-001/pause",
            product.public_id
        );
        let pause_body =
            serde_json::to_vec(&json!({"scopes": ["quotes", "settlement"], "livemode": true}))?;
        let response = app
            .clone()
            .oneshot(merchant_request(
                Method::POST,
                &pause_path,
                pause_body.clone(),
                &product_key,
            ))
            .await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);
        let response = app
            .clone()
            .oneshot(signed_request(
                Method::POST,
                &pause_path,
                pause_body,
                ADMIN_KID,
                &admin_key,
                now,
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);
        let paused = response_json(response).await?;
        ensure!(paused["paused_scopes"] == json!(["quotes", "settlement"]));
        let stored_scopes: Vec<String> =
            sqlx::query_scalar("SELECT paused_scopes FROM customers WHERE id = $1")
                .bind(customer_id)
                .fetch_one(&database.app_pool)
                .await?;
        ensure!(stored_scopes == ["quotes", "settlement"]);
        let audit_count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit WHERE subject = $1")
            .bind(format!("customer:{customer_id}"))
            .fetch_one(&database.app_pool)
            .await?;
        ensure!(audit_count == 1);

        // The paused customer gets no quote.
        let paused_quote = app
            .clone()
            .oneshot(merchant_request(
                Method::POST,
                "/v1/quotes",
                serde_json::to_vec(&json!({
                    "client_reference_id": "account-001", "amount": 1000, "currency": "usd",
                    "chain_id": 1, "asset": "pha",
                }))?,
                &product_key,
            ))
            .await?;
        ensure!(paused_quote.status() == StatusCode::BAD_REQUEST);
        ensure!(response_json(paused_quote).await?["error"]["code"] == "paused");

        let admin_path = "/v1/admin/routes/phala-cloud-ethereum-pha-usd/pause";
        let admin_body = serde_json::to_vec(&json!({"scopes": ["refunds"]}))?;
        let product_signed = app
            .clone()
            .oneshot(merchant_request(
                Method::POST,
                admin_path,
                admin_body.clone(),
                &product_key,
            ))
            .await?;
        ensure!(product_signed.status() == StatusCode::UNAUTHORIZED);
        let admin_signed = app
            .clone()
            .oneshot(signed_request(
                Method::POST,
                admin_path,
                admin_body,
                ADMIN_KID,
                &admin_key,
                now,
            ))
            .await?;
        ensure!(admin_signed.status() == StatusCode::OK);
        // The service sends no transactions, so there is no `flush` scope to pause.
        let removed_scope = app
            .clone()
            .oneshot(signed_request(
                Method::POST,
                admin_path,
                serde_json::to_vec(&json!({"scopes": ["flush"]}))?,
                ADMIN_KID,
                &admin_key,
                now + 1,
            ))
            .await?;
        ensure!(removed_scope.status() == StatusCode::BAD_REQUEST);
        let admin_audit_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM audit WHERE subject = $1")
                .bind("route:phala-cloud-ethereum-pha-usd")
                .fetch_one(&database.app_pool)
                .await?;
        ensure!(admin_audit_count == 1);
        Ok(())
    }
    .await;
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

/// Every merchant endpoint that names an object answers `404` to another account's key and to
/// the owning account's key in the other mode, exactly as for an object that does not exist, and
/// lists show neither (design D13: the scope comes from the credential, never the request).
#[tokio::test]
async fn every_merchant_endpoint_is_404_across_accounts_and_modes() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let pool = &database.app_pool;
        let admin_key = SigningKey::from_bytes(&[23; 32]);
        let (owner, owner_key) = seed_product(pool, "owner").await?;
        let (_, other_key) = seed_product(pool, "other").await?;
        // The owner's own key of the other mode.
        let owner_test_key = seed::create_api_key(pool, owner.id, false).await?;
        let owner_key_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM api_keys WHERE account_id = $1 AND livemode ORDER BY created_at LIMIT 1",
        )
        .bind(owner.id)
        .fetch_one(pool)
        .await?;
        let customer = seed_customer(pool, owner.id, "owned-customer").await?;
        let address = seed::insert_address(
            pool,
            &NewAddress {
                id: Uuid::new_v4(),
                customer_id: customer.id,
                chain_id: 1,
                route: "phala-cloud-ethereum-pha-usd".to_owned(),
                salt: B256::repeat_byte(0x61),
                address: Address::repeat_byte(0x62),
            },
        )
        .await?;
        let tx_hash = B256::repeat_byte(0x63);
        ensure!(
            topup::db::insert_deposit(
                pool,
                &NewDeposit {
                    chain_id: 1,
                    tx_hash,
                    log_index: 0,
                    receipt_log_index: 0,
                    tx_from: Address::ZERO,
                    tx_nonce: 0,
                    is_final: true,
                    block_number: 5,
                    block_hash: B256::repeat_byte(0x64),
                    block_time: Utc::now(),
                    address_id: address.id,
                    route: Some("phala-cloud-ethereum-pha-usd".to_owned()),
                    route_version: Some(1),
                    asset_contract: Address::repeat_byte(0x65),
                    from_address: Address::repeat_byte(0x66),
                    amount_atomic: AtomicAmount::new(U256::from(1_000_u64)),
                    state: DepositState::Rejected,
                    reason: Some(topup_core::deposit::RejectReason::OutOfBounds),
                    next_attempt_at: Utc::now() + Duration::hours(1),
                },
            )
            .await?
        );
        let deposit = deposit_id(1, tx_hash, 0);
        // One refund to mark paid, and one to cancel: a refund marked paid cannot be canceled.
        let (refund, unpaid_refund) = (Uuid::new_v4(), Uuid::new_v4());
        for id in [refund, unpaid_refund] {
            sqlx::query(
                r#"
                INSERT INTO refunds (id, account_id, livemode, chain_id, deposit_id, amount_atomic,
                                     destination_address, status)
                SELECT $1, account_id, livemode, chain_id, id, 10, $3, 'pending'
                FROM deposits WHERE id = $2
                "#,
            )
            .bind(id)
            .bind(deposit)
            .bind(format!("{:#x}", Address::repeat_byte(0x67)))
            .execute(pool)
            .await?;
        }

        let quote = topup::ids::format(topup::ids::QUOTE, address.quote_id.context("quote address")?);
        let deposit = topup::ids::format(topup::ids::DEPOSIT, deposit);
        let refund = topup::ids::format(topup::ids::REFUND, refund);
        let unpaid_refund = topup::ids::format(topup::ids::REFUND, unpaid_refund);
        let api_key = topup::ids::format(topup::ids::API_KEY, owner_key_id);
        let refund_body = serde_json::to_vec(&json!({
            "deposit": deposit,
            "destination_address": format!("{:#x}", Address::repeat_byte(0x68)),
            "amount_atomic": "10",
        }))?;
        let metadata_body = serde_json::to_vec(&json!({ "metadata": { "owner": "yes" } }))?;
        let object_requests = [
            (Method::GET, format!("/v1/quotes/{quote}"), Vec::new()),
            (
                Method::GET,
                format!("/v1/quotes/{quote}?expand[]=deposit"),
                Vec::new(),
            ),
            (
                Method::POST,
                format!("/v1/quotes/{quote}/cancel"),
                Vec::new(),
            ),
            (Method::GET, format!("/v1/deposits/{deposit}"), Vec::new()),
            (
                Method::GET,
                format!("/v1/deposits/{deposit}?expand[]=quote"),
                Vec::new(),
            ),
            (Method::GET, format!("/v1/refunds/{refund}"), Vec::new()),
            (
                Method::GET,
                format!("/v1/refunds/{refund}?expand[]=deposit"),
                Vec::new(),
            ),
            (
                Method::POST,
                format!("/v1/refunds/{refund}/mark_paid"),
                serde_json::to_vec(
                    &json!({"transaction_hash": format!("{:#x}", B256::repeat_byte(0x69))}),
                )?,
            ),
            (
                Method::POST,
                format!("/v1/refunds/{unpaid_refund}/cancel"),
                Vec::new(),
            ),
            (Method::POST, "/v1/refunds".to_owned(), refund_body),
            (Method::GET, format!("/v1/api_keys/{api_key}"), Vec::new()),
            (
                Method::POST,
                format!("/v1/quotes/{quote}"),
                metadata_body.clone(),
            ),
            (
                Method::POST,
                format!("/v1/deposits/{deposit}"),
                metadata_body.clone(),
            ),
            (
                Method::POST,
                format!("/v1/refunds/{refund}"),
                metadata_body.clone(),
            ),
        ];
        // Key mutations the owner is not asked to make: another tenant must not reach them.
        let key_mutations = [
            (
                Method::POST,
                format!("/v1/api_keys/{api_key}/roll"),
                serde_json::to_vec(&json!({"expires_in": 60}))?,
            ),
            (Method::DELETE, format!("/v1/api_keys/{api_key}"), Vec::new()),
        ];
        let lists = [
            "/v1/deposits".to_owned(),

            "/v1/deposits?client_reference_id=owned-customer".to_owned(),
        ];
        let app = test_router(pool, &admin_key);
        let call = |method: Method, path: &str, body: Vec<u8>, key: &str| {
            let request = merchant_request(method, path, body, key);
            let app = app.clone();
            async move {
                let response = app.oneshot(request).await?;
                let status = response.status();
                anyhow::Ok((status, response_json(response).await?))
            }
        };

        // The owner reaches every one of its objects; its refund request succeeds.
        for (method, path, body) in &object_requests {
            let (status, answer) =
                call(method.clone(), path, body.clone(), &owner_key).await?;
            ensure!(
                status == StatusCode::OK,
                "owner {method} {path}: {status} {answer}"
            );
        }
        for path in &lists {
            let (status, answer) =
                call(Method::GET, path, Vec::new(), &owner_key).await?;
            ensure!(status == StatusCode::OK && answer["data"].as_array().map(Vec::len) == Some(1));
        }

        // Another account, and the owner's own key of the other mode, see nothing.
        for (who, key) in [
            ("other account", &other_key),
            ("other mode", &owner_test_key),
        ] {
            for (method, path, body) in object_requests.iter().chain(&key_mutations) {
                let (status, answer) = call(method.clone(), path, body.clone(), key).await?;
                ensure!(
                    status == StatusCode::NOT_FOUND
                        && answer["error"]["code"] == "resource_missing",
                    "{who} {method} {path}: {status} {answer}"
                );
            }
            for path in &lists {
                let (status, answer) = call(Method::GET, path, Vec::new(), key).await?;
                ensure!(
                    status == StatusCode::OK && answer["data"] == json!([]),
                    "{who} {path}: {status} {answer}"
                );
            }
            // A cursor naming a foreign deposit fails exactly like one naming no deposit.
            let (status, foreign) = call(
                Method::GET,
                &format!("/v1/deposits?starting_after={deposit}"),
                Vec::new(),
                key,
            )
            .await?;
            let unknown = topup::ids::format(topup::ids::DEPOSIT, Uuid::new_v4());
            let (unknown_status, missing) = call(
                Method::GET,
                &format!("/v1/deposits?starting_after={unknown}"),
                Vec::new(),
                key,
            )
            .await?;
            ensure!(
                status == unknown_status && foreign == missing,
                "{who}: {foreign}"
            );
        }
        // Nothing was written for the other tenants: the owner's objects are untouched.
        let refunds: i64 = sqlx::query_scalar("SELECT count(*) FROM refunds")
            .fetch_one(pool)
            .await?;
        ensure!(
            refunds == 3,
            "only the owner's own request created a refund"
        );
        Ok(())
    }
    .await;
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

/// An instance restored from backup serves reads only, and its `/healthz` carries the boot-time
/// restore-check report (`deploy/RESTORE.md`).
#[tokio::test]
async fn read_only_router_refuses_writes_and_reports_the_restore_check() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let report = std::env::temp_dir().join(format!(
        "topup-api-restore-check-{}.json",
        std::process::id()
    ));
    let result = async {
        let admin_key = SigningKey::from_bytes(&[44; 32]);
        let app = topup::api::read_only_router(
            app_state(database.app_pool.clone(), &admin_key),
            Some(report.clone()),
        );
        let healthz = || -> Result<_> {
            Ok(axum::http::Request::builder()
                .uri("/healthz")
                .body(Body::empty())?)
        };

        let response = app.clone().oneshot(healthz()?).await?;
        ensure!(response.status() == StatusCode::OK);
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
        ensure!(
            body == json!({"mode": "read-only", "restore_check": null}),
            "{body}"
        );

        std::fs::write(&report, r#"{"status":"ok","rpo_basis":"unanchored"}"#)?;
        let response = app.clone().oneshot(healthz()?).await?;
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
        ensure!(body["restore_check"]["status"] == "ok", "{body}");

        let response = app
            .clone()
            .oneshot(signed_request(
                Method::POST,
                "/v1/admin/accounts",
                serde_json::to_vec(&json!({
                    "name": "Phala Cloud",
                    "contact": {"name": "Ops", "email": "ops@product.test"},
                    "due_diligence": {"reference": "DD-1", "reviewed_at": "2026-09-28",
                                      "reviewed_by": "operator"},
                    "reason": "onboarding",
                }))?,
                ADMIN_KID,
                &admin_key,
                Utc::now().timestamp(),
            ))
            .await?;
        ensure!(response.status() == StatusCode::SERVICE_UNAVAILABLE);
        ensure!(response.headers().contains_key("retry-after"));
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
        ensure!(body["error"]["code"] == "service_restoring", "{body}");
        let accounts: i64 = sqlx::query_scalar("SELECT count(*) FROM accounts")
            .fetch_one(&database.app_pool)
            .await?;
        ensure!(accounts == 0);
        Ok(())
    }
    .await;
    let _ = std::fs::remove_file(&report);
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

#[tokio::test]
async fn frozen_chain_refuses_quotes() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let admin_key = SigningKey::from_bytes(&[32; 32]);
        let (product, product_key) = seed_product(&database.app_pool, "phala-cloud").await?;
        seed_customer(&database.app_pool, product.id, "frozen-account").await?;
        sqlx::query(
            r#"
            INSERT INTO reconciliation_blocks (block_key, scope, chain_id, check_name, reason)
            VALUES ('chain:1', 'chain', 1, 'address_derivation', 'test freeze')
            "#,
        )
        .execute(&database.app_pool)
        .await?;

        let app = test_router(&database.app_pool, &admin_key);
        let lock_body = serde_json::to_vec(&json!({
            "client_reference_id": "frozen-account", "amount": 1000, "currency": "usd",
            "chain_id": 1, "asset": "pha",
        }))?;
        let response = app
            .oneshot(merchant_request(
                Method::POST,
                "/v1/quotes",
                lock_body,
                &product_key,
            ))
            .await?;
        ensure!(response.status() == StatusCode::BAD_REQUEST);
        ensure!(response_json(response).await?["error"]["code"] == "chain_frozen");
        // A refused creation leaves no lock or lock address behind.
        let leftovers: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM quotes) + (SELECT count(*) FROM addresses)",
        )
        .fetch_one(&database.app_pool)
        .await?;
        ensure!(leftovers == 0);
        Ok(())
    }
    .await;
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

/// `POST /v1/admin/reconciliation_blocks/{block_key}/lift` is admin-signed, needs a reason,
/// audits the lift with the block it removed, and answers a repeat with the first lift.
#[tokio::test]
async fn admin_metrics_serve_rpc_call_counters_to_the_admin_only() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let admin_key = SigningKey::from_bytes(&[38; 32]);
        let (_, product_key) = seed_product(&database.app_pool, "phala-cloud").await?;
        let app = test_router(&database.app_pool, &admin_key);
        let now = Utc::now().timestamp();
        let path = "/v1/admin/metrics";
        topup::observability::metrics::render_chain_reads(
            &database.app_pool,
            &topup::routes::RouteSet::default(),
        )
        .await?;

        let response = app
            .clone()
            .oneshot(merchant_request(
                Method::GET,
                path,
                Vec::new(),
                &product_key,
            ))
            .await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);

        let response = app
            .oneshot(signed_request(
                Method::GET,
                path,
                Vec::new(),
                ADMIN_KID,
                &admin_key,
                now + 1,
            ))
            .await?;
        ensure!(response.status() == StatusCode::OK);
        ensure!(
            response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("text/plain; version=0.0.4"))
        );
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let text = String::from_utf8(body.to_vec())?;
        ensure!(
            text.contains("# TYPE topup_http_requests_total counter"),
            "{text}"
        );
        for metric in [
            "# TYPE topup_db_pool_connections gauge",
            "topup_db_pool_connections{state=\"idle\"}",
            "topup_db_pool_connections{state=\"in_use\"}",
            "topup_db_pool_max_connections 8",
            "# TYPE topup_db_pool_acquire_timeouts_total counter",
        ] {
            ensure!(text.contains(metric), "missing {metric}");
        }
        Ok(())
    }
    .await;
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

#[tokio::test]
async fn attestation_binds_the_callers_account_keys_and_needs_a_key() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let pool = &database.app_pool;
        let admin_key = SigningKey::from_bytes(&[30; 32]);
        let seed = [1; 32];
        let app = topup::api::router(app_state_with_attestor(
            pool.clone(),
            &admin_key,
            Arc::new(TestAttestor(seed)),
        ))
        .0;
        let (owner, live_key) = seed_product(pool, "attested").await?;
        let test_key = seed::create_api_key(pool, owner.id, false).await?;
        let (other, other_key) = seed_product(pool, "other").await?;
        let path = "/v1/attestation?nonce=00010203";
        let attest = |key: String| {
            let app = app.clone();
            async move {
                let response = app
                    .oneshot(merchant_request(Method::GET, path, Vec::new(), &key))
                    .await?;
                ensure!(response.status() == StatusCode::OK, "{}", response.status());
                response_json(response).await
            }
        };
        let check = |response: &Value, account: &Account, livemode: bool, versions: &[u32]| {
            let keys: Vec<AttestedWebhookKey> = versions
                .iter()
                .map(|&version| AttestedWebhookKey {
                    version,
                    public_key: TestAttestor::public_key(
                        seed,
                        &account.public_id,
                        livemode,
                        version,
                    ),
                })
                .collect();
            let listed: Vec<Value> = keys
                .iter()
                .map(|key| {
                    json!({
                        "version": key.version,
                        "public_key": format!(
                            "whpk_{}",
                            base64::engine::general_purpose::STANDARD.encode(key.public_key.0)
                        ),
                    })
                })
                .collect();
            let returned: Vec<Value> = response["webhook_keys"]
                .as_array()
                .context("webhook keys")?
                .iter()
                .map(|key| {
                    json!({
                        "version": key["version"],
                        "public_key": key["public_key"],
                    })
                })
                .collect();
            let expected = report_data(&[0, 1, 2, 3], &account.public_id, livemode, &keys)
                .context("report data")?;
            ensure!(response["object"] == "attestation" && response["tdx_quote"] == "");
            ensure!(response["account"] == account.public_id.as_str());
            ensure!(response["livemode"] == livemode);
            ensure!(returned == listed, "{response}");
            ensure!(response["report_data"] == hex::encode(expected));
            Ok(())
        };

        let live = attest(live_key.clone()).await?;
        check(&live, &owner, true, &[1])?;
        let test = attest(test_key.clone()).await?;
        check(&test, &owner, false, &[1])?;
        let other_account = attest(other_key).await?;
        check(&other_account, &other, true, &[1])?;
        // Every account and mode has its own key.
        let public_keys = [&live, &test, &other_account]
            .map(|response| response["webhook_keys"][0]["public_key"].clone());
        ensure!(public_keys[0] != public_keys[1] && public_keys[0] != public_keys[2]);

        // Without a key, or with an unknown one, there is no attestation.
        let anonymous = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(path)
                    .body(Body::empty())?,
            )
            .await?;
        ensure!(anonymous.status() == StatusCode::UNAUTHORIZED);
        let forged = app
            .clone()
            .oneshot(merchant_request(
                Method::GET,
                path,
                Vec::new(),
                "ppay_sk_live_0000000000000000000000000000000000000000000",
            ))
            .await?;
        ensure!(forged.status() == StatusCode::UNAUTHORIZED);

        // A roll of the live key signs with both until the old one expires; test mode is apart.
        let roll = |expires_in: u32| {
            let app = app.clone();
            let live_key = live_key.clone();
            async move {
                app.oneshot(merchant_request(
                    Method::POST,
                    "/v1/account/webhook_keys/roll",
                    serde_json::to_vec(&json!({ "expires_in": expires_in }))?,
                    &live_key,
                ))
                .await
                .map_err(anyhow::Error::from)
            }
        };
        let too_long = roll(604_801).await?;
        ensure!(too_long.status() == StatusCode::BAD_REQUEST);
        // A live roll keeps the old key for at least the 48-hour treasury time-lock.
        for too_short in [0, 3600, 172_799] {
            let refused = roll(too_short).await?;
            ensure!(refused.status() == StatusCode::BAD_REQUEST, "{too_short}");
            ensure!(response_json(refused).await?["error"]["param"] == "expires_in");
        }
        let rolled = roll(172_800).await?;
        ensure!(rolled.status() == StatusCode::OK);
        let account = response_json(rolled).await?;
        ensure!(account["webhook_keys"][0] == json!({"version": 2, "expires_at": null}));
        ensure!(account["webhook_keys"][1]["version"] == 1);
        let expires_at = account["webhook_keys"][1]["expires_at"]
            .as_i64()
            .context("the old key expires")?;
        ensure!(
            (Utc::now().timestamp() + 172_790..=Utc::now().timestamp() + 172_800)
                .contains(&expires_at)
        );
        let overlap = attest(live_key.clone()).await?;
        check(&overlap, &owner, true, &[2, 1])?;
        ensure!(overlap["webhook_keys"][1]["expires_at"] == expires_at);
        check(&attest(test_key.clone()).await?, &owner, false, &[1])?;
        let announced: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE account_id = $1 AND livemode \
             AND type = 'account.updated'",
        )
        .bind(owner.id)
        .fetch_one(pool)
        .await?;
        ensure!(announced == 1, "{announced}");
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit WHERE account_id = $1 AND action = 'webhook_key.roll'",
        )
        .bind(owner.id)
        .fetch_one(pool)
        .await?;
        ensure!(audited == 1);

        // Rolling again keeps the previous keys no longer than the new overlap.
        ensure!(roll(172_800).await?.status() == StatusCode::OK);
        check(&attest(live_key.clone()).await?, &owner, true, &[3, 2, 1])?;
        // Test mode may drop the previous key at once.
        let test_roll = app
            .clone()
            .oneshot(merchant_request(
                Method::POST,
                "/v1/account/webhook_keys/roll",
                serde_json::to_vec(&json!({ "expires_in": 0 }))?,
                &test_key,
            ))
            .await?;
        ensure!(test_roll.status() == StatusCode::OK);
        check(&attest(test_key.clone()).await?, &owner, false, &[2])?;

        // A live key attests only while the operator keeps live mode enabled (design D12).
        sqlx::query("UPDATE accounts SET charges_enabled = false WHERE id = $1")
            .bind(owner.id)
            .execute(pool)
            .await?;
        let refused = app
            .clone()
            .oneshot(merchant_request(Method::GET, path, Vec::new(), &live_key))
            .await?;
        ensure!(refused.status() == StatusCode::FORBIDDEN);
        ensure!(response_json(refused).await?["error"]["code"] == "testmode_charges_only");
        check(&attest(test_key).await?, &owner, false, &[2])?;
        Ok(())
    }
    .await;
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

#[tokio::test]
async fn migration_export_key_requires_admin_auth_and_valid_nonce() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let admin = SigningKey::from_bytes(&[31; 32]);
        let app = topup::api::router(app_state(database.app_pool.clone(), &admin)).0;
        let response = app
            .clone()
            .oneshot(
                axum::http::Request::get("/v1/admin/migration/export-key?nonce=01")
                    .body(Body::empty())?,
            )
            .await?;
        ensure!(response.status() == StatusCode::UNAUTHORIZED);
        for nonce in ["", "a", "zz", &"ab".repeat(33)] {
            let path = format!("/v1/admin/migration/export-key?nonce={nonce}");
            let response = app
                .clone()
                .oneshot(signed_request(
                    Method::GET,
                    &path,
                    vec![],
                    ADMIN_KID,
                    &admin,
                    Utc::now().timestamp(),
                ))
                .await?;
            ensure!(response.status() == StatusCode::BAD_REQUEST);
        }
        Ok(())
    }
    .await;
    let cleanup = database.cleanup().await;
    result.and(cleanup)
}

#[tokio::test]
async fn openapi_snapshot() -> Result<()> {
    let admin_key = SigningKey::from_bytes(&[29; 32]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused:unused@127.0.0.1/unused")?;
    let state = app_state(pool, &admin_key);
    let actual = topup::api::openapi_json(state.clone())?;
    let document: Value = serde_json::from_str(&actual)?;
    ensure!(document["info"]["title"] == "Phala Pay API");
    ensure!(document["info"]["version"] == env!("CARGO_PKG_VERSION"));
    ensure!(document["info"]["description"].as_str().is_some());
    assert_query_parameters(&document)?;
    let admin = topup::api::openapi_admin_json(state)?;
    ensure!(serde_json::from_str::<Value>(&admin)?["info"]["title"] == "Phala Pay admin API");
    for (name, actual) in [("openapi.json", actual), ("openapi.admin.json", admin)] {
        let path = format!("{}/{name}", env!("CARGO_MANIFEST_DIR"));
        if std::env::var_os("UPDATE_OPENAPI").is_some() {
            std::fs::write(&path, &actual)?;
        }
        let expected = std::fs::read_to_string(&path).context("read committed OpenAPI snapshot")?;
        ensure!(
            actual == expected,
            "{name} drifted; regenerate it with UPDATE_OPENAPI=1 and review it"
        );
    }
    Ok(())
}

/// A path or method the API does not serve answers Stripe's error object, with its `doc_url`,
/// never an empty body.
#[tokio::test]
async fn unrecognized_requests_answer_the_error_object() -> Result<()> {
    let admin_key = SigningKey::from_bytes(&[29; 32]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused:unused@127.0.0.1/unused")?;
    let router = test_router(&pool, &admin_key);
    for (method, path) in [
        (Method::GET, "/v1/no_such_resource"),
        (Method::DELETE, "/v1/config"),
    ] {
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .body(Body::empty())?,
            )
            .await?;
        ensure!(
            response.status() == StatusCode::NOT_FOUND,
            "{method} {path}"
        );
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await?)?;
        let error = &body["error"];
        ensure!(error["type"] == "invalid_request_error" && error["code"] == "resource_missing");
        ensure!(
            error["doc_url"]
                == "https://phala-network.github.io/phala-pay/#section/Errors/resource_missing",
            "{body}"
        );
    }
    Ok(())
}

fn test_router(pool: &sqlx::PgPool, admin_key: &SigningKey) -> axum::Router {
    topup::api::router(app_state(pool.clone(), admin_key)).0
}

fn app_state(pool: sqlx::PgPool, admin_key: &SigningKey) -> AppState {
    app_state_with_attestor(pool, admin_key, Arc::new(DstackAttestor::new()))
}

fn app_state_with_attestor(
    pool: sqlx::PgPool,
    admin_key: &SigningKey,
    attestor: Arc<dyn Attestor>,
) -> AppState {
    let route: RouteFile = serde_saphyr::from_str(include_str!("fixtures/phala-cloud-pha.yaml"))
        .expect("valid route fixture");
    route.validate().expect("route fixture validates");
    AppState {
        pool,
        max_attached_pending_refunds_per_account: std::num::NonZeroU32::new(2)
            .expect("positive account refund limit"),
        max_attached_pending_refunds: std::num::NonZeroU32::new(2).expect("positive refund limit"),
        max_refund_attachments_per_day: 1,
        routes: Arc::new(topup::routes::RouteSet::new(vec![route]).expect("route loads")),
        maintenance_keys: Vec::new(),
        admin_key: VerificationKey::from_base64(
            ADMIN_KID.to_owned(),
            &public_key_base64(admin_key),
        )
        .expect("admin key is valid"),
        public_origin: PublicOrigin::parse(TEST_ORIGIN).expect("test origin is valid"),
        attestor,
        rate_lock_quotes: Arc::new(topup::locks::UnavailableQuoteProvider),
        client_reads: Arc::default(),
        rate_limits: Arc::default(),
        hint_limits: Arc::default(),
        transaction_hints: Arc::default(),
        screening: Arc::new(support::ClearScreener),
        sanctions_rescreen: Arc::default(),
        contract_signatures: Arc::new(topup::treasuries::UnavailableContractSignatures),
    }
}

/// Attestor deriving every key as `SHA-256(seed ‖ domain)`, as `topup attest --dev` does, with an
/// empty quote.
struct TestAttestor([u8; 32]);

impl TestAttestor {
    fn public_key(seed: [u8; 32], account: &str, livemode: bool, version: u32) -> Ed25519PublicKey {
        use sha2::{Digest as _, Sha256};
        let domain = WebhookKeyId::new(account, livemode, version)
            .map(|key| key.domain())
            .unwrap_or_default();
        let secret: [u8; 32] = Sha256::new()
            .chain_update(seed)
            .chain_update(domain.as_bytes())
            .finalize()
            .into();
        Ed25519PublicKey(SigningKey::from_bytes(&secret).verifying_key().to_bytes())
    }
}

impl Attestor for TestAttestor {
    fn attest<'a>(&'a self, request: AttestationRequest<'a>) -> AttestationFuture<'a> {
        Box::pin(async move {
            let webhook_keys: Vec<AttestedWebhookKey> = request
                .versions
                .iter()
                .map(|&version| AttestedWebhookKey {
                    version,
                    public_key: Self::public_key(
                        self.0,
                        request.account,
                        request.livemode,
                        version,
                    ),
                })
                .collect();
            let report_data = report_data(
                request.nonce,
                request.account,
                request.livemode,
                &webhook_keys,
            )
            .ok_or(topup::api::AttestationError::Unavailable)?;
            Ok(AttestationEvidence {
                webhook_keys,
                report_data,
                quote: Vec::new(),
            })
        })
    }

    fn webhook_keys<'a>(
        &'a self,
        account: &'a str,
        livemode: bool,
        versions: &'a [u32],
    ) -> topup::api::WebhookKeysFuture<'a> {
        Box::pin(async move {
            Ok(versions
                .iter()
                .map(|&version| AttestedWebhookKey {
                    version,
                    public_key: Self::public_key(self.0, account, livemode, version),
                })
                .collect())
        })
    }
}

fn assert_query_parameters(document: &Value) -> Result<()> {
    let cases = [(
        "/v1/deposits",
        &[
            "client_reference_id",
            "quote",
            "status",
            "tx_hash",
            "created[gt]",
            "created[gte]",
            "created[lt]",
            "created[lte]",
            "limit",
            "starting_after",
            "ending_before",
            "expand[]",
        ][..],
    )];
    for (path, expected_names) in cases {
        let parameters = document["paths"][path]["get"]["parameters"]
            .as_array()
            .context("OpenAPI operation parameters")?;
        for name in expected_names {
            let parameter = parameters
                .iter()
                .find(|parameter| parameter["name"] == *name)
                .with_context(|| format!("missing query parameter {name}"))?;
            ensure!(parameter["in"] == "query");
            ensure!(parameter.get("required").and_then(Value::as_bool) != Some(true));
        }
    }

    let nonce = document["paths"]["/v1/attestation"]["get"]["parameters"]
        .as_array()
        .context("attestation parameters")?
        .iter()
        .find(|parameter| parameter["name"] == "nonce")
        .context("missing nonce parameter")?;
    ensure!(nonce["in"] == "query");
    ensure!(nonce["required"] == true);
    Ok(())
}

/// A live account signing with `key`, with a webhook endpoint.
/// A live account and its live secret key.
async fn seed_product(pool: &sqlx::PgPool, name: &str) -> Result<(Account, String)> {
    let account = seed::create_account(
        pool,
        &NewAccount {
            webhook_url: "https://product.test/webhooks".to_owned(),
            ..NewAccount::named(name)
        },
    )
    .await?;
    let key = seed::create_api_key(pool, account.id, true).await?;
    seed::set_treasury(pool, account.id, true, 1, seed::FIXTURE_TREASURY).await?;
    let route: RouteFile = serde_saphyr::from_str(include_str!("fixtures/phala-cloud-pha.yaml"))?;
    seed::accept_routes(pool, account.id, true, &[&route]).await?;
    Ok((account, key))
}

async fn seed_customer(
    pool: &sqlx::PgPool,
    account_id: Uuid,
    client_reference_id: &str,
) -> Result<topup::db::Customer> {
    Ok(seed::create_customer(
        pool,
        &NewCustomer {
            id: Uuid::new_v4(),
            account_id,
            livemode: true,
            client_reference_id: client_reference_id.to_owned(),
            paused_scopes: Vec::new(),
        },
    )
    .await?)
}

/// A live deposit of a new customer of `account_id`.
async fn seed_other_tenant_deposit(pool: &sqlx::PgPool, account_id: Uuid) -> Result<Uuid> {
    let customer = seed_customer(pool, account_id, "other-account").await?;
    let address = seed::insert_address(
        pool,
        &NewAddress {
            id: Uuid::new_v4(),
            customer_id: customer.id,
            chain_id: 1,
            route: "other-route".to_owned(),
            salt: B256::from_str(
                "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )?,
            address: Address::from_str("0x1111111111111111111111111111111111111111")?,
        },
    )
    .await?;
    let tx_hash =
        B256::from_str("0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")?;
    topup::db::insert_deposit(
        pool,
        &NewDeposit {
            chain_id: 1,
            tx_hash,
            log_index: 0,
            receipt_log_index: 0,
            tx_from: alloy_primitives::Address::ZERO,
            tx_nonce: 0,
            is_final: true,
            block_number: 1,
            block_hash: B256::from_str(
                "0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            )?,
            block_time: Utc::now(),
            address_id: address.id,
            route: Some("other-route".to_owned()),
            route_version: Some(1),
            asset_contract: Address::from_str("0x2222222222222222222222222222222222222222")?,
            from_address: Address::from_str("0x3333333333333333333333333333333333333333")?,
            amount_atomic: AtomicAmount::new(U256::from(100_u64)),
            state: DepositState::Detected,
            reason: None,
            next_attempt_at: Utc::now(),
        },
    )
    .await?;
    Ok(deposit_id(1, tx_hash, 0))
}

async fn response_json(response: axum::response::Response) -> Result<Value> {
    let bytes = to_bytes(response.into_body(), 1_048_576).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Cache protection encloses router errors and the boot-time read-only gate, even before auth.
#[tokio::test]
async fn tenant_http_errors_and_read_only_rejections_are_not_stored() -> Result<()> {
    let admin_key = SigningKey::from_bytes(&[29; 32]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused:unused@127.0.0.1/unused")?;
    let state = app_state(pool, &admin_key);
    for router in [
        topup::api::router(state.clone()).0,
        topup::api::read_only_router(state, None),
    ] {
        for (method, path) in [
            (Method::GET, "/v1/no_such_resource"),
            (Method::DELETE, "/v1/config"),
            (Method::GET, "/v1/quotes/qt_invalid?client_secret=invalid"),
            (Method::POST, "/v1/api_keys"),
        ] {
            let response = router
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())?,
                )
                .await?;
            ensure!(response.status().is_client_error() || response.status().is_server_error());
            ensure!(response.headers()["cache-control"] == "no-store", "{path}");
        }
        let document = router
            .clone()
            .oneshot(axum::http::Request::get("/openapi.json").body(Body::empty())?)
            .await?;
        ensure!(document.status() == StatusCode::OK);
        ensure!(!document.headers().contains_key("cache-control"));
        let credentialed = router
            .oneshot(
                axum::http::Request::get("/unknown")
                    .header("Authorization", "Bearer invalid")
                    .body(Body::empty())?,
            )
            .await?;
        ensure!(credentialed.headers()["cache-control"] == "no-store");
    }
    Ok(())
}

/// Saturating the router's shared admission permits reaches the real HandleErrorLayer path,
/// before auth or a handler. No worker tasks are spawned; every pending future is dropped.
#[tokio::test]
async fn load_shed_responses_match_the_shared_unavailable_contract() -> Result<()> {
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    use std::time::Duration;

    support::with_database(|database| {
        Box::pin(async move {
            let pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(1)
                .connect(&database.app_url)
                .await?;
            let held = pool.acquire().await?;
            let admin_key = SigningKey::from_bytes(&[49; 32]);
            let (app, docs) = topup::api::router(app_state(pool.clone(), &admin_key));
            let mut pending = Vec::with_capacity(256);
            for _ in 0..256 {
                let mut request = signed_request(
                    Method::GET,
                    "/v1/admin/reports/daily",
                    Vec::new(),
                    ADMIN_KID,
                    &admin_key,
                    Utc::now().timestamp(),
                );
                *request.body_mut() = Body::from_stream(futures_util::stream::pending::<
                    Result<axum::body::Bytes, std::io::Error>,
                >());
                let mut future = Box::pin(app.clone().oneshot(request));
                poll_fn(|context| match future.as_mut().poll(context) {
                    Poll::Pending => Poll::Ready(Ok(())),
                    Poll::Ready(_) => Poll::Ready(Err(anyhow::anyhow!(
                        "admitted admin request did not wait for its incomplete body"
                    ))),
                })
                .await?;
                pending.push(future);
            }
            let request = axum::http::Request::get("/v1/account").body(Body::empty())?;
            let response =
                tokio::time::timeout(Duration::from_secs(2), app.oneshot(request)).await??;
            // Release every permit and connection before assertions so failures leave no work behind.
            drop(pending);
            drop(held);
            pool.close().await;
            ensure!(response.status() == StatusCode::SERVICE_UNAVAILABLE);
            ensure!(response.headers()["content-type"] == "application/json");
            ensure!(response.headers()["retry-after"] == "1");
            ensure!(response.headers()["cache-control"] == "no-store");
            let request_id = response.headers()["request-id"].to_str()?;
            ensure!(request_id.starts_with("req_") && request_id.len() == 36);
            let body = response_json(response).await?;
            ensure!(body["error"]["type"] == "api_error" && body["error"]["code"] == "unavailable");
            let documented = &docs.merchant["paths"]["/v1/account"]["get"]["responses"]["503"];
            ensure!(
                documented["content"]["application/json"]["schema"]["$ref"]
                    == "#/components/schemas/ErrorResponse"
            );
            ensure!(documented["headers"]["Retry-After"]["required"] == false);
            Ok(())
        })
    })
    .await
}

/// Admission leases drain writes, boot health reopens the new process, and expiry needs no worker.
#[tokio::test]
async fn instance_maintenance_admission_and_expiry() -> Result<()> {
    let Some(database) = TestDatabase::create().await? else {
        return Ok(());
    };
    let result = async {
        let key = SigningKey::from_bytes(&[91; 32]);
        let app = test_router(&database.app_pool, &key);
        let now = Utc::now().timestamp();
        let account = seed::create_account(&database.app_pool, &NewAccount::named("maintenance-test")).await?;
        let merchant_key = seed::create_api_key(&database.app_pool, account.id, false).await?;
        seed::set_account_paused_scopes(&database.app_pool, account.id, &["quotes".to_owned()]).await?;
        let pause = |owner: &str, duration: i64| -> Result<_> {
            Ok(signed_request(
                Method::POST, "/v1/admin/instance/pause",
                serde_json::to_vec(&json!({"owner": owner, "duration_seconds": duration, "reason": "test upgrade"}))?,
                ADMIN_KID, &key, now,
            ))
        };
        let response = app.clone().oneshot(pause("deploy-1", 901)?).await?;
        ensure!(response.status() == StatusCode::BAD_REQUEST);
        let response = app.clone().oneshot(pause("deploy-1", 900)?).await?;
        ensure!(response.status() == StatusCode::OK);
        let response = app.clone().oneshot(pause("deploy-2", 900)?).await?;
        ensure!(response.status() == StatusCode::BAD_REQUEST, "another owner cannot replace the lease");
        for path in ["/v1/quotes", "/v1/deposit_addresses"] {
            let request = axum::http::Request::post(path)
                .header("Authorization", format!("Bearer {merchant_key}"))
                .header("Idempotency-Key", "upgrade-test")
                .body(Body::empty())?;
            let response = app.clone().oneshot(request).await?;
            ensure!(response.status() == StatusCode::SERVICE_UNAVAILABLE);
            ensure!(response.headers()["retry-after"] == "5");
            ensure!(!response.headers().contains_key("idempotent-replayed"));
            let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
            ensure!(body["error"]["code"] == "service_maintenance");
        }
        let claims: i64 = sqlx::query_scalar("SELECT count(*) FROM idempotency_keys WHERE key = 'upgrade-test'")
            .fetch_one(&database.app_pool).await?;
        ensure!(claims == 0, "maintenance never claims or saves the idempotency key");
        let response = app.clone().oneshot(signed_request(Method::POST,
            "/v1/admin/accounts", b"{}".to_vec(), ADMIN_KID, &key, now)).await?;
        ensure!(response.status() == StatusCode::SERVICE_UNAVAILABLE, "admin business mutations are paused too");
        let response = app.clone().oneshot(axum::http::Request::get("/v1/account")
            .header("Authorization", format!("Bearer {merchant_key}"))
            .body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::OK, "merchant reads continue");
        let response = app.clone().oneshot(signed_request(Method::GET,
            "/v1/admin/reports/daily", vec![], ADMIN_KID, &key, now)).await?;
        ensure!(response.status() == StatusCode::OK, "reads continue during maintenance");
        let response = app.clone().oneshot(axum::http::Request::get("/healthz").body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::OK, "health is independent of admission");
        let response = app.clone().oneshot(signed_request(Method::POST,
            "/v1/admin/instance/resume", serde_json::to_vec(&json!({"owner":"deploy-2", "reason":"stale cleanup"}))?,
            ADMIN_KID, &key, now)).await?;
        ensure!(response.status() == StatusCode::BAD_REQUEST, "stale cleanup cannot lift the lease");
        let response = app.clone().oneshot(signed_request(Method::POST,
            "/v1/admin/instance/resume", serde_json::to_vec(&json!({"owner":"deploy-1", "reason":"healthy"}))?,
            ADMIN_KID, &key, now)).await?;
        ensure!(response.status() == StatusCode::OK);
        let response = app.clone().oneshot(axum::http::Request::post("/v1/quotes")
                .header("Authorization", format!("Bearer {merchant_key}"))
                .header("Idempotency-Key", "upgrade-test")
                .header("Content-Type", "application/json")
                .body(Body::from("{}"))?).await?;
        ensure!(response.status() == StatusCode::BAD_REQUEST, "normal admission resumes");
        let response = app.clone().oneshot(pause("deploy-3", 1)?).await?;
        ensure!(response.status() == StatusCode::OK);
        // The process deadline expires without a deployment runner or expiry worker.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let response = app.clone().oneshot(axum::http::Request::post("/v1/quotes")
                .header("Authorization", format!("Bearer {merchant_key}"))
                .header("Idempotency-Key", "upgrade-test")
                .header("Content-Type", "application/json")
                .body(Body::from("{}"))?).await?;
        ensure!(response.status() == StatusCode::BAD_REQUEST, "deadline auto-clears admission");
        let response = app.clone().oneshot(signed_request(Method::GET,
            "/v1/admin/instance/pause", vec![], ADMIN_KID, &key, now)).await?;
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
        ensure!(body["paused_scopes"] == json!([]));
        // A replacement process gates writes until its own health passes. No schema migration
        // or persisted maintenance lease can block an older rollback image's startup.
        let (restarted, _) = topup::api::booting_router(app_state(database.app_pool.clone(), &key));
        let write = || axum::http::Request::post("/v1/quotes")
            .header("Authorization", format!("Bearer {merchant_key}"))
            .header("Content-Type", "application/json")
            .body(Body::from("{}"));
        let response = restarted.clone().oneshot(write()?).await?;
        ensure!(response.status() == StatusCode::SERVICE_UNAVAILABLE, "boot waits for health");
        let response = restarted.clone().oneshot(axum::http::Request::get("/healthz").body(Body::empty())?).await?;
        ensure!(response.status() == StatusCode::OK);
        let response = restarted.clone().oneshot(write()?).await?;
        ensure!(response.status() == StatusCode::BAD_REQUEST, "healthy boot auto-clears maintenance");
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM audit WHERE subject = 'instance'")
            .fetch_one(&database.owner_pool).await?;
        ensure!(count == 3, "only accepted pause/resume mutations are audited");
        let business_scopes: Vec<String> = sqlx::query_scalar("SELECT paused_scopes FROM accounts WHERE id = $1")
            .bind(account.id).fetch_one(&database.app_pool).await?;
        ensure!(business_scopes == vec!["quotes"], "upgrade never clears business incident pauses");
        Ok(())
    }.await;
    database.cleanup().await?;
    result
}

#[tokio::test]
async fn manual_sanctions_require_admin_signature_and_are_audited_atomically() -> Result<()> {
    support::with_database(|db|Box::pin(async move {
        let key=SigningKey::from_bytes(&[29;32]);
        let state = app_state(db.app_pool.clone(), &key);
        let notify = state.sanctions_rescreen.clone();
        let app = topup::api::router(state).0;
        let address=alloy_primitives::Address::repeat_byte(0x11);
        let body=serde_json::to_vec(&json!({"address":format!("{address:#x}"),"reason":"reviewed fixture","source_ref":"UK:test"}))?;
        let path="/v1/admin/sanctions/manual/add";
        let unauthorized=app.clone().oneshot(axum::http::Request::post(path).header("content-type","application/json").body(axum::body::Body::from(body.clone()))?).await?;
        ensure!(unauthorized.status()==StatusCode::UNAUTHORIZED);
        ensure!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM sanctions_manual_entries").fetch_one(&db.app_pool).await?==0);
        let missing = app.clone().oneshot(signed_request(Method::POST,"/v1/admin/sanctions/manual/remove",body.clone(),ADMIN_KID,&key,Utc::now().timestamp())).await?;
        ensure!(missing.status() == StatusCode::NOT_FOUND);
        ensure!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit WHERE action='sanctions.manual_removed'").fetch_one(&db.app_pool).await? == 0);
        let unsigned = app.clone().oneshot(axum::http::Request::get("/v1/admin/sanctions/manual").body(Body::empty())?).await?;
        ensure!(unsigned.status() == StatusCode::UNAUTHORIZED);
        for (path,active,reason) in [(path,true,"initial designation"),("/v1/admin/sanctions/manual/remove",false,"designation withdrawn"),(path,true,"designation reinstated")] {
            // Distinct audited actions need distinct signatures; an exact replay is refused.
            let body=serde_json::to_vec(&json!({"address":format!("{address:#x}"),"reason":reason,"source_ref":"UK:test"}))?;
            let response=app.clone().oneshot(signed_request(Method::POST,path,body.clone(),ADMIN_KID,&key,Utc::now().timestamp())).await?;
            ensure!(response.status()==StatusCode::OK);
            let entry_active:bool=sqlx::query_scalar("SELECT removed_at IS NULL FROM sanctions_manual_entries WHERE evm_address=$1").bind(address.as_slice()).fetch_one(&db.app_pool).await?;
            ensure!(entry_active==active);
            tokio::time::timeout(std::time::Duration::from_secs(1), notify.notified()).await?;
            if !active {
                let repeated = serde_json::to_vec(&json!({"address":format!("{address:#x}"),"reason":"already removed","source_ref":"UK:test"}))?;
                let response = app.clone().oneshot(signed_request(Method::POST,path,repeated,ADMIN_KID,&key,Utc::now().timestamp())).await?;
                ensure!(response.status() == StatusCode::NOT_FOUND);
            }
        }
        let response = app.clone().oneshot(signed_request(Method::GET,"/v1/admin/sanctions/manual",vec![],ADMIN_KID,&key,Utc::now().timestamp())).await?;
        ensure!(response.status() == StatusCode::OK);
        let listed: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
        ensure!(listed["entries"].as_array().context("manual list")?.len() == 1);
        ensure!(listed["entries"][0]["address"] == format!("{address:#x}"));
        ensure!(listed["entries"][0]["reason"] == "designation reinstated");
        ensure!(listed["entries"][0]["source_ref"] == "UK:test");
        let report = app.clone().oneshot(signed_request(Method::GET,"/v1/admin/reports/daily",vec![],ADMIN_KID,&key,Utc::now().timestamp())).await?;
        ensure!(report.status() == StatusCode::OK);
        let report: Value = serde_json::from_slice(&to_bytes(report.into_body(), 65536).await?)?;
        ensure!(report["sanctions_manual_entries"] == 1);
        let unprefixed=serde_json::to_vec(&json!({"address":"11".repeat(20),"reason":"fixture","source_ref":"UK:test"}))?;
        let response=app.clone().oneshot(signed_request(Method::POST,path,unprefixed,ADMIN_KID,&key,Utc::now().timestamp())).await?;
        ensure!(response.status()==StatusCode::BAD_REQUEST);
        ensure!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit WHERE action IN ('sanctions.manual_added','sanctions.manual_removed') AND actor_type='admin'").fetch_one(&db.app_pool).await?==3);
        let malformed=serde_json::to_vec(&json!({"address":"0xinvalid","reason":"fixture","source_ref":"UK:test"}))?;
        let response=app.clone().oneshot(signed_request(Method::POST,path,malformed,ADMIN_KID,&key,Utc::now().timestamp())).await?;
        ensure!(response.status()==StatusCode::BAD_REQUEST);
        ensure!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM audit WHERE action IN ('sanctions.manual_added','sanctions.manual_removed')").fetch_one(&db.app_pool).await?==3);
        Ok(())
    })).await
}

#[tokio::test]
async fn alerts_admin_actions_are_audited_and_authentication_is_required() -> Result<()> {
    support::with_database(|database| Box::pin(async move {
        let pool = &database.app_pool;
        let key = SigningKey::from_bytes(&[71; 32]);
        let maintenance = SigningKey::from_bytes(&[72; 32]);
        let mut state = app_state(pool.clone(), &key);
        state.maintenance_keys.push(VerificationKey::from_base64("maintenance/test".to_owned(), &public_key_base64(&maintenance)).map_err(anyhow::Error::msg)?);
        let app = topup::api::router(state).0;
        let id = Uuid::new_v4();
        let public_id = topup::ids::format(topup::ids::ALERT, id);
        sqlx::query("INSERT INTO alerts(id,name,grouping_key,severity,tags,runbook,first_seen_at,last_seen_at) VALUES($1,'TopupApiManagementTest','{}','warning','{}','https://example.invalid/runbook',now(),now())")
            .bind(id).execute(pool).await?;
        let path = format!("/v1/admin/alerts/{public_id}");
        for (method, endpoint) in [(Method::GET, "/v1/admin/alerts".to_owned()), (Method::GET, path.clone()),
            (Method::POST, format!("{path}/acknowledge")), (Method::POST, format!("{path}/silence")),
            (Method::POST, format!("{path}/unsilence")), (Method::POST, format!("{path}/resolve"))] {
            let denied = app.clone().oneshot(merchant_request(method.clone(), &endpoint, vec![], "not-an-admin-key")).await?;
            ensure!(denied.status() == StatusCode::UNAUTHORIZED);
            let denied = app.clone().oneshot(signed_request(method, &endpoint, vec![], "maintenance/test", &maintenance, Utc::now().timestamp())).await?;
            ensure!(denied.status() == StatusCode::FORBIDDEN);
        }
        let admin = |method, endpoint: &str, body| support::signed_request_with_key(method, endpoint, body, ADMIN_KID, &key, Utc::now().timestamp(), &Uuid::new_v4().to_string());
        let response = app.clone().oneshot(admin(Method::GET, &path, vec![])).await?;
        ensure!(response.status() == StatusCode::OK);
        ensure!(response_json(response).await?["id"] == public_id);
        let mut acknowledged = Value::Null;
        for _ in 0..2 {
            let response = app.clone().oneshot(admin(Method::POST, &format!("{path}/acknowledge"), vec![])).await?;
            ensure!(response.status() == StatusCode::OK);
            let body = response_json(response).await?;
            ensure!(body["acknowledged_by"] == format!("admin:{ADMIN_KID}"));
            if !acknowledged.is_null() { ensure!(body["acknowledged_at"] == acknowledged); }
            acknowledged = body["acknowledged_at"].clone();
        }
        let until = (Utc::now() + Duration::hours(1)).timestamp();
        for invalid in [Utc::now().timestamp() - 1, (Utc::now() + Duration::days(8)).timestamp(), i64::MAX] {
            let response = app.clone().oneshot(admin(Method::POST, &format!("{path}/silence"), serde_json::to_vec(&json!({"until":invalid}))?)).await?;
            ensure!(response.status() == StatusCode::BAD_REQUEST);
        }
        let response = app.clone().oneshot(admin(Method::POST, &format!("{path}/silence"), serde_json::to_vec(&json!({"until":until}))?)).await?;
        ensure!(response.status() == StatusCode::OK);
        ensure!(response_json(response).await?["silenced_until"] == until);
        let visible = response_json(app.clone().oneshot(admin(Method::GET, "/v1/admin/alerts", vec![])).await?).await?;
        ensure!(visible["data"].as_array().context("alert list")?.len() == 1, "acknowledged/silenced alerts remain listed");
        let response = app.clone().oneshot(admin(Method::POST, &format!("{path}/unsilence"), vec![])).await?;
        ensure!(response_json(response).await?["silenced_until"].is_null());
        let response = app.clone().oneshot(admin(Method::POST, &format!("{path}/resolve"), vec![])).await?;
        ensure!(response_json(response).await?["resolved_at"].is_i64());
        let response = app.clone().oneshot(admin(Method::POST, &format!("{path}/silence"), serde_json::to_vec(&json!({"until":until}))?)).await?;
        ensure!(response.status() == StatusCode::BAD_REQUEST);
        let actions: Vec<(String, String, String)> = sqlx::query_as("SELECT action,actor_type,actor_id FROM audit WHERE subject=$1 ORDER BY created_at,id")
            .bind(&public_id).fetch_all(pool).await?;
        ensure!(actions.len() == 5);
        for (action, actor_type, actor_id) in &actions {
            ensure!(action.starts_with("alert.") && actor_type == "admin" && actor_id == ADMIN_KID);
        }
        for action in ["alert.acknowledged", "alert.silenced", "alert.unsilenced", "alert.resolved"] {
            ensure!(actions.iter().any(|(actual, _, _)| actual == action));
        }
        let missing = format!("/v1/admin/alerts/{}", topup::ids::format(topup::ids::ALERT, Uuid::new_v4()));
        ensure!(app.clone().oneshot(admin(Method::GET, &missing, vec![])).await?.status() == StatusCode::NOT_FOUND);
        Ok(())
    })).await
}

#[tokio::test]
async fn alerts_lists_filter_and_page_in_both_directions_newest_first() -> Result<()> {
    support::with_database(|database| Box::pin(async move {
        let pool = &database.app_pool;
        let key = SigningKey::from_bytes(&[73; 32]);
        let app = test_router(pool, &key);
        let mut ids = Vec::new();
        for index in 0..5_i64 {
            let id = Uuid::new_v4();
            ids.push(topup::ids::format(topup::ids::ALERT, id));
            sqlx::query("INSERT INTO alerts(id,name,grouping_key,severity,tags,runbook,first_seen_at,last_seen_at,resolved_at) \
                VALUES($1,$2,$3,'warning','{}','runbook',now()-$4::bigint*interval '1 second',now(),CASE WHEN $4::bigint=4 THEN now() END)")
                .bind(id).bind(if index == 4 { "TopupB" } else { "TopupA" }).bind(index.to_string()).bind(index)
                .execute(pool).await?;
        }
        let request = |query: &str| signed_request(Method::GET, &format!("/v1/admin/alerts{query}"), vec![], ADMIN_KID, &key, Utc::now().timestamp());
        let first = response_json(app.clone().oneshot(request("?limit=2")).await?).await?;
        ensure!(first["has_more"] == true && first["data"][0]["id"] == ids[0] && first["data"][1]["id"] == ids[1]);
        let second = response_json(app.clone().oneshot(request(&format!("?limit=2&starting_after={}", ids[1]))).await?).await?;
        ensure!(second["has_more"] == false && second["data"][0]["id"] == ids[2] && second["data"][1]["id"] == ids[3]);
        let previous = response_json(app.clone().oneshot(request(&format!("?limit=2&ending_before={}", ids[2]))).await?).await?;
        ensure!(previous["data"] == first["data"]);
        let resolved = response_json(app.clone().oneshot(request("?state=resolved&name=TopupB")).await?).await?;
        ensure!(resolved["data"][0]["id"] == ids[4]);
        let all = response_json(app.clone().oneshot(request("?state=all&limit=100")).await?).await?;
        ensure!(all["data"].as_array().context("all alerts")?.len() == 5);
        let empty = response_json(app.clone().oneshot(request("?name=unknown")).await?).await?;
        ensure!(empty["data"] == json!([]));
        for query in ["?state=bad", "?limit=0", "?limit=101", "?starting_after=bad", "?unknown=1"] {
            ensure!(app.clone().oneshot(request(query)).await?.status() == StatusCode::BAD_REQUEST);
        }
        ensure!(app.clone().oneshot(request(&format!("?starting_after={}&ending_before={}", ids[0], ids[1]))).await?.status() == StatusCode::BAD_REQUEST);
        Ok(())
    })).await
}

#[tokio::test]
async fn ignored_transfer_admin_report_is_authenticated_filtered_and_paginated() -> Result<()> {
    support::with_database(|d| Box::pin(async move {
        let owner=NewAccount::named("ignored transfer report");
        let (_,customer)=seed::create_account_and_customer(&d.app_pool,&owner,"ignored").await?;
        let address=seed::insert_address(&d.app_pool,&NewAddress{
            id:Uuid::new_v4(),customer_id:customer.id,chain_id:1,route:"phala-cloud-ethereum-pha-usd".into(),
            salt:B256::repeat_byte(0x45),address:Address::repeat_byte(0x56),
        }).await?;
        let ids=[Uuid::new_v4(),Uuid::new_v4()];
        for (index,id) in ids.into_iter().enumerate() {
            sqlx::query("INSERT INTO ignored_transfer_totals \
                (id,chain_id,address_id,token,block_number,block_hash,amount_atomic,event_count,evidence_hash,observed_day,created_at) \
                VALUES ($1,1,$2,$3,$4,$5,123,30,'fixture',CURRENT_DATE,now()+$4*interval '1 second')")
                .bind(id).bind(address.id).bind(format!("{:#x}",Address::repeat_byte(0x82)))
                .bind(i64::try_from(index)?).bind(format!("{:#x}",B256::repeat_byte(u8::try_from(index)?)))
                .execute(&d.app_pool).await?;
        }
        sqlx::query("INSERT INTO ignored_transfer_samples \
            (total_id,chain_id,address_id,token,observed_day,block_hash,log_index,tx_hash,from_address,amount_atomic,reason) \
            VALUES ($1,1,$2,$3,CURRENT_DATE,$4,7,$5,$6,123,'unsupported_asset')")
            .bind(ids[1]).bind(address.id).bind(format!("{:#x}",Address::repeat_byte(0x82)))
            .bind(format!("{:#x}",B256::repeat_byte(1))).bind(format!("{:#x}",B256::repeat_byte(0xab)))
            .bind(format!("{:#x}",Address::repeat_byte(0x44))).execute(&d.app_pool).await?;
        let admin=SigningKey::from_bytes(&[29;32]);let (app,_)=topup::api::router(app_state(d.app_pool.clone(),&admin));
        let path=format!("/v1/admin/ignored_transfers?limit=1&forwarder={}",topup::ids::format(topup::ids::FORWARDER,address.id));
        let unsigned=app.clone().oneshot(axum::http::Request::get(&path).body(Body::empty())?).await?;
        ensure!(unsigned.status()==StatusCode::UNAUTHORIZED);
        let get=|path:&str| signed_request(Method::GET,path,vec![],ADMIN_KID,&admin,Utc::now().timestamp());
        let response=app.clone().oneshot(get(&path)).await?;ensure!(response.status()==StatusCode::OK);
        let first=response_json(response).await?;
        ensure!(first["has_more"]==true && first["data"][0]["event_count"]==30);
        ensure!(first["data"][0]["amount_atomic"]=="123" && first["data"][0]["samples"][0]["log_index"]==7);
        let next=format!("{path}&starting_after={}",first["data"][0]["id"].as_str().context("aggregate id")?);
        let second=response_json(app.clone().oneshot(get(&next)).await?).await?;
        ensure!(second["has_more"]==false && second["data"][0]["id"]!=first["data"][0]["id"]);
        let empty=response_json(app.clone().oneshot(get("/v1/admin/ignored_transfers?chain_id=2")).await?).await?;
        ensure!(empty["data"]==json!([]));
        for invalid in ["chain_id=0","token=invalid","limit=101","starting_after=bad","unexpected=true"] {
            let path=format!("/v1/admin/ignored_transfers?{invalid}");
            ensure!(app.clone().oneshot(get(&path)).await?.status()==StatusCode::BAD_REQUEST);
        }
        Ok(())
    })).await
}

fn auth_request_from(key: &str, source: &str) -> Result<axum::http::Request<Body>> {
    let mut request = merchant_request(Method::GET, "/v1/account", vec![], key);
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        source.parse::<std::net::SocketAddr>()?,
    ));
    Ok(request)
}

#[tokio::test]
async fn unknown_keys_and_source_failures_bypass_saturated_authentication_slots() -> Result<()> {
    support::with_database(|db| Box::pin(async move {
        let admin = SigningKey::from_bytes(&[39; 32]);
        let (_, key) = seed_product(&db.app_pool, "auth abuse").await?;
        let state = app_state(db.app_pool.clone(), &admin);
        let app = topup::api::router(state).0;
        let cached = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
        ensure!(app.clone().oneshot(auth_request_from(&cached, "192.0.2.1:1")?).await?.status()==StatusCode::UNAUTHORIZED);
        // Successful keys refund the provisional failure reservation before the handler.
        for _ in 0..25 {
            ensure!(app.clone().oneshot(auth_request_from(&key, "192.0.2.2:1")?).await?.status()==StatusCode::OK);
        }
        // Different well-formed forgeries still share one source's failure budget.
        for _ in 0..20 {
            let forged = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
            ensure!(app.clone().oneshot(auth_request_from(&forged, "192.0.2.3:1")?).await?.status()==StatusCode::UNAUTHORIZED);
        }
        let mut lock = db.owner_pool.begin().await?;
        sqlx::query("LOCK TABLE restores IN ACCESS EXCLUSIVE MODE").execute(&mut *lock).await?;
        let slots = db.app_pool.options().get_max_connections() / 2;
        let mut pending = tokio::task::JoinSet::new();
        for _ in 0..slots {
            let forged = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
            pending.spawn(app.clone().oneshot(auth_request_from(&forged, "192.0.2.4:1")?));
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'SELECT EXISTS (SELECT 1 FROM restores%'")
                    .fetch_one(&db.owner_pool).await?;
                if waiting==i64::from(slots) { return Ok::<_,anyhow::Error>(()); }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await??;
        let response = tokio::time::timeout(std::time::Duration::from_secs(1),
            app.clone().oneshot(auth_request_from(&cached, "192.0.2.1:2")?)).await??;
        ensure!(response.status()==StatusCode::UNAUTHORIZED, "cached unknown key waited for DB admission");
        let fresh = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
        let mut spoofed = auth_request_from(&fresh, "192.0.2.3:2")?;
        spoofed.headers_mut().insert("x-forwarded-for", "192.0.2.99".parse()?);
        spoofed.headers_mut().insert("x-real-ip", "192.0.2.99".parse()?);
        let response = tokio::time::timeout(std::time::Duration::from_secs(1), app.clone().oneshot(spoofed)).await??;
        ensure!(response.status()==StatusCode::TOO_MANY_REQUESTS, "forwarding headers bypassed the source bucket");
        pending.abort_all();
        while let Some(joined) = pending.join_next().await { ensure!(joined.unwrap_err().is_cancelled()); }
        lock.rollback().await?;
        ensure!(app.clone().oneshot(auth_request_from(&key, "192.0.2.4:2")?).await?.status()==StatusCode::OK);
        Ok(())
    })).await
}

#[tokio::test]
async fn committed_key_issuance_invalidates_a_recent_unknown_hash() -> Result<()> {
    support::with_database(|db| {
        Box::pin(async move {
            let admin = SigningKey::from_bytes(&[39; 32]);
            let (account, _) = seed_product(&db.app_pool, "unknown key becoming valid").await?;
            let state = app_state(db.app_pool.clone(), &admin);
            let limits = state.rate_limits.clone();
            let app = topup::api::router(state).0;
            let mut transaction = db.app_pool.begin().await?;
            let issued = topup::api_keys::create(
                &mut *transaction,
                topup::tenancy::Scope::new(account.id, true),
                "new key",
                &topup::audit::Actor::admin("test"),
                "",
            )
            .await?;
            // The row is still uncommitted, so authentication caches its hash as unknown.
            ensure!(
                app.clone()
                    .oneshot(auth_request_from(&issued.secret, "192.0.2.1:1")?)
                    .await?
                    .status()
                    == StatusCode::UNAUTHORIZED
            );
            transaction.commit().await?;
            ensure!(
                app.clone()
                    .oneshot(auth_request_from(&issued.secret, "192.0.2.1:1")?)
                    .await?
                    .status()
                    == StatusCode::UNAUTHORIZED
            );
            // Same post-commit invalidation used by HTTP create/roll/recovery and account issuance.
            limits.invalidate_api_key(&issued.secret);
            ensure!(
                app.clone()
                    .oneshot(auth_request_from(&issued.secret, "192.0.2.1:1")?)
                    .await?
                    .status()
                    == StatusCode::OK
            );
            Ok(())
        })
    })
    .await
}
