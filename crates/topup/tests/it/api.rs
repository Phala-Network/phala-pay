//! In-process C9 API tests backed by PostgreSQL.

use crate::support::atomic;
use crate::support::fakes::CLEAR;
use crate::support::sql;
use std::str::FromStr;
use std::sync::Arc;

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use axum::body::Body;
use axum::http::{Method, StatusCode};
use base64::Engine as _;
use chrono::{Duration, Utc};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use topup::api::{
    AppState, AttestationEvidence, AttestationFuture, AttestationRequest, Attestor, VerificationKey,
};
use topup::db::{Account, NewDeposit};
use topup_adapters::attestation::{AttestedWebhookKey, report_data};
use topup_core::deposit::DepositState;
use topup_core::identity::deposit_id;
use topup_core::{Ed25519PublicKey, WebhookKeyId};
use uuid::Uuid;

use crate::support;
use crate::support::api::{self, ADMIN_KID, Api};
use crate::support::routes;
use crate::support::seed::{self, NewAccount, NewAddress};
use crate::support::{
    SignatureOptions, SignatureParameter, TEST_ORIGIN, merchant_request, public_key_base64,
    signed_request, signed_request_with_options,
};

/// Saturated authentication slots refuse well-formed keys promptly, while malformed keys,
/// payer reads, health checks, and admin requests keep their independent admission paths.
#[tokio::test]
async fn pre_auth_database_gate_bounds_bearer_work_and_preserves_other_requests() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (account, key) = seed_product(pool, "pre-auth-gate").await?;
        let customer = seed_customer(pool, account.id, "payer").await?;
        let address = seed::insert_address(
            pool,
            &NewAddress {
                address: Address::repeat_byte(0x72),
                ..NewAddress::of(customer.id, 0x71)
            },
        )
        .await?;
        let quote = address.quote_id.context("seeded quote")?;
        let state = app_state(pool);
        let secret = support::issue_client_secret(pool, &state.client_reads, quote).await?;
        let quote_path = format!("/v1/quotes/{}", topup::locks::quote_id(quote));
        let api = Api::new(state);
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
            pending.spawn(api.send(request));
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let waiting: i64 = sql::value(
                    &database.owner_pool,
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
                     AND wait_event_type = 'Lock' \
                     AND query LIKE 'SELECT EXISTS (SELECT 1 FROM restores%'",
                )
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
                api.merchant(&unknown).get(path),
            )
            .await
            .context("authentication slot wait exceeded its bound")??;
            ensure!(started.elapsed() >= std::time::Duration::from_millis(250));
            ensure!(response.status == StatusCode::SERVICE_UNAVAILABLE);
            ensure!(response.headers["retry-after"] == "1");
            ensure!(response.body["error"]["code"] == "unavailable");

            let mut bad_checksum = unknown.to_string();
            let last = bad_checksum.pop().context("key checksum")?;
            bad_checksum.push(if last == '0' { '1' } else { '0' });
            for invalid in ["malformed", bad_checksum.as_str()] {
                ensure!(topup::api_keys::check_format(invalid).is_none());
                let response = tokio::time::timeout(
                    std::time::Duration::from_millis(200),
                    api.merchant(invalid).get(path),
                )
                .await
                .context("invalid key waited for a database slot")??;
                ensure!(response.status == StatusCode::UNAUTHORIZED);
                ensure!(response.headers.contains_key("www-authenticate"));
                ensure!(response.body["error"]["code"] == "api_key_invalid");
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
        let view = support::client_quote(&api, &secret).await?;
        ensure!(view["id"] == topup::locks::quote_id(quote));
        api.public_get("/healthz").await?.expect(StatusCode::OK)?;
        api.admin_get("/v1/admin/instance/pause")
            .await?
            .expect(StatusCode::OK)?;

        lock.rollback().await?;
        while let Some(response) = pending.join_next().await {
            response??.expect(StatusCode::UNAUTHORIZED)?;
        }
        // Every failed authentication releases its slot; genuine Bearer requests work again.
        api.merchant(&key)
            .get("/v1/account")
            .await?
            .expect(StatusCode::OK)?;
        api.merchant(&key)
            .get(&quote_path)
            .await?
            .expect(StatusCode::OK)?;
        Ok(())
    })
    .await
}

/// Exercise every documented admin route, including new ones, against the same narrow key.
#[tokio::test]
async fn maintenance_keys_are_scoped_audited_and_replay_protected() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let admin = api::admin_key();
        let maintenance = SigningKey::from_bytes(&[7; 32]);
        let rotated = SigningKey::from_bytes(&[8; 32]);
        let mut state = app_state(pool);
        state.maintenance_keys = vec![
            VerificationKey::from_base64(
                "maintenance/v1".to_owned(),
                &public_key_base64(&maintenance),
            )
            .map_err(anyhow::Error::msg)?,
            VerificationKey::from_base64("maintenance/v2".to_owned(), &public_key_base64(&rotated))
                .map_err(anyhow::Error::msg)?,
        ];
        let (router, docs) = topup::api::router(state);
        let api = Api::of(router);
        let now = Utc::now().timestamp();
        let pause_body = serde_json::to_vec(
            &json!({"owner":"deploy-scoped", "reason":"upgrade", "duration_seconds":900}),
        )?;
        let pause = || {
            signed_request(
                Method::POST,
                "/v1/admin/instance/pause",
                pause_body.clone(),
                "maintenance/v1",
                &maintenance,
                now,
            )
        };
        api.send(pause()).await?.expect(StatusCode::OK)?;
        // Authentication replay protection is shared with the full admin key.
        api.send(pause()).await?.expect(StatusCode::UNAUTHORIZED)?;
        // Renaming the maintenance key to the admin key id cannot elevate authority.
        let renamed = signed_request(
            Method::GET,
            "/v1/admin/reports/daily",
            vec![],
            ADMIN_KID,
            &maintenance,
            now,
        );
        api.send(renamed).await?.expect(StatusCode::UNAUTHORIZED)?;
        let mut denied = 0;
        for (template, methods) in docs.admin["paths"].as_object().context("admin paths")? {
            let path = template
                .split('/')
                .map(|segment| {
                    if segment.starts_with('{') {
                        "test"
                    } else {
                        segment
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            for method in methods.as_object().context("path methods")?.keys() {
                let Ok(method) = Method::from_bytes(method.to_uppercase().as_bytes()) else {
                    continue;
                };
                if method == Method::POST
                    && matches!(
                        template.as_str(),
                        "/v1/admin/instance/pause" | "/v1/admin/instance/resume"
                    )
                {
                    continue;
                }
                let response = api
                    .send(signed_request(
                        method,
                        &path,
                        vec![],
                        "maintenance/v1",
                        &maintenance,
                        now,
                    ))
                    .await?
                    .expect(StatusCode::FORBIDDEN)?
                    .body;
                let body = response;
                ensure!(body["error"]["code"] == "permission_denied");
                denied += 1;
                let count: i64 = sql::value(
                    pool,
                    "SELECT count(*) FROM audit WHERE actor_id = 'maintenance/v1' AND action = \
                    'permission_denied'",
                )
                .await?;
                ensure!(count == denied, "every refused route must be audited");
            }
        }
        ensure!(denied >= 29, "must exercise the entire admin surface");
        // A rotated maintenance key can clear the deployment's lease.
        api.send(signed_request(
            Method::POST,
            "/v1/admin/instance/resume",
            serde_json::to_vec(&json!({"owner":"deploy-scoped", "reason":"healthy"}))?,
            "maintenance/v2",
            &rotated,
            now,
        ))
        .await?
        .expect(StatusCode::OK)?;
        let actors: Vec<String> = sqlx::query_scalar(
            "SELECT actor_id FROM audit WHERE subject = 'instance' ORDER BY created_at, id",
        )
        .fetch_all(pool)
        .await?;
        ensure!(
            actors.contains(&"maintenance/v1".to_owned())
                && actors.contains(&"maintenance/v2".to_owned())
        );
        // Full operator authority remains valid, including inspection and mutations.
        for path in ["/v1/admin/instance/pause", "/v1/admin/reports/daily"] {
            api.admin_get(path).await?.expect(StatusCode::OK)?;
        }
        for path in ["/v1/admin/instance/pause", "/v1/admin/instance/resume"] {
            api.send(signed_request(
                Method::POST,
                path,
                pause_body.clone(),
                ADMIN_KID,
                &admin,
                now,
            ))
            .await?
            .expect(StatusCode::OK)?;
        }
        // Tampering, stale signatures and foreign origins still fail authentication.
        let mut tampered = signed_request(
            Method::POST,
            "/v1/admin/instance/pause",
            pause_body.clone(),
            "maintenance/v1",
            &maintenance,
            now,
        );
        *tampered.body_mut() = Body::from("{}");
        api.send(tampered).await?.expect(StatusCode::UNAUTHORIZED)?;
        api.send(signed_request(
            Method::POST,
            "/v1/admin/instance/pause",
            pause_body.clone(),
            "maintenance/v1",
            &maintenance,
            now - 301,
        ))
        .await?
        .expect(StatusCode::UNAUTHORIZED)?;
        let foreign = signed_request_with_options(
            Method::POST,
            "/v1/admin/instance/pause",
            pause_body,
            "maintenance/v1",
            &maintenance,
            now,
            &SignatureOptions {
                origin: "https://foreign.example".to_owned(),
                origin_form: true,
                ..SignatureOptions::default()
            },
        );
        api.send(foreign).await?.expect(StatusCode::UNAUTHORIZED)?;
        Ok(())
    })
    .await
}

