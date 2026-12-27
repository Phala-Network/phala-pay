//! The freeze a restore begins and the unfreeze that ends it.

use super::*;

#[tokio::test]
async fn a_new_timeline_freezes_the_service_once() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        // The migration acknowledged the timeline it ran on: no restore.
        ensure!(restore_mode::detect(pool).await?.is_none());
        ensure!(!restore_mode::is_frozen(pool).await?);
        harness.scan_to(40, Utc::now()).await?;
        sql::execute(pool, "INSERT INTO heartbeat DEFAULT VALUES").await?;

        // A promotion out of archive recovery starts a newer timeline than the acknowledged
        // one; emulate it by acknowledging an older one.
        sqlx::query(
            "ALTER TABLE restore_timeline DROP CONSTRAINT restore_timeline_timeline_id_check",
        )
        .execute(&harness.owner)
        .await?;
        sql::execute(
            &harness.owner,
            "UPDATE restore_timeline SET timeline_id = 0",
        )
        .await?;
        let restore = restore_mode::detect(pool)
            .await?
            .context("a newer timeline freezes the service")?;
        ensure!(restore.detected_by == "timeline" && restore.timeline_id >= 1);
        ensure!(restore.restored_cursors.get(&1) == Some(&40));
        ensure!(restore.restore_point.is_some());
        ensure!(restore_mode::is_frozen(pool).await?);
        // The timeline is acknowledged: a restart finds the same freeze, not another.
        ensure!(restore_mode::detect(pool).await? == Some(restore.clone()));
        // restore-check's marker keeps the one freeze too.
        ensure!(harness.restore().await?.id == restore.id);
        ensure!(sql::count(pool, "SELECT count(*) FROM restores").await? == 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn frozen_merchant_requests_answer_service_restoring_and_admin_and_health_work() -> Result<()>
{
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let body = json!({"name": "ci"});
        ensure!(harness.merchant.post("/v1/api_keys", &body).await?.status == StatusCode::OK);
        harness.restore().await?;

        for (method, path, body) in [
            (Method::POST, "/v1/api_keys", json!({"name": "ci"})),
            (
                Method::POST,
                "/v1/deposit_addresses",
                json!({"client_reference_id": "team-1"}),
            ),
            (Method::POST, "/v1/account/pause", Value::Null),
            (
                Method::POST,
                "/v1/api_keys",
                json!({"name": "worker", "type": "restricted", "permissions": ["quotes.read"]}),
            ),
            (Method::POST, "/v1/treasuries/trs_0/pause", Value::Null),
            (Method::POST, "/v1/treasuries/trs_0/resume", Value::Null),
            (
                Method::POST,
                "/v1/account/webhook_keys/roll",
                json!({"expires_in": 0}),
            ),
            (Method::DELETE, "/v1/webhook_endpoints/we_0", Value::Null),
        ] {
            let refused = harness
                .merchant
                .call(method, path, &body)
                .await?
                .expect(StatusCode::SERVICE_UNAVAILABLE)?;
            ensure!(refused.body["error"]["code"] == "service_restoring");
            ensure!(refused.header("retry-after") == Some("300"));
        }
        // Refused before the key is looked up, so no idempotency key stores the refusal; a
        // key that is not well-formed is refused in memory, before the freeze is read.
        let unknown = topup::api_keys::generate(topup::api_keys::KeyKind::Secret, true)?;
        let unknown = harness
            .api
            .merchant(&unknown)
            .post("/v1/api_keys", &body)
            .await?;
        ensure!(unknown.body["error"]["code"] == "service_restoring");
        harness
            .api
            .merchant("ppay_sk_live_invalid")
            .post("/v1/api_keys", &body)
            .await?
            .refused(StatusCode::UNAUTHORIZED, "api_key_invalid")?;
        ensure!(sql::count(&harness.pool, "SELECT count(*) FROM idempotency_keys").await? == 0);

        // Reads too: the restored database may hold a key revoked after the restore point as
        // valid, so no key authenticates until the operator has revoked such keys again and
        // unfrozen the service. A client secret's public read uses no key.
        for path in ["/v1/account", "/v1/quotes", "/v1/deposits", "/v1/api_keys"] {
            let refused = harness
                .merchant
                .get(path)
                .await?
                .expect(StatusCode::SERVICE_UNAVAILABLE)?;
            ensure!(refused.body["error"]["code"] == "service_restoring");
            ensure!(refused.header("retry-after") == Some("300"));
        }
        let quote_by_key = harness.merchant.get("/v1/quotes/qt_0").await?;
        ensure!(quote_by_key.body["error"]["code"] == "service_restoring");
        harness.api.public_get("/healthz").await?.ok()?;
        let status = harness.api.admin_get("/v1/admin/restore").await?.ok()?;
        ensure!(status["frozen"] == true);
        ensure!(status["restore"]["detected_by"] == "restore_check");
        ensure!(status["rescan"][0]["chain_id"] == 1);
        ensure!(status["rescan"][0]["complete"] == false);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn unfreeze_needs_the_rescan_and_the_checklist_and_is_audited() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        harness
            .ask_unfreeze(&checklist("drill"))
            .await?
            .refused(StatusCode::BAD_REQUEST, "restore_not_frozen")?;

        harness
            .scan_to(100, Utc::now() - TimeDelta::hours(1))
            .await?;
        let restore = harness.restore().await?;
        let held = tokio::spawn({
            let pool = harness.pool.clone();
            async move {
                restore_mode::wait_until_unfrozen(
                    &pool,
                    std::time::Duration::from_millis(50),
                    &tokio_util::sync::CancellationToken::new(),
                )
                .await
            }
        });

        let mut unchecked = checklist("drill");
        unchecked["deposit_addresses_reissued"] = json!(false);
        let refused = harness
            .ask_unfreeze(&unchecked)
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(refused["error"]["param"] == "deposit_addresses_reissued");

        // The chain has not finalized past the moment the restore was detected.
        harness
            .ask_unfreeze(&checklist("drill"))
            .await?
            .refused(StatusCode::BAD_REQUEST, "restore_rescan_incomplete")?;

        // Caught up, but an issued address's history is not read yet.
        harness
            .scan_to(200, restore.detected_at + TimeDelta::seconds(1))
            .await?;
        let customer = seed::customer(&harness.pool, harness.account.id, true, "team-7").await?;
        let address = seed::insert_address(
            &harness.pool,
            &seed::NewAddress {
                address: Address::repeat_byte(0x12),
                ..seed::NewAddress::of(customer.id, 0x11)
            },
        )
        .await?;
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        ensure!(status.body["rescan"][0]["pending_backfills"] == 1);
        ensure!(status.body["rescan"][0]["complete"] == false);
        sql::execute_for(
            &harness.pool,
            "UPDATE addresses SET backfilled = true,dual_covered_through=(SELECT \
                through_block FROM chain_coverage WHERE chain_id=addresses.chain_id) WHERE id \
                = $1",
            address.id,
        )
        .await?;
        ensure!(!held.is_finished());

        let unfrozen = harness
            .ask_unfreeze(&checklist("INC-42 reconciled"))
            .await?
            .ok()?;
        ensure!(unfrozen["id"] == restore.id.to_string());
        ensure!(unfrozen["unfrozen_by"] == format!("admin:{ADMIN_KID}"));
        let reason = unfrozen["unfreeze_reason"].as_str().context("reason")?;
        ensure!(reason.starts_with("INC-42 reconciled; checklist: "));
        let audit: (String, String, String) = sql::row(
            &harness.pool,
            "SELECT actor_id, subject, reason FROM audit WHERE action = 'restore.unfreeze'",
        )
        .await?;
        ensure!(
            audit
                == (
                    ADMIN_KID.to_owned(),
                    format!("restore:{}", restore.id),
                    reason.to_owned()
                )
        );
        ensure!(tokio::time::timeout(std::time::Duration::from_secs(5), held).await??);

        // Merchant writes work again; the restore stays on record.
        harness
            .merchant
            .post("/v1/api_keys", &json!({"name": "after"}))
            .await?
            .ok()?;
        let again = harness.ask_unfreeze(&checklist("again")).await?;
        ensure!(again.body["error"]["code"] == "restore_not_frozen");
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        ensure!(status.body["frozen"] == false);
        ensure!(status.body["restore"]["unfrozen_at"].is_i64());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_key_revoked_after_the_restore_point_is_revoked_again_before_the_unfreeze() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        // The merchant's second key, revoked after the restore point: the restore made it
        // valid again.
        let leaked = seed::create_api_key(pool, harness.account.id, true).await?;
        let restore_path = "/v1/admin/restore/api_keys/revoke";
        let by_prefix = json!({
            "account": harness.account_id(),
            "prefix": "ppay_sk_live_",
            "last4": &leaked[leaked.len() - 4..],
            "reason": "merchant revoked it at 10:02 PDT",
        });
        let not_frozen = harness.api.admin_post(restore_path, &by_prefix).await?;
        ensure!(not_frozen.body["error"]["code"] == "restore_not_frozen");
        let restore = harness.restore().await?;
        // The restore made the key valid again, but while frozen no key reads anything.
        let account = |key: String| {
            let harness = &harness;
            async move { harness.api.merchant(&key).get("/v1/account").await }
        };
        account(leaked.clone())
            .await?
            .refused(StatusCode::SERVICE_UNAVAILABLE, "service_restoring")?;

        let revoked = harness
            .api
            .admin_post(restore_path, &by_prefix)
            .await?
            .expect(StatusCode::OK)?;
        ensure!(revoked.body["status"] == "revoked");
        // Repeating it is harmless.
        let repeated = harness
            .api
            .admin_post(restore_path, &by_prefix)
            .await?
            .ok()?;
        ensure!(repeated["id"] == revoked.body["id"]);
        ensure!(
            account(harness.merchant.key.clone()).await?.status == StatusCode::SERVICE_UNAVAILABLE
        );

        // Neither selector, or an unknown one.
        harness
            .api
            .admin_post(
                restore_path,
                &json!({"account": harness.account_id(), "reason": "x"}),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        harness
            .api
            .admin_post(
                restore_path,
                &json!({
                    "account": harness.account_id(),
                    "prefix": "ppay_sk_live_",
                    "last4": "zzzz",
                    "reason": "x",
                }),
            )
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        // Once unfrozen, the key revoked again is refused and the other key works.
        harness.unfreeze(&restore).await?;
        ensure!(account(leaked.clone()).await?.status == StatusCode::UNAUTHORIZED);
        ensure!(account(harness.merchant.key.clone()).await?.status == StatusCode::OK);
        let audited: i64 = sql::value(
            pool,
            "SELECT count(*) FROM audit WHERE action = 'restore.api_key_revoke'",
        )
        .await?;
        ensure!(audited == 2);
        let announced: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM events WHERE type = 'api_key.revoked' AND account_id = $1",
            harness.account.id,
        )
        .await?;
        ensure!(announced == 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_operator_attests_a_frozen_instance_that_merchant_keys_cannot() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        harness.restore().await?;
        let nonce = "00112233445566778899aabbccddeeff";
        let merchant = harness
            .merchant
            .get(&format!("/v1/attestation?nonce={nonce}"))
            .await?;
        ensure!(merchant.body["error"]["code"] == "service_restoring");
        for api in [&harness.api, &harness.read_only] {
            let attested = api
                .admin_get(&format!(
                    "/v1/admin/attestation?account={}&livemode=true&nonce={nonce}",
                    harness.account_id()
                ))
                .await?
                .ok()?;
            ensure!(attested["account"] == harness.account_id());
            ensure!(attested["livemode"] == true);
            let key = webhook_key(harness.account_id(), true, 1);
            ensure!(
                attested["webhook_keys"][0]["public_key"]
                    == format!("whpk_{}", STANDARD.encode(key.verifying_key().to_bytes()))
            );
            let expected = topup_adapters::attestation::report_data(
                &hex::decode(nonce)?,
                harness.account_id(),
                true,
                &[AttestedWebhookKey {
                    version: 1,
                    public_key: Ed25519PublicKey(key.verifying_key().to_bytes()),
                }],
            )
            .context("report data")?;
            ensure!(attested["report_data"] == hex::encode(expected));
        }
        harness
            .api
            .admin_get(&format!(
                "/v1/admin/attestation?account={}&livemode=true&nonce={nonce}",
                topup::ids::format(topup::ids::ACCOUNT, Uuid::new_v4())
            ))
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        harness
            .api
            .admin_get(&format!(
                "/v1/admin/attestation?account={}&livemode=true&nonce=zz",
                harness.account_id()
            ))
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_restore_check_instance_takes_only_reads_and_the_restore_reconciliation() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        // restore-check records the freeze in parallel with the read-only API, and may fail
        // before it does: a merchant key reads nothing there even before the freeze exists.
        ensure!(!restore_mode::is_frozen(pool).await?);
        let early = harness
            .read_only
            .merchant(&harness.merchant.key)
            .get("/v1/account")
            .await?;
        ensure!(
            early.body["error"]["code"] == "service_restoring",
            "{}",
            early.body
        );
        harness.restore().await?;
        let refused = harness
            .read_only
            .merchant(&harness.merchant.key)
            .post("/v1/api_keys", &json!({"name": "ci"}))
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        ensure!(refused.body["error"]["code"] == "service_restoring");
        ensure!(refused.header("retry-after") == Some("300"));
        let admin = harness
            .read_only
            .admin_post(
                &format!("/v1/admin/accounts/{}/pause", harness.account_id()),
                &json!({"scopes": ["quotes"], "reason": "x"}),
            )
            .await?;
        ensure!(admin.body["error"]["code"] == "service_restoring");
        // Frozen, a merchant read is refused too; the operator's reads work.
        let read = harness
            .read_only
            .merchant(&harness.merchant.key)
            .get("/v1/account")
            .await?;
        ensure!(read.body["error"]["code"] == "service_restoring");
        let status = harness
            .read_only
            .admin_get("/v1/admin/restore")
            .await?
            .ok()?;
        ensure!(status["frozen"] == true);
        // The restore reconciliation reaches its handler: nothing scans here, so the freeze
        // cannot be lifted, but a key can be revoked again.
        let unfreeze = harness
            .read_only
            .admin_post("/v1/admin/restore/unfreeze", &checklist("drill"))
            .await?;
        ensure!(unfreeze.body["error"]["code"] == "restore_rescan_incomplete");
        let leaked = seed::create_api_key(pool, harness.account.id, true).await?;
        harness
            .read_only
            .admin_post(
                "/v1/admin/restore/api_keys/revoke",
                &json!({
                    "account": harness.account_id(),
                    "prefix": "ppay_sk_live_",
                    "last4": &leaked[leaked.len() - 4..],
                    "reason": "merchant revoked it",
                }),
            )
            .await?
            .ok()?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn failed_critical_checks_block_unfreeze_and_override_is_explicit_and_audited() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let restore = harness.restore().await?;
        harness
            .scan_to(1000, restore.detected_at + TimeDelta::seconds(1))
            .await?;
        sql::execute(pool, "UPDATE addresses SET backfilled = true").await?;
        restore_mode::record_validation(
            &harness.owner,
            &restore,
            "incomplete",
            &["custody_balance RPC failed".to_owned()],
        )
        .await?;
        for reason in ["reconciled", "override-critical-checks:"] {
            harness
                .ask_unfreeze(&checklist(reason))
                .await?
                .expect(StatusCode::BAD_REQUEST)?;
            ensure!(restore_mode::is_frozen(pool).await?);
        }
        harness
            .ask_unfreeze(&checklist(
                "override-critical-checks: INC-42 independent custody evidence accepted",
            ))
            .await?
            .ok()?;
        let reason: String = sqlx::query_scalar(
            "SELECT reason FROM audit WHERE action = 'restore.critical_checks_override'",
        )
        .fetch_one(&harness.owner)
        .await?;
        ensure!(reason == "INC-42 independent custody evidence accepted");
        ensure!(!restore_mode::is_frozen(pool).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn restore_clamps_open_quote_windows_to_the_last_heartbeat() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let customer = seed::customer(pool, harness.account.id, true, "clamp").await?;
        let address = seed::insert_address(
            pool,
            &seed::NewAddress {
                address: Address::repeat_byte(0x49),
                ..seed::NewAddress::of(customer.id, 0x48)
            },
        )
        .await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET status='open',closed_at=NULL,expires_at=now()+interval '1 \
            hour' WHERE address_id=$1",
            address.id,
        )
        .await?;
        let restore = restore_mode::freeze_after_restore(&database.owner_pool).await?;
        let end: DateTime<Utc> = sql::value_for(
            pool,
            "SELECT expires_at FROM quotes WHERE address_id=$1",
            address.id,
        )
        .await?;
        ensure!(Some(end) == restore.restore_point);
        sql::execute(
            &database.owner_pool,
            "UPDATE restores SET unfrozen_at=now(),unfrozen_by='test',\
            unfreeze_reason='test'",
        )
        .await?;
        sql::execute(&database.owner_pool, "DELETE FROM heartbeat").await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET expires_at=now()+interval '1 hour' WHERE address_id=$1",
            address.id,
        )
        .await?;
        restore_mode::freeze_after_restore(&database.owner_pool).await?;
        let empty: bool = sql::value_for(
            pool,
            "SELECT expires_at=window_start FROM quotes WHERE address_id=$1",
            address.id,
        )
        .await?;
        ensure!(empty);
        Ok(())
    })
    .await
}