/// The admin API keeps RFC 9421 request signatures (design D7).
#[tokio::test]
async fn admin_signature_verification_vectors() -> Result<()> {
    support::with_database(async |database| {
        let admin_key = api::admin_key();
        let api = service(&database.app_pool);
        let path = "/v1/admin/reports/daily";
        let now = Utc::now().timestamp();
        // Each case signs its own body, so no two share a signature.
        let send = async |case: &str, path: &str, created: i64, options: SignatureOptions| {
            let body = json!({"external_id": case}).to_string().into_bytes();
            api.send(signed_request_with_options(
                Method::GET,
                path,
                body,
                ADMIN_KID,
                &admin_key,
                created,
                &options,
            ))
            .await
        };
        let parameters = |parameters: Vec<SignatureParameter>| SignatureOptions {
            parameters,
            ..SignatureOptions::default()
        };
        let algorithm = |name: &str| SignatureParameter::Algorithm(name.to_owned());

        for (case, options) in [
            (
                "without an algorithm",
                parameters(vec![SignatureParameter::Created, SignatureParameter::KeyId]),
            ),
            (
                "with an idempotency key",
                SignatureOptions {
                    idempotency_key: Some("\"deposit:test\"".to_owned()),
                    ..SignatureOptions::default()
                },
            ),
            ("with the default parameters", SignatureOptions::default()),
            (
                "with reordered parameters",
                parameters(vec![
                    algorithm("ed25519"),
                    SignatureParameter::KeyId,
                    SignatureParameter::Created,
                ]),
            ),
            (
                "with another label",
                SignatureOptions {
                    label: "checkout".to_owned(),
                    ..SignatureOptions::default()
                },
            ),
        ] {
            send(case, path, now, options).await?.ok().context(case)?;
        }
        let origin_form = SignatureOptions {
            origin_form: true,
            ..SignatureOptions::default()
        };
        let query = format!("{path}?failing_for_hours=48");
        send("origin form with a query", &query, now, origin_form)
            .await?
            .ok()?;

        let wrong_algorithm = parameters(vec![
            SignatureParameter::Created,
            SignatureParameter::KeyId,
            algorithm("rsa-pss-sha512"),
        ]);
        let six_minutes = Duration::minutes(6).num_seconds();
        for (case, created, options) in [
            ("another algorithm", now, wrong_algorithm),
            (
                "signed in the future",
                now + six_minutes,
                SignatureOptions::default(),
            ),
            (
                "signed too long ago",
                now - six_minutes,
                SignatureOptions::default(),
            ),
        ] {
            send(case, path, created, options)
                .await?
                .expect(StatusCode::UNAUTHORIZED)
                .context(case)?;
        }

        let sign = |body: &str, key: &SigningKey| {
            signed_request(Method::GET, path, body.into(), ADMIN_KID, key, now)
        };
        let wrong_key = sign("wrong key", &SigningKey::from_bytes(&[8; 32]));
        let mut tampered = sign("signed body", &admin_key);
        *tampered.body_mut() = Body::from("tampered body");
        let mut missing_component = sign("missing component", &admin_key);
        missing_component.headers_mut().insert(
            "signature-input",
            format!(
                "sig1=(\"@method\" \
                    \"@target-uri\");created={now};keyid=\"{ADMIN_KID}\";alg=\"ed25519\""
            )
            .parse()?,
        );
        for (case, request) in [
            ("wrong key", wrong_key),
            ("tampered body", tampered),
            ("missing component", missing_component),
        ] {
            api.send(request)
                .await?
                .expect(StatusCode::UNAUTHORIZED)
                .context(case)?;
        }

        api.send(sign("replay", &admin_key)).await?.ok()?;
        api.send(sign("replay", &admin_key))
            .await?
            .refused(StatusCode::UNAUTHORIZED, "signature_replayed")?;
        Ok(())
    })
    .await
}

/// A signature that expires while its body arrives is refused, whether it was accepted before or
/// not: its first use cannot be forgotten in time for a second one.
#[tokio::test]
async fn a_signature_that_expires_while_its_body_arrives_is_refused() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let admin_key = api::admin_key();
        let api = service(pool);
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
            api.send(request)
        };
        api.send(request("{}")).await?.ok()?;
        let (replayed, unseen) = tokio::join!(delayed("{}"), delayed("{ }"));
        for response in [replayed?, unseen?] {
            ensure!(response.status == StatusCode::UNAUTHORIZED);
            ensure!(response.body["error"]["code"] != "signature_replayed");
        }
        let seen = sql::count(pool, "SELECT count(*) FROM seen_signatures").await?;
        ensure!(seen == 1, "{seen}");
        Ok(())
    })
    .await
}

/// A header the signature covers must be sent once, though the signature covers its first value.
#[tokio::test]
async fn a_repeated_idempotency_key_is_refused() -> Result<()> {
    support::with_database(async |database| {
        let admin_key = api::admin_key();
        let api = service(&database.app_pool);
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
        api.send(request).await?.expect(StatusCode::UNAUTHORIZED)?;
        Ok(())
    })
    .await
}

/// Behind the gateway `Host` and `X-Forwarded-*` describe the internal hop; only the configured
/// public origin determines an admin request's `@target-uri`.
#[tokio::test]
async fn admin_target_uri_uses_the_configured_public_origin() -> Result<()> {
    support::with_database(async |database| {
        let admin_key = api::admin_key();
        let api = service(&database.app_pool);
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

        api.send(request("public-origin", TEST_ORIGIN)?)
            .await?
            .expect(StatusCode::OK)?;

        for (external_id, origin) in [
            ("internal-host", "http://topup-internal:8080"),
            ("forwarded-proto", "https://api.test"),
            ("forwarded-host", "https://attacker.example"),
            ("other-port", "http://api.test:8080"),
        ] {
            api.send(request(external_id, origin)?)
                .await?
                .expect(StatusCode::UNAUTHORIZED)?;
        }

        // A signature for one path must not authorize a request to another route.
        let mut tampered = request("tampered-path", TEST_ORIGIN)?;
        *tampered.uri_mut() = "/v1/admin/deposits/dep_00000000000000000000000000000000".parse()?;
        api.send(tampered).await?.expect(StatusCode::UNAUTHORIZED)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn tenant_isolation_and_operator_pauses() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (product, product_key) = seed_product(pool, "phala-cloud").await?;
        let (other, _) = seed_product(pool, "builder").await?;
        let api = service(pool);
        let customer_id = seed_customer(pool, product.id, "account-001").await?.id;

        let other_deposit = seed_other_tenant_deposit(pool, other.id).await?;
        let cross_tenant_path = format!("/v1/deposits/dep_{}", other_deposit.simple());
        api.merchant(&product_key)
            .get(&cross_tenant_path)
            .await?
            .expect(StatusCode::NOT_FOUND)?;

        // Pausing a customer is an operator action.
        let pause_path = format!(
            "/v1/admin/accounts/{}/customers/account-001/pause",
            product.public_id
        );
        let pause_body = json!({"scopes": ["quotes", "settlement"], "livemode": true});
        api.merchant(&product_key)
            .post(&pause_path, &pause_body)
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        let paused = api.admin_post(&pause_path, &pause_body).await?.ok()?;
        ensure!(paused["paused_scopes"] == json!(["quotes", "settlement"]));
        let stored_scopes: Vec<String> = sql::value_for(
            pool,
            "SELECT paused_scopes FROM customers WHERE id = $1",
            customer_id,
        )
        .await?;
        ensure!(stored_scopes == ["quotes", "settlement"]);
        let audit_count: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM audit WHERE subject = $1",
            format!("customer:{customer_id}"),
        )
        .await?;
        ensure!(audit_count == 1);

        // The paused customer gets no quote.
        api.merchant(&product_key)
            .post(
                "/v1/quotes",
                &json!({
                    "client_reference_id": "account-001", "amount": 1000, "currency": "usd",
                    "chain_id": 1, "asset": "pha",
                }),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "paused")?;

        let admin_path = "/v1/admin/routes/phala-cloud-ethereum-pha-usd/pause";
        let admin_body = json!({"scopes": ["refunds"]});
        api.merchant(&product_key)
            .post(admin_path, &admin_body)
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        api.admin_post(admin_path, &admin_body).await?.ok()?;
        // The service sends no transactions, so there is no `flush` scope to pause.
        api.admin_post(admin_path, &json!({"scopes": ["flush"]}))
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let admin_audit_count: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM audit WHERE subject = $1",
            "route:phala-cloud-ethereum-pha-usd",
        )
        .await?;
        ensure!(admin_audit_count == 1);
        Ok(())
    })
    .await
}

/// Every merchant endpoint that names an object answers `404` to another account's key and to
/// the owning account's key in the other mode, exactly as for an object that does not exist, and
/// lists show neither (design D13: the scope comes from the credential, never the request).
#[tokio::test]
async fn every_merchant_endpoint_is_404_across_accounts_and_modes() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (owner, owner_key) = seed_product(pool, "owner").await?;
        let (_, other_key) = seed_product(pool, "other").await?;
        // The owner's own key of the other mode.
        let owner_test_key = seed::create_api_key(pool, owner.id, false).await?;
        let owner_key_id: Uuid = sql::value_for(
            pool,
            "SELECT id FROM api_keys WHERE account_id = $1 AND livemode ORDER BY \
                created_at LIMIT 1",
            owner.id,
        )
        .await?;
        let customer = seed_customer(pool, owner.id, "owned-customer").await?;
        let address = seed::insert_address(
            pool,
            &NewAddress {
                address: Address::repeat_byte(0x62),
                ..NewAddress::of(customer.id, 0x61)
            },
        )
        .await?;
        let tx_hash = B256::repeat_byte(0x63);
        seed::insert_deposit(
            pool,
            &NewDeposit {
                tx_hash,
                block_number: 5,
                asset_contract: Address::repeat_byte(0x65),
                state: DepositState::Rejected,
                reason: Some(topup_core::deposit::RejectReason::OutOfBounds),
                next_attempt_at: Utc::now() + Duration::hours(1),
                ..seed::new_deposit(address.id, 1)
            },
        )
        .await?;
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

        let quote = topup::ids::format(
            topup::ids::QUOTE,
            address.quote_id.context("quote address")?,
        );
        let deposit = topup::ids::format(topup::ids::DEPOSIT, deposit);
        let refund = topup::ids::format(topup::ids::REFUND, refund);
        let unpaid_refund = topup::ids::format(topup::ids::REFUND, unpaid_refund);
        let api_key = topup::ids::format(topup::ids::API_KEY, owner_key_id);
        let refund_body = json!({
            "deposit": deposit,
            "destination_address": format!("{:#x}", Address::repeat_byte(0x68)),
            "amount_atomic": "10",
        });
        let metadata_body = json!({ "metadata": { "owner": "yes" } });
        let object_requests = [
            (Method::GET, format!("/v1/quotes/{quote}"), Value::Null),
            (
                Method::GET,
                format!("/v1/quotes/{quote}?expand[]=deposit"),
                Value::Null,
            ),
            (
                Method::POST,
                format!("/v1/quotes/{quote}/cancel"),
                Value::Null,
            ),
            (Method::GET, format!("/v1/deposits/{deposit}"), Value::Null),
            (
                Method::GET,
                format!("/v1/deposits/{deposit}?expand[]=quote"),
                Value::Null,
            ),
            (Method::GET, format!("/v1/refunds/{refund}"), Value::Null),
            (
                Method::GET,
                format!("/v1/refunds/{refund}?expand[]=deposit"),
                Value::Null,
            ),
            (
                Method::POST,
                format!("/v1/refunds/{refund}/mark_paid"),
                json!({"transaction_hash": format!("{:#x}", B256::repeat_byte(0x69))}),
            ),
            (
                Method::POST,
                format!("/v1/refunds/{unpaid_refund}/cancel"),
                Value::Null,
            ),
            (Method::POST, "/v1/refunds".to_owned(), refund_body),
            (Method::GET, format!("/v1/api_keys/{api_key}"), Value::Null),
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
                json!({"expires_in": 60}),
            ),
            (
                Method::DELETE,
                format!("/v1/api_keys/{api_key}"),
                Value::Null,
            ),
        ];
        let lists = [
            "/v1/deposits".to_owned(),
            "/v1/deposits?client_reference_id=owned-customer".to_owned(),
        ];
        let api = service(pool);

        // The owner reaches every one of its objects; its refund request succeeds.
        let owner = api.merchant(&owner_key);
        for (method, path, body) in &object_requests {
            owner.call(method.clone(), path, body).await?.ok()?;
        }
        for path in &lists {
            let list = owner.get(path).await?.ok()?;
            ensure!(
                list["data"].as_array().map(Vec::len) == Some(1),
                "{path}: {list}"
            );
        }

        // Another account, and the owner's own key of the other mode, see nothing.
        for (who, key) in [
            ("other account", &other_key),
            ("other mode", &owner_test_key),
        ] {
            let stranger = api.merchant(key);
            for (method, path, body) in object_requests.iter().chain(&key_mutations) {
                stranger
                    .call(method.clone(), path, body)
                    .await?
                    .refused(StatusCode::NOT_FOUND, "resource_missing")
                    .context(who)?;
            }
            for path in &lists {
                let list = stranger.get(path).await?.ok()?;
                ensure!(list["data"] == json!([]), "{who} {path}: {list}");
            }
            // A cursor naming a foreign deposit fails exactly like one naming no deposit.
            let after = async |deposit: &str| {
                stranger
                    .get(&format!("/v1/deposits?starting_after={deposit}"))
                    .await
            };
            let foreign = after(&deposit).await?;
            let unknown = topup::ids::format(topup::ids::DEPOSIT, Uuid::new_v4());
            let missing = after(&unknown).await?;
            ensure!(
                foreign.status == missing.status && foreign.body == missing.body,
                "{who}: {foreign:?}"
            );
        }
        // Nothing was written for the other tenants: the owner's objects are untouched.
        ensure!(
            sql::count(pool, "SELECT count(*) FROM refunds").await? == 3,
            "only the owner's own request created a refund"
        );
        Ok(())
    })
    .await
}

/// An instance restored from backup serves reads only, and its `/healthz` carries the boot-time
/// restore-check report (`deploy/RESTORE.md`).
#[tokio::test]
async fn read_only_router_refuses_writes_and_reports_the_restore_check() -> Result<()> {
    let report = std::env::temp_dir().join(format!(
        "topup-api-restore-check-{}.json",
        std::process::id()
    ));
    let result = support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = Api::of(topup::api::read_only_router(
            app_state(pool),
            Some(report.clone()),
        ));
        let healthz = || -> Result<_> {
            Ok(axum::http::Request::builder()
                .uri("/healthz")
                .body(Body::empty())?)
        };

        let response = api.send(healthz()?).await?.expect(StatusCode::OK)?;
        let body = response.body;
        ensure!(
            body == json!({"mode": "read-only", "restore_check": null}),
            "{body}"
        );

        std::fs::write(&report, r#"{"status":"ok","rpo_basis":"unanchored"}"#)?;
        let response = api.send(healthz()?).await?;
        let body = response.body;
        ensure!(body["restore_check"]["status"] == "ok", "{body}");

        let response = api
            .admin_post(
                "/v1/admin/accounts",
                &json!({
                    "name": "Phala Cloud",
                    "contact": {"name": "Ops", "email": "ops@product.test"},
                    "due_diligence": {"reference": "DD-1", "reviewed_at": "2026-09-28",
                                      "reviewed_by": "operator"},
                    "reason": "onboarding",
                }),
            )
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        ensure!(response.headers.contains_key("retry-after"));
        let body = response.body;
        ensure!(body["error"]["code"] == "service_restoring", "{body}");
        ensure!(sql::count(pool, "SELECT count(*) FROM accounts").await? == 0);
        Ok(())
    })
    .await;
    let _ = std::fs::remove_file(&report);
    result
}

#[tokio::test]
async fn frozen_chain_refuses_quotes() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (product, product_key) = seed_product(pool, "phala-cloud").await?;
        seed_customer(pool, product.id, "frozen-account").await?;
        sql::execute(
            pool,
            r#"
            INSERT INTO reconciliation_blocks (block_key, scope, chain_id, check_name, reason)
            VALUES ('chain:1', 'chain', 1, 'address_derivation', 'test freeze')
            "#,
        )
        .await?;

        let api = service(pool);
        let lock_body = json!({
            "client_reference_id": "frozen-account", "amount": 1000, "currency": "usd",
            "chain_id": 1, "asset": "pha",
        });
        api.merchant(&product_key)
            .post("/v1/quotes", &lock_body)
            .await?
            .refused(StatusCode::BAD_REQUEST, "chain_frozen")?;
        // A refused creation leaves no lock or lock address behind.
        let leftovers: i64 = sql::value(
            pool,
            "SELECT (SELECT count(*) FROM quotes) + (SELECT count(*) FROM addresses)",
        )
        .await?;
        ensure!(leftovers == 0);
        Ok(())
    })
    .await
}

/// `POST /v1/admin/reconciliation_blocks/{block_key}/lift` is admin-signed, needs a reason,
/// audits the lift with the block it removed, and answers a repeat with the first lift.
#[tokio::test]
async fn admin_metrics_serve_rpc_call_counters_to_the_admin_only() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (_, product_key) = seed_product(pool, "phala-cloud").await?;
        let api = service(pool);
        let path = "/v1/admin/metrics";
        topup::observability::metrics::render_chain_reads(
            pool,
            &topup::routes::RouteSet::default(),
        )
        .await?;

        api.merchant(&product_key)
            .get(path)
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;

        let response = api.admin_get(path).await?.expect(StatusCode::OK)?;
        ensure!(
            response
                .header("content-type")
                .is_some_and(|value| value.starts_with("text/plain; version=0.0.4"))
        );
        let text = response.body.as_str().context("metrics text")?;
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
    })
    .await
}

#[tokio::test]
async fn attestation_binds_the_callers_account_keys_and_needs_a_key() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let seed = [1; 32];
        let api = Api::new(AppState {
            attestor: Arc::new(TestAttestor(seed)),
            ..app_state(pool)
        });
        let (owner, live_key) = seed_product(pool, "attested").await?;
        let test_key = seed::create_api_key(pool, owner.id, false).await?;
        let (other, other_key) = seed_product(pool, "other").await?;
        let nonce = Uuid::new_v4();
        let path = format!("/v1/attestation?nonce={}", nonce.simple());
        let attest = async |key: String| api.merchant(&key).get(&path).await?.ok();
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
            let expected = report_data(nonce.as_bytes(), &account.public_id, livemode, &keys)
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
        api.send(
            axum::http::Request::builder()
                .uri(&path)
                .body(Body::empty())?,
        )
        .await?
        .expect(StatusCode::UNAUTHORIZED)?;
        api.merchant("ppay_sk_live_0000000000000000000000000000000000000000000")
            .get(&path)
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;

        // A roll of the live key signs with both until the old one expires; test mode is apart.
        let roll = |expires_in: u32| {
            let api = api.clone();
            let live_key = live_key.clone();
            async move {
                api.merchant(&live_key)
                    .post(
                        "/v1/account/webhook_keys/roll",
                        &json!({ "expires_in": expires_in }),
                    )
                    .await
            }
        };
        let too_long = roll(604_801).await?;
        ensure!(too_long.status == StatusCode::BAD_REQUEST);
        // A live roll keeps the old key for at least the 48-hour treasury time-lock.
        for too_short in [0, 3600, 172_799] {
            let refused = roll(too_short).await?;
            ensure!(refused.status == StatusCode::BAD_REQUEST, "{too_short}");
            ensure!(refused.body["error"]["param"] == "expires_in");
        }
        let rolled = roll(172_800).await?;
        ensure!(rolled.status == StatusCode::OK);
        let account = rolled.body;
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
        let announced: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM events WHERE account_id = $1 AND livemode \
             AND type = 'account.updated'",
            owner.id,
        )
        .await?;
        ensure!(announced == 1, "{announced}");
        let audited: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM audit WHERE account_id = $1 AND action = 'webhook_key.roll'",
            owner.id,
        )
        .await?;
        ensure!(audited == 1);

        // Rolling again keeps the previous keys no longer than the new overlap.
        roll(172_800).await?.expect(StatusCode::OK)?;
        check(&attest(live_key.clone()).await?, &owner, true, &[3, 2, 1])?;
        // Test mode may drop the previous key at once.
        api.merchant(&test_key)
            .post("/v1/account/webhook_keys/roll", &json!({ "expires_in": 0 }))
            .await?
            .ok()?;
        check(&attest(test_key.clone()).await?, &owner, false, &[2])?;

        // A live key attests only while the operator keeps live mode enabled (design D12).
        sql::execute_for(
            pool,
            "UPDATE accounts SET charges_enabled = false WHERE id = $1",
            owner.id,
        )
        .await?;
        api.merchant(&live_key)
            .get(&path)
            .await?
            .refused(StatusCode::FORBIDDEN, "testmode_charges_only")?;
        check(&attest(test_key).await?, &owner, false, &[2])?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn openapi_snapshot() -> Result<()> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused:unused@127.0.0.1/unused")?;
    let state = app_state(&pool);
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
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused:unused@127.0.0.1/unused")?;
    let api = service(&pool);
    for (method, path) in [
        (Method::GET, "/v1/no_such_resource"),
        (Method::DELETE, "/v1/config"),
    ] {
        let response = api
            .send(
                axum::http::Request::builder()
                    .method(method.clone())
                    .uri(path)
                    .body(Body::empty())?,
            )
            .await?
            .expect(StatusCode::NOT_FOUND)?
            .body;
        let body = response;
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

fn service(pool: &sqlx::PgPool) -> Api {
    Api::new(app_state(pool))
}

fn app_state(pool: &sqlx::PgPool) -> AppState {
    AppState {
        screening: Arc::new(CLEAR),
        ..api::state(pool, api::route_set(vec![routes::pha()]))
    }
}

/// Attestor deriving every key as `SHA-256(seed ‖ domain)`, with an empty quote.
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
        &NewAccount::named(name).with_webhook("https://product.test/webhooks"),
    )
    .await?;
    let key = seed::create_api_key(pool, account.id, true).await?;
    seed::set_treasury(pool, account.id, true, 1, seed::FIXTURE_TREASURY).await?;
    let route = routes::pha();
    seed::accept_routes(pool, account.id, true, &[&route]).await?;
    Ok((account, key))
}

async fn seed_customer(
    pool: &sqlx::PgPool,
    account_id: Uuid,
    client_reference_id: &str,
) -> Result<topup::db::Customer> {
    Ok(seed::customer(pool, account_id, true, client_reference_id).await?)
}

/// A live deposit of a new customer of `account_id`.
async fn seed_other_tenant_deposit(pool: &sqlx::PgPool, account_id: Uuid) -> Result<Uuid> {
    let customer = seed_customer(pool, account_id, "other-account").await?;
    let address = seed::insert_address(
        pool,
        &NewAddress {
            route: "other-route".to_owned(),
            salt: B256::from_str(
                "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )?,
            address: Address::from_str("0x1111111111111111111111111111111111111111")?,
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;
    let tx_hash =
        B256::from_str("0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")?;
    topup::db::insert_deposit(
        pool,
        &NewDeposit {
            tx_hash,
            block_number: 1,
            block_hash: B256::from_str(
                "0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
            )?,
            route: Some("other-route".to_owned()),
            asset_contract: Address::from_str("0x2222222222222222222222222222222222222222")?,
            from_address: Address::from_str("0x3333333333333333333333333333333333333333")?,
            amount_atomic: atomic(100),
            ..seed::new_deposit(address.id, 1)
        },
    )
    .await?;
    Ok(deposit_id(1, tx_hash, 0))
}

/// Cache protection encloses router errors and the boot-time read-only gate, even before auth.
#[tokio::test]
async fn tenant_http_errors_and_read_only_rejections_are_not_stored() -> Result<()> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://unused:unused@127.0.0.1/unused")?;
    let state = app_state(&pool);
    for api in [
        Api::new(state.clone()),
        Api::of(topup::api::read_only_router(state, None)),
    ] {
        for (method, path) in [
            (Method::GET, "/v1/no_such_resource"),
            (Method::DELETE, "/v1/config"),
            (Method::GET, "/v1/quotes/qt_invalid?client_secret=invalid"),
            (Method::POST, "/v1/api_keys"),
        ] {
            let response = api
                .send(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(path)
                        .body(Body::empty())?,
                )
                .await?;
            ensure!(response.status.is_client_error() || response.status.is_server_error());
            ensure!(response.headers["cache-control"] == "no-store", "{path}");
        }
        let document = api
            .public_get("/openapi.json")
            .await?
            .expect(StatusCode::OK)?;
        ensure!(!document.headers.contains_key("cache-control"));
        let credentialed = api
            .send(
                axum::http::Request::get("/unknown")
                    .header("Authorization", "Bearer invalid")
                    .body(Body::empty())?,
            )
            .await?;
        ensure!(credentialed.headers["cache-control"] == "no-store");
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

    support::with_database(async |database| {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&database.app_url)
            .await?;
        let held = pool.acquire().await?;
        let admin_key = api::admin_key();
        let (router, docs) = topup::api::router(app_state(&pool));
        let api = Api::of(router);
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
            let mut future = Box::pin(api.send(request));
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
        let response = tokio::time::timeout(Duration::from_secs(2), api.send(request)).await??;
        // Release every permit and connection before assertions so failures leave no work behind.
        drop(pending);
        drop(held);
        pool.close().await;
        ensure!(response.status == StatusCode::SERVICE_UNAVAILABLE);
        ensure!(response.headers["content-type"] == "application/json");
        ensure!(response.headers["retry-after"] == "1");
        ensure!(response.headers["cache-control"] == "no-store");
        let request_id = response.headers["request-id"].to_str()?;
        ensure!(request_id.starts_with("req_") && request_id.len() == 36);
        let body = response.body;
        ensure!(body["error"]["type"] == "api_error" && body["error"]["code"] == "unavailable");
        let documented = &docs.merchant["paths"]["/v1/account"]["get"]["responses"]["503"];
        ensure!(
            documented["content"]["application/json"]["schema"]["$ref"]
                == "#/components/schemas/ErrorResponse"
        );
        ensure!(documented["headers"]["Retry-After"]["required"] == false);
        Ok(())
    })
    .await
}

/// Admission leases drain writes, boot health reopens the new process, and expiry needs no worker.
#[tokio::test]
async fn instance_maintenance_admission_and_expiry() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let key = api::admin_key();
        let api = service(pool);
        let now = Utc::now().timestamp();
        let account = seed::create_account(pool, &NewAccount::named("maintenance-test")).await?;
        let merchant_key = seed::create_api_key(pool, account.id, false).await?;
        seed::set_account_paused_scopes(pool, account.id, &["quotes".to_owned()]).await?;
        let pause = async |owner: &str, seconds: i64| {
            api.admin_post(
                "/v1/admin/instance/pause",
                &json!({"owner": owner, "duration_seconds": seconds, "reason": "test upgrade"}),
            )
            .await
        };
        pause("deploy-1", 901)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        pause("deploy-1", 900).await?.expect(StatusCode::OK)?;
        // Another owner cannot replace the lease.
        pause("deploy-2", 900)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        for path in ["/v1/quotes", "/v1/deposit_addresses"] {
            let request = axum::http::Request::post(path)
                .header("Authorization", format!("Bearer {merchant_key}"))
                .header("Idempotency-Key", "upgrade-test")
                .body(Body::empty())?;
            let response = api
                .send(request)
                .await?
                .expect(StatusCode::SERVICE_UNAVAILABLE)?;
            ensure!(response.headers["retry-after"] == "5");
            ensure!(!response.headers.contains_key("idempotent-replayed"));
            let body = response.body;
            ensure!(body["error"]["code"] == "service_maintenance");
        }
        let claims: i64 = sql::value(
            pool,
            "SELECT count(*) FROM idempotency_keys WHERE key = 'upgrade-test'",
        )
        .await?;
        ensure!(
            claims == 0,
            "maintenance never claims or saves the idempotency key"
        );
        // Admin business mutations are paused too.
        api.send(signed_request(
            Method::POST,
            "/v1/admin/accounts",
            b"{}".to_vec(),
            ADMIN_KID,
            &key,
            now,
        ))
        .await?
        .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        // Merchant reads continue.
        api.send(
            axum::http::Request::get("/v1/account")
                .header("Authorization", format!("Bearer {merchant_key}"))
                .body(Body::empty())?,
        )
        .await?
        .expect(StatusCode::OK)?;
        // Reads continue during maintenance.
        api.admin_get("/v1/admin/reports/daily")
            .await?
            .expect(StatusCode::OK)?;
        // Health is independent of admission.
        api.public_get("/healthz").await?.expect(StatusCode::OK)?;
        // Stale cleanup cannot lift the lease.
        api.admin_post(
            "/v1/admin/instance/resume",
            &json!({"owner":"deploy-2", "reason":"stale cleanup"}),
        )
        .await?
        .expect(StatusCode::BAD_REQUEST)?;
        api.admin_post(
            "/v1/admin/instance/resume",
            &json!({"owner":"deploy-1", "reason":"healthy"}),
        )
        .await?
        .expect(StatusCode::OK)?;
        // Normal admission resumes.
        api.send(
            axum::http::Request::post("/v1/quotes")
                .header("Authorization", format!("Bearer {merchant_key}"))
                .header("Idempotency-Key", "upgrade-test")
                .header("Content-Type", "application/json")
                .body(Body::from("{}"))?,
        )
        .await?
        .expect(StatusCode::BAD_REQUEST)?;
        pause("deploy-3", 1).await?.expect(StatusCode::OK)?;
        // The process deadline expires without a deployment runner or expiry worker.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        // Deadline auto-clears admission.
        api.send(
            axum::http::Request::post("/v1/quotes")
                .header("Authorization", format!("Bearer {merchant_key}"))
                .header("Idempotency-Key", "upgrade-test")
                .header("Content-Type", "application/json")
                .body(Body::from("{}"))?,
        )
        .await?
        .expect(StatusCode::BAD_REQUEST)?;
        let response = api.admin_get("/v1/admin/instance/pause").await?;
        let body = response.body;
        ensure!(body["paused_scopes"] == json!([]));
        // A replacement process gates writes until its own health passes. No schema migration
        // or persisted maintenance lease can block an older rollback image's startup.
        let restarted = Api::of(topup::api::booting_router(app_state(pool)).0);
        let write = || {
            axum::http::Request::post("/v1/quotes")
                .header("Authorization", format!("Bearer {merchant_key}"))
                .header("Content-Type", "application/json")
                .body(Body::from("{}"))
        };
        // Boot waits for health.
        restarted
            .send(write()?)
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        restarted
            .public_get("/healthz")
            .await?
            .expect(StatusCode::OK)?;
        // Healthy boot auto-clears maintenance.
        restarted
            .send(write()?)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let count: i64 = sql::value(
            &database.owner_pool,
            "SELECT count(*) FROM audit WHERE subject = 'instance'",
        )
        .await?;
        ensure!(
            count == 3,
            "only accepted pause/resume mutations are audited"
        );
        let business_scopes: Vec<String> = sql::value_for(
            pool,
            "SELECT paused_scopes FROM accounts WHERE id = $1",
            account.id,
        )
        .await?;
        ensure!(
            business_scopes == vec!["quotes"],
            "upgrade never clears business incident pauses"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn manual_sanctions_require_admin_signature_and_are_audited_atomically() -> Result<()> {
    support::with_database(async |db| {
        let pool = &db.app_pool;
        let state = app_state(pool);
        let notify = state.sanctions_rescreen.clone();
        let api = Api::new(state);
        let address = alloy_primitives::Address::repeat_byte(0x11);
        let body = json!({
            "address": format!("{address:#x}"),
            "reason": "reviewed fixture",
            "source_ref": "UK:test",
        });
        let path = "/v1/admin/sanctions/manual/add";
        let unauthorized = api
            .send(
                axum::http::Request::post(path)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))?,
            )
            .await?;
        ensure!(unauthorized.status == StatusCode::UNAUTHORIZED);
        ensure!(sql::count(pool, "SELECT count(*) FROM sanctions_manual_entries").await? == 0);
        api.admin_post("/v1/admin/sanctions/manual/remove", &body)
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM audit WHERE \
            action='sanctions.manual_removed'"
            )
            .await?
                == 0
        );
        api.public_get("/v1/admin/sanctions/manual")
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        for (path, active, reason) in [
            (path, true, "initial designation"),
            (
                "/v1/admin/sanctions/manual/remove",
                false,
                "designation withdrawn",
            ),
            (path, true, "designation reinstated"),
        ] {
            // Distinct audited actions need distinct signatures; an exact replay is refused.
            let body = json!({
                "address": format!("{address:#x}"),
                "reason": reason,
                "source_ref": "UK:test",
            });
            let response = api.admin_post(path, &body).await?;
            ensure!(response.status == StatusCode::OK);
            let entry_active: bool = sql::value_for(
                pool,
                "SELECT removed_at IS NULL FROM sanctions_manual_entries \
                WHERE evm_address=$1",
                address.as_slice(),
            )
            .await?;
            ensure!(entry_active == active);
            tokio::time::timeout(std::time::Duration::from_secs(1), notify.notified()).await?;
            if !active {
                let repeated = json!({
                    "address": format!("{address:#x}"),
                    "reason": "already removed",
                    "source_ref": "UK:test",
                });
                api.admin_post(path, &repeated)
                    .await?
                    .expect(StatusCode::NOT_FOUND)?;
            }
        }
        let response = api
            .admin_get("/v1/admin/sanctions/manual")
            .await?
            .expect(StatusCode::OK)?;
        let listed = response.body;
        ensure!(listed["entries"].as_array().context("manual list")?.len() == 1);
        ensure!(listed["entries"][0]["address"] == format!("{address:#x}"));
        ensure!(listed["entries"][0]["reason"] == "designation reinstated");
        ensure!(listed["entries"][0]["source_ref"] == "UK:test");
        let report = api
            .admin_get("/v1/admin/reports/daily")
            .await?
            .expect(StatusCode::OK)?;
        let report = report.body;
        ensure!(report["sanctions_manual_entries"] == 1);
        let unprefixed =
            json!({"address":"11".repeat(20),"reason":"fixture","source_ref":"UK:test"});
        let response = api.admin_post(path, &unprefixed).await?;
        ensure!(response.status == StatusCode::BAD_REQUEST);
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM audit WHERE action IN \
            ('sanctions.manual_added','sanctions.manual_removed') AND \
            actor_type='admin'"
            )
            .await?
                == 3
        );
        let malformed = json!({"address":"0xinvalid","reason":"fixture","source_ref":"UK:test"});
        let response = api.admin_post(path, &malformed).await?;
        ensure!(response.status == StatusCode::BAD_REQUEST);
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM audit WHERE action IN \
            ('sanctions.manual_added','sanctions.manual_removed')"
            )
            .await?
                == 3
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn alerts_admin_actions_are_audited_and_authentication_is_required() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let maintenance = SigningKey::from_bytes(&[72; 32]);
        let mut state = app_state(pool);
        state.maintenance_keys.push(
            VerificationKey::from_base64(
                "maintenance/test".to_owned(),
                &public_key_base64(&maintenance),
            )
            .map_err(anyhow::Error::msg)?,
        );
        let api = Api::new(state);
        let id = Uuid::new_v4();
        let public_id = topup::ids::format(topup::ids::ALERT, id);
        sql::execute_for(
            pool,
            "INSERT INTO alerts(id,name,grouping_key,severity,tags,runbook,first_seen_at,\
            last_seen_at) VALUES($1,'TopupApiManagementTest','{}','warning','{}',\
            'https://example.invalid/runbook',now(),now())",
            id,
        )
        .await?;
        let path = format!("/v1/admin/alerts/{public_id}");
        for (method, endpoint) in [
            (Method::GET, "/v1/admin/alerts".to_owned()),
            (Method::GET, path.clone()),
            (Method::POST, format!("{path}/acknowledge")),
            (Method::POST, format!("{path}/silence")),
            (Method::POST, format!("{path}/unsilence")),
            (Method::POST, format!("{path}/resolve")),
        ] {
            api.merchant("not-an-admin-key")
                .call(method.clone(), &endpoint, &Value::Null)
                .await?
                .expect(StatusCode::UNAUTHORIZED)?;
            api.send(signed_request(
                method,
                &endpoint,
                vec![],
                "maintenance/test",
                &maintenance,
                Utc::now().timestamp(),
            ))
            .await?
            .expect(StatusCode::FORBIDDEN)?;
        }
        let response = api.admin_get(&path).await?.expect(StatusCode::OK)?;
        ensure!(response.body["id"] == public_id);
        let mut acknowledged = Value::Null;
        for _ in 0..2 {
            let body = api
                .admin_post(&format!("{path}/acknowledge"), &Value::Null)
                .await?
                .ok()?;
            ensure!(body["acknowledged_by"] == format!("admin:{ADMIN_KID}"));
            if !acknowledged.is_null() {
                ensure!(body["acknowledged_at"] == acknowledged);
            }
            acknowledged = body["acknowledged_at"].clone();
        }
        let until = (Utc::now() + Duration::hours(1)).timestamp();
        for invalid in [
            Utc::now().timestamp() - 1,
            (Utc::now() + Duration::days(8)).timestamp(),
            i64::MAX,
        ] {
            api.admin_post(&format!("{path}/silence"), &json!({"until":invalid}))
                .await?
                .expect(StatusCode::BAD_REQUEST)?;
        }
        let response = api
            .admin_post(&format!("{path}/silence"), &json!({"until":until}))
            .await?
            .expect(StatusCode::OK)?;
        ensure!(response.body["silenced_until"] == until);
        let visible = api.admin_get("/v1/admin/alerts").await?.body;
        ensure!(
            visible["data"].as_array().context("alert list")?.len() == 1,
            "acknowledged/silenced alerts remain listed"
        );
        let response = api
            .admin_post(&format!("{path}/unsilence"), &Value::Null)
            .await?;
        ensure!(response.body["silenced_until"].is_null());
        let response = api
            .admin_post(&format!("{path}/resolve"), &Value::Null)
            .await?;
        ensure!(response.body["resolved_at"].is_i64());
        api.admin_post(&format!("{path}/silence"), &json!({"until":until}))
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let actions: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT action,actor_type,actor_id FROM audit WHERE subject=$1 ORDER BY \
            created_at,id",
        )
        .bind(&public_id)
        .fetch_all(pool)
        .await?;
        ensure!(actions.len() == 5);
        for (action, actor_type, actor_id) in &actions {
            ensure!(action.starts_with("alert.") && actor_type == "admin" && actor_id == ADMIN_KID);
        }
        for action in [
            "alert.acknowledged",
            "alert.silenced",
            "alert.unsilenced",
            "alert.resolved",
        ] {
            ensure!(actions.iter().any(|(actual, _, _)| actual == action));
        }
        let missing = format!(
            "/v1/admin/alerts/{}",
            topup::ids::format(topup::ids::ALERT, Uuid::new_v4())
        );
        api.admin_get(&missing)
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn alerts_lists_filter_and_page_in_both_directions_newest_first() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let api = service(pool);
        let mut ids = Vec::new();
        for index in 0..5_i64 {
            let id = Uuid::new_v4();
            ids.push(topup::ids::format(topup::ids::ALERT, id));
            sqlx::query(
                "INSERT INTO alerts(id,name,grouping_key,severity,tags,runbook,first_seen_at,\
                last_seen_at,resolved_at) VALUES($1,$2,$3,'warning','{}','runbook',\
                now()-$4::bigint*interval '1 second',now(),CASE WHEN $4::bigint=4 THEN now() \
                END)",
            )
            .bind(id)
            .bind(if index == 4 { "TopupB" } else { "TopupA" })
            .bind(index.to_string())
            .bind(index)
            .execute(pool)
            .await?;
        }
        let list = async |query: &str| api.admin_get(&format!("/v1/admin/alerts{query}")).await;
        let first = list("?limit=2").await?.body;
        ensure!(
            first["has_more"] == true
                && first["data"][0]["id"] == ids[0]
                && first["data"][1]["id"] == ids[1]
        );
        let second = list(&format!("?limit=2&starting_after={}", ids[1]))
            .await?
            .body;
        ensure!(
            second["has_more"] == false
                && second["data"][0]["id"] == ids[2]
                && second["data"][1]["id"] == ids[3]
        );
        let previous = list(&format!("?limit=2&ending_before={}", ids[2]))
            .await?
            .body;
        ensure!(previous["data"] == first["data"]);
        let resolved = list("?state=resolved&name=TopupB").await?.body;
        ensure!(resolved["data"][0]["id"] == ids[4]);
        let all = list("?state=all&limit=100").await?.body;
        ensure!(all["data"].as_array().context("all alerts")?.len() == 5);
        let empty = list("?name=unknown").await?.body;
        ensure!(empty["data"] == json!([]));
        for query in [
            "?state=bad",
            "?limit=0",
            "?limit=101",
            "?starting_after=bad",
            "?unknown=1",
        ] {
            list(query).await?.expect(StatusCode::BAD_REQUEST)?;
        }
        list(&format!(
            "?starting_after={}&ending_before={}",
            ids[0], ids[1]
        ))
        .await?
        .expect(StatusCode::BAD_REQUEST)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ignored_transfer_admin_report_is_authenticated_filtered_and_paginated() -> Result<()> {
    support::with_database(async |d| {
        let pool = &d.app_pool;
        let owner = NewAccount::named("ignored transfer report");
        let (_, customer) = seed::create_account_and_customer(pool, &owner, "ignored").await?;
        let address = seed::insert_address(
            pool,
            &NewAddress {
                route: "phala-cloud-ethereum-pha-usd".into(),
                address: Address::repeat_byte(0x56),
                ..NewAddress::of(customer.id, 0x45)
            },
        )
        .await?;
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        for (index, id) in ids.into_iter().enumerate() {
            sqlx::query(
                "INSERT INTO ignored_transfer_totals (id,chain_id,address_id,token,\
                block_number,block_hash,amount_atomic,event_count,evidence_hash,observed_day,\
                created_at) VALUES ($1,1,$2,$3,$4,$5,123,30,'fixture',CURRENT_DATE,\
                now()+$4*interval '1 second')",
            )
            .bind(id)
            .bind(address.id)
            .bind(format!("{:#x}", Address::repeat_byte(0x82)))
            .bind(i64::try_from(index)?)
            .bind(format!("{:#x}", B256::repeat_byte(u8::try_from(index)?)))
            .execute(pool)
            .await?;
        }
        sqlx::query(
            "INSERT INTO ignored_transfer_samples (total_id,chain_id,address_id,token,\
            observed_day,block_hash,log_index,tx_hash,from_address,amount_atomic,reason) \
            VALUES ($1,1,$2,$3,CURRENT_DATE,$4,7,$5,$6,123,'unsupported_asset')",
        )
        .bind(ids[1])
        .bind(address.id)
        .bind(format!("{:#x}", Address::repeat_byte(0x82)))
        .bind(format!("{:#x}", B256::repeat_byte(1)))
        .bind(format!("{:#x}", B256::repeat_byte(0xab)))
        .bind(format!("{:#x}", Address::repeat_byte(0x44)))
        .execute(pool)
        .await?;
        let api = service(pool);
        let path = format!(
            "/v1/admin/ignored_transfers?limit=1&forwarder={}",
            topup::ids::format(topup::ids::FORWARDER, address.id)
        );
        let unsigned = api.public_get(&path).await?;
        ensure!(unsigned.status == StatusCode::UNAUTHORIZED);
        let response = api.admin_get(&path).await?;
        ensure!(response.status == StatusCode::OK);
        let first = response.body;
        ensure!(first["has_more"] == true && first["data"][0]["event_count"] == 30);
        ensure!(
            first["data"][0]["amount_atomic"] == "123"
                && first["data"][0]["samples"][0]["log_index"] == 7
        );
        let next = format!(
            "{path}&starting_after={}",
            first["data"][0]["id"].as_str().context("aggregate id")?
        );
        let second = api.admin_get(&next).await?.body;
        ensure!(second["has_more"] == false && second["data"][0]["id"] != first["data"][0]["id"]);
        let empty = api
            .admin_get("/v1/admin/ignored_transfers?chain_id=2")
            .await?
            .body;
        ensure!(empty["data"] == json!([]));
        for invalid in [
            "chain_id=0",
            "token=invalid",
            "limit=101",
            "starting_after=bad",
            "unexpected=true",
        ] {
            let path = format!("/v1/admin/ignored_transfers?{invalid}");
            api.admin_get(&path)
                .await?
                .expect(StatusCode::BAD_REQUEST)?;
        }
        Ok(())
    })
    .await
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
    support::with_database(async |db| {
        let pool = &db.app_pool;
        let (_, key) = seed_product(pool, "auth abuse").await?;
        let state = app_state(pool);
        let api = Api::new(state);
        let cached = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
        api.send(auth_request_from(&cached, "192.0.2.1:1")?)
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        // Successful keys refund the provisional failure reservation before the handler.
        for _ in 0..25 {
            api.send(auth_request_from(&key, "192.0.2.2:1")?)
                .await?
                .expect(StatusCode::OK)?;
        }
        // Different well-formed forgeries still share one source's failure budget.
        for _ in 0..20 {
            let forged = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
            api.send(auth_request_from(&forged, "192.0.2.3:1")?)
                .await?
                .expect(StatusCode::UNAUTHORIZED)?;
        }
        let mut lock = db.owner_pool.begin().await?;
        sqlx::query("LOCK TABLE restores IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await?;
        let slots = pool.options().get_max_connections() / 2;
        let mut pending = tokio::task::JoinSet::new();
        for _ in 0..slots {
            let forged = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
            pending.spawn(api.send(auth_request_from(&forged, "192.0.2.4:1")?));
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let waiting: i64 = sql::value(
                    &db.owner_pool,
                    "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND \
                    wait_event_type='Lock' AND query LIKE 'SELECT EXISTS (SELECT 1 FROM restores%'",
                )
                .await?;
                if waiting == i64::from(slots) {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await??;
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            api.send(auth_request_from(&cached, "192.0.2.1:2")?),
        )
        .await??;
        ensure!(
            response.status == StatusCode::UNAUTHORIZED,
            "cached unknown key waited for DB admission"
        );
        let fresh = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
        let mut spoofed = auth_request_from(&fresh, "192.0.2.3:2")?;
        spoofed
            .headers_mut()
            .insert("x-forwarded-for", "192.0.2.99".parse()?);
        spoofed
            .headers_mut()
            .insert("x-real-ip", "192.0.2.99".parse()?);
        let response =
            tokio::time::timeout(std::time::Duration::from_secs(1), api.send(spoofed)).await??;
        ensure!(
            response.status == StatusCode::TOO_MANY_REQUESTS,
            "forwarding headers bypassed the source bucket"
        );
        pending.abort_all();
        while let Some(joined) = pending.join_next().await {
            ensure!(joined.unwrap_err().is_cancelled());
        }
        lock.rollback().await?;
        api.send(auth_request_from(&key, "192.0.2.4:2")?)
            .await?
            .expect(StatusCode::OK)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn committed_key_issuance_invalidates_a_recent_unknown_hash() -> Result<()> {
    support::with_database(async |db| {
        let pool = &db.app_pool;
        let (account, _) = seed_product(pool, "unknown key becoming valid").await?;
        let state = app_state(pool);
        let limits = state.rate_limits.clone();
        let api = Api::new(state);
        let mut transaction = pool.begin().await?;
        let issued = topup::api_keys::create(
            &mut *transaction,
            topup::tenancy::Scope::new(account.id, true),
            "new key",
            &topup::audit::Actor::admin("test"),
            "",
        )
        .await?;
        // The row is still uncommitted, so authentication caches its hash as unknown.
        api.send(auth_request_from(&issued.secret, "192.0.2.1:1")?)
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        transaction.commit().await?;
        api.send(auth_request_from(&issued.secret, "192.0.2.1:1")?)
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        // Same post-commit invalidation used by HTTP create/roll/recovery and account issuance.
        limits.invalidate_api_key(&issued.secret);
        api.send(auth_request_from(&issued.secret, "192.0.2.1:1")?)
            .await?
            .expect(StatusCode::OK)?;
        Ok(())
    })
    .await
}
