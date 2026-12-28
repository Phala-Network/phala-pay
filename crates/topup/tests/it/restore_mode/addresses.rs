//! Deposit addresses lost in the restore, issued again.

use super::*;

#[tokio::test]
async fn a_deposit_address_given_out_after_the_restore_point_is_reissued_identically() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let first = harness
            .merchant
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-42", "metadata": {"plan": "pro"}}),
            )
            .await?
            .ok()?;
        ensure!(first["version"] == 1);
        harness.scan_to(100, Utc::now()).await?;
        let restore = harness.restore().await?;
        // The scanner moved on while frozen; the re-issued address is still read from block 100.
        harness.scan_to(250, Utc::now()).await?;

        // After the restore point the merchant rotated the address twice and holds version 3.
        let held = harness.derived_address("team-42", 3);
        let held_id = topup::ids::format(topup::ids::DEPOSIT_ADDRESS, Uuid::new_v4());
        let held_secret = harness
            .client_reads
            .key()
            .issue(harness.account_id(), &held_id)?;
        let request = json!({
            "account": harness.account_id(),
            "livemode": true,
            "client_reference_id": "team-42",
            "address": format!("{held:#x}"),
            "id": held_id,
            "client_secret": held_secret,
            "reason": "the merchant's export",
        });
        let path = "/v1/admin/restore/deposit_addresses";
        // A version that disagrees with the address is refused before anything is issued.
        let mut disagreeing = request.clone();
        disagreeing["version"] = json!(2);
        harness
            .api
            .admin_post(path, &disagreeing)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let versions: i64 = sql::value(pool, "SELECT max(version) FROM deposit_addresses").await?;
        ensure!(versions == 1);
        // A client secret the service did not issue for the id, or issued for it to another
        // account (another merchant's record of the id), is refused.
        let key = harness.client_reads.key();
        for secret in [
            key.issue(
                harness.account_id(),
                &topup::ids::format(topup::ids::DEPOSIT_ADDRESS, Uuid::new_v4()),
            )?,
            key.issue("acct_other", &held_id)?,
        ] {
            let mut other_secret = request.clone();
            other_secret["client_secret"] = json!(secret);
            let refused = harness.api.admin_post(path, &other_secret).await?;
            ensure!(
                refused.body["error"]["param"] == "client_secret",
                "{}",
                refused.body
            );
        }
        let reissued = harness
            .api
            .admin_post(path, &request)
            .await?
            .expect(StatusCode::OK)?;
        ensure!(reissued.body["reissued"] == true);
        // The payer's page reads the address again with the secret it holds.
        harness
            .api
            .public_get(&format!(
                "/v1/deposit_addresses/{held_id}?client_secret={held_secret}"
            ))
            .await?
            .ok()?;
        let object = &reissued.body["deposit_address"];
        // Admin reconstruction ignores held payment settings; unknown limits are omitted,
        // never represented as null or fabricated defaults.
        let networks = object["networks"].as_array().context("restored networks")?;
        ensure!(!networks.is_empty());
        for network in networks {
            let assets = network["assets"].as_array().context("restored assets")?;
            ensure!(!assets.is_empty());
            for asset in assets {
                ensure!(asset.get("min_amount").is_none());
                ensure!(asset.get("min_deposit_atomic").is_none());
                ensure!(asset.get("max_deposit_atomic").is_none());
            }
        }
        ensure!(object["id"] == held_id && object["version"] == 3);
        ensure!(object["status"] == "active" && object["address"] == format!("{held:#x}"));
        ensure!(object["metadata"]["plan"] == "pro");
        let versions: Vec<(i64, String)> = sqlx::query_as(
            "SELECT deposit_address.version, deposit_address.status \
                 FROM deposit_addresses AS deposit_address \
                 JOIN customers AS customer ON customer.id = deposit_address.customer_id \
                 WHERE customer.client_reference_id = 'team-42' ORDER BY 1",
        )
        .fetch_all(pool)
        .await?;
        ensure!(
            versions
                == vec![
                    (1, "retired".to_owned()),
                    (2, "retired".to_owned()),
                    (3, "active".to_owned())
                ],
            "{versions:?}"
        );
        // Version 2's and 3's forwarders are read from the restored cursor.
        let backfill: Vec<(i64, i64, bool)> = sqlx::query_as(
            "SELECT deposit_address.version, address.created_block, address.backfilled \
                 FROM addresses AS address \
                 JOIN deposit_addresses AS deposit_address \
                   ON deposit_address.id = address.deposit_address_id \
                 WHERE deposit_address.version > 1 ORDER BY 1",
        )
        .fetch_all(pool)
        .await?;
        ensure!(
            backfill == vec![(2, 100, false), (3, 100, false)],
            "{backfill:?}"
        );
        ensure!(restore.restored_cursors.get(&1) == Some(&100));

        // Repeating it returns the same address; a version by number works too.
        let repeated = harness.api.admin_post(path, &request).await?;
        ensure!(repeated.body["reissued"] == false);
        ensure!(repeated.body["deposit_address"]["id"] == held_id);
        // A repeat with a secret of the id issued to another account is refused and adds
        // nothing: the secret held was kept once, audited.
        let secret = key.issue("acct_other", &held_id)?;
        let mut other_secret = request.clone();
        other_secret["client_secret"] = json!(secret);
        let refused = harness
            .api
            .admin_post(path, &other_secret)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        ensure!(
            refused.body["error"]["param"] == "client_secret",
            "{}",
            refused.body
        );
        harness
            .api
            .public_get(&format!(
                "/v1/deposit_addresses/{held_id}?client_secret={secret}"
            ))
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        let (secrets, audited): (i64, i64) = sql::row_for(
            pool,
            "SELECT (SELECT count(*) FROM deposit_address_client_secrets \
                         WHERE deposit_address_id = $1), \
                        (SELECT count(*) FROM audit \
                         WHERE action = 'deposit_address.client_secret_restore')",
            topup::ids::parse(topup::ids::DEPOSIT_ADDRESS, &held_id).context("a da_ id")?,
        )
        .await?;
        ensure!(
            (secrets, audited) == (1, 1),
            "{secrets} secrets, {audited} audited"
        );
        let new_customer = harness
            .api
            .admin_post(
                path,
                &json!({
                    "account": harness.account_id(),
                    "livemode": true,
                    "client_reference_id": "team-new",
                    "version": 1,
                    "reason": "the merchant's export",
                }),
            )
            .await?;
        ensure!(
            new_customer.body["deposit_address"]["address"]
                == format!("{:#x}", harness.derived_address("team-new", 1))
        );
        // An address that is not the customer's is refused.
        let mut foreign = request.clone();
        foreign["address"] = json!(format!("{:#x}", Address::repeat_byte(0x99)));
        foreign["id"] = Value::Null;
        foreign["client_secret"] = Value::Null;
        harness
            .api
            .admin_post(path, &foreign)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        // Refused for a customer the account never had, it leaves no customer behind.
        foreign["client_reference_id"] = json!("team-ghost");
        harness
            .api
            .admin_post(path, &foreign)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let ghosts: i64 = sql::value(
            pool,
            "SELECT count(*) FROM customers WHERE client_reference_id = 'team-ghost'",
        )
        .await?;
        ensure!(ghosts == 0);
        let audited: i64 = sql::value(
            pool,
            "SELECT count(*) FROM audit WHERE action = 'deposit_address.reissue'",
        )
        .await?;
        ensure!(audited == 2);
        Ok(())
    })
    .await
}

/// New versions use the live issuance checkpoint first, then restore reissue expands discovery
/// back to R. That expansion must invalidate all caught-up markers before scanning [R, c].
#[tokio::test]
async fn reissued_new_version_backfills_credits_and_reconciles_from_the_restore_boundary()
-> Result<()> {
    struct Custody {
        forwarder: Address,
        amount: U256,
    }
    #[async_trait]
    impl topup::reconciler::ReconciliationChain for Custody {
        async fn canonical_header(
            &self,
            number: u64,
        ) -> Result<B256, topup::reconciler::ReconciliationError> {
            Ok(B256::from(U256::from(number.saturating_add(1))))
        }
        async fn token_balances_pinned(
            &self,
            _: Address,
            addresses: &[Address],
            hash: B256,
        ) -> Result<Vec<U256>, topup::reconciler::ReconciliationError> {
            Ok(addresses
                .iter()
                .map(|address| {
                    if hash == B256::ZERO && *address == self.forwarder {
                        self.amount
                    } else {
                        U256::ZERO
                    }
                })
                .collect())
        }
    }
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        harness.deposit_address("restore-prefunding").await?;
        harness.scan_to(250, Utc::now()).await?;
        let (reissued, created) = deposit_addresses::reissue(
            pool,
            &harness.account,
            deposit_addresses::Reissue {
                livemode: true,
                client_reference_id: "restore-prefunding",
                chains: &[deposit_addresses::ChainContracts::of(&harness.route, 1_000)],
                target: deposit_addresses::ReissueTarget {
                    version: Some(2),
                    address: None,
                },
                id: None,
                client_secret_hash: None,
                restore_point: Some(Utc::now() - TimeDelta::minutes(1)),
                backfill_from: &std::collections::BTreeMap::from([(1, 100)]),
                actor: &topup::audit::Actor::system("custody-regression"),
                reason: "recover issued version",
            },
        )
        .await?;
        ensure!(created && reissued.version == 2);
        let row: (Uuid, String, i64, Option<i64>, bool, Option<i64>) = sql::row_for(
            pool,
            "SELECT id,address,created_block,dual_covered_through,backfilled,backfilled_through \
             FROM addresses WHERE deposit_address_id=$1 AND chain_id=1",
            reissued.id,
        )
        .await?;
        ensure!(
            (row.2, row.3, row.4, row.5) == (100, None, false, None),
            "stale issuance markers: {row:?}"
        );
        let forwarder: Address = row.1.parse()?;
        let pipeline = Pipeline::new(&harness)?;
        let transfer = router_transfer(harness.route.asset.contract, forwarder, 150, 0x96, 100);
        pipeline.chain.set(250, 250, Some(transfer.clone()));
        ensure!(
            pipeline.finalized_scan(&harness).await? == 1,
            "restored payment was not discovered"
        );
        pipeline.settle().await?;
        pipeline.watch_once(&harness).await?;
        let recovered: (String, bool, i64) = sql::row_for(
            pool,
            "SELECT state,final_at IS NOT NULL,block_number FROM deposits WHERE address_id=$1",
            row.0,
        )
        .await?;
        ensure!(recovered == ("credited".into(), true, 150), "{recovered:?}");
        let custody = topup::reconciler::Reconciler::with_dependencies(
            harness.pool.clone(),
            Arc::clone(&pipeline.routes),
            std::collections::BTreeMap::from([(
                1,
                Arc::new(Custody {
                    forwarder,
                    amount: transfer.amount.value(),
                }) as Arc<dyn topup::reconciler::ReconciliationChain>,
            )]),
        );
        ensure!(
            custody
                .check(topup::reconciler::CheckName::CustodyBalance)
                .await?
                .is_empty()
        );
        ensure!(!topup::reconciler::chain_is_blocked(pool, 1).await?);
        let proof: (i64, String, String) = sql::row_for(
            pool,
            "SELECT start_block,block_hash,amount_atomic::text FROM \
                custody_opening_balances WHERE address_id=$1",
            row.0,
        )
        .await?;
        ensure!(
            proof
                == (
                    100,
                    format!("{:#x}", B256::from(U256::from(100))),
                    "0".into()
                ),
            "opening did not use restored R-1: {proof:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_version_far_past_the_latest_is_refused_and_reissued_in_steps() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let first = harness
            .merchant
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-42"}),
            )
            .await?
            .ok()?;
        ensure!(first["version"] == 1);
        harness.restore().await?;
        let path = "/v1/admin/restore/deposit_addresses";
        let request = |version: u64| {
            json!({
                "account": harness.account_id(),
                "livemode": true,
                "client_reference_id": "team-42",
                "version": version,
                "reason": "the merchant's export",
            })
        };
        let latest = 1 + REISSUE_VERSIONS_AHEAD;
        // A version more than the step past the latest one is refused before anything is
        // issued, however large.
        for version in [latest + 1, u64::MAX] {
            harness
                .api
                .admin_post(path, &request(version))
                .await?
                .expect(StatusCode::BAD_REQUEST)?;
            let versions =
                sql::count(&harness.pool, "SELECT count(*) FROM deposit_addresses").await?;
            ensure!(versions == 1, "{versions} versions");
        }
        // In steps of at most that many versions, the restore reaches it.
        for version in [
            latest,
            2 * REISSUE_VERSIONS_AHEAD,
            3 * REISSUE_VERSIONS_AHEAD,
        ] {
            let reissued = harness
                .api
                .admin_post(path, &request(version))
                .await?
                .ok()?;
            ensure!(reissued["deposit_address"]["version"] == version);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn addresses_paid_over_a_treasury_change_lost_in_the_restore_are_reissued_and_credited()
-> Result<()> {
    support::with_database(async |database| {
            let harness = Harness::new(database).await?;
            let receiver = harness.receiver().await?;
            let contracts = &harness.route.chain.contracts;
            let over = |treasury: Address, salt: B256| {
                forwarder_address(
                    contracts.forwarder_factory,
                    contracts.implementation,
                    treasury,
                    salt,
                )
            };
            // The backup holds the merchant's change of treasury from A to B, pending.
            let (former, changed) = (seed::FIXTURE_TREASURY, Address::repeat_byte(0xb2));
            let pending = seed::schedule_treasury(
                &harness.pool,
                harness.account.id,
                true,
                1,
                changed,
                Utc::now() - TimeDelta::minutes(1),
            )
            .await?;
            harness.scan_to(100, Utc::now()).await?;
            let routes = Arc::new(
                topup::routes::RouteSet::new(vec![harness.route.clone()])
                    .map_err(anyhow::Error::msg)?,
            );

            // After the restore point B applies; the merchant gives a customer a deposit address,
            // now over B, which is paid and credited, and records a quote over B.
            ensure!(
                topup::treasuries::apply_due(
                    &harness.pool,
                    &routes,
                    &fakes::CLEAR,
                    Utc::now()
                )
                .await?
                    == 1
            );
            let (forwarder, address_id) = harness.deposit_address("team-b").await?;
            let salt = deposit_address_salt(harness.account_id(), true, "team-b", 1);
            ensure!(forwarder == over(changed, salt));
            let tx_hash = B256::repeat_byte(0xd1);
            let deposit =
                record_deposit(&harness, tx_hash, address_id, tokens(100))
                    .await?;
            credit(&harness, deposit, forwarder, 25_000_000).await?;
            let credited = valuation(&harness, deposit).await?;
            harness.deliver().await?;
            let pending_id = topup::ids::format(topup::ids::TREASURY, pending);
            let applied = received(&receiver, "treasury.updated", &pending_id)?;
            let applied_body = delivered_body(&applied)?;
            ensure!(applied_body["data"]["object"]["status"] == "active");
            let applied_at = applied_body["created"].as_i64().context("created")?;
            let former_id: Uuid = sqlx::query_scalar(
                "SELECT id FROM treasuries WHERE address = $1 AND account_id = $2",
            )
            .bind(format!("{former:#x}"))
            .bind(harness.account.id)
            .fetch_one(&harness.pool)
            .await?;
            let replaced = received(
                &receiver,
                "treasury.updated",
                &topup::ids::format(topup::ids::TREASURY, former_id),
            )?;
            let credited_delivery = received(
                &receiver,
                "deposit.credited",
                &topup::ids::format(topup::ids::DEPOSIT, deposit),
            )?;

            // The restore brings back the backup: B pending, A current, no deposit address, no
            // deposit, no events.
            harness.forget_deposits(&[deposit]).await?;
            for statement in [
                "UPDATE treasuries SET applied_at = NULL WHERE address = $1",
                "UPDATE treasuries SET replaced_at = NULL WHERE address = $2",
                "DELETE FROM webhook_deliveries",
                "DELETE FROM events WHERE type LIKE 'treasury.%'",
                "DELETE FROM addresses WHERE deposit_address_id IS NOT NULL",
                "DELETE FROM deposit_address_client_secrets",
                "DELETE FROM deposit_addresses",
                "DELETE FROM customers WHERE client_reference_id = 'team-b'",
            ] {
                sqlx::query(statement)
                    .bind(format!("{changed:#x}"))
                    .bind(format!("{former:#x}"))
                    .execute(&harness.owner)
                    .await?;
            }
            harness.scan_to(100, Utc::now()).await?;
            let restore = harness.restore().await?;
            harness.scan_to(250, Utc::now()).await?;

            // The merchant's latest objects of B and A show the change applied after the restore
            // point: B `active`, A `replaced` by it. Both are the one lost application.
            let replaced_object = delivered_body(&replaced)?["data"]["object"].clone();
            ensure!(replaced_object["status"] == "replaced");
            let verify = json!({
                "account": harness.account_id(),
                "livemode": true,
                "treasuries": [applied_body["data"]["object"], replaced_object],
                "reapply": true,
                "reason": "treasury events the merchant received",
            });
            let verified = harness.api.admin_post("/v1/admin/restore/treasuries/verify", &verify)
                .await?.ok()?;
            let results = |body: &Value| -> Vec<(Value, Value, Value)> {
                body["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|row| {
                        (
                            row["result"].clone(),
                            row["status"].clone(),
                            row["crediting"].clone(),
                        )
                    })
                    .collect()
            };
            ensure!(
                results(&verified)
                    == vec![
                        (json!("application_lost"), json!("pending"), json!("matches")),
                        (json!("replacement_lost"), json!("active"), json!("matches")),
                    ],
                "{}",
                verified
            );
            // Until B is restored, the customer's address over it is not the account's.
            let address_request = json!({
                "account": harness.account_id(),
                "livemode": true,
                "client_reference_id": "team-b",
                "address": format!("{forwarder:#x}"),
                "reason": "the merchant's export",
            });
            let path = "/v1/admin/restore/deposit_addresses";
            harness.api.admin_post(path, &address_request).await?.expect(StatusCode::BAD_REQUEST)?;

            // B is restored from its signed application; the former treasury's notice, a
            // tampered body, or a delivery signed with another key is not an application.
            let apply = |delivery: &Value| {
                json!({"delivery": delivery, "reason": "the merchant's treasury.updated"})
            };
            let apply_path = "/v1/admin/restore/treasuries/apply";
            let mut tampered = applied.clone();
            tampered["body"] = json!(
                applied["body"]
                    .as_str()
                    .context("body")?
                    .replace(&format!("{changed:#x}"), &format!("{:#x}", Address::repeat_byte(0xee)))
            );
            let other_key = delivery(&applied_body, &webhook_key("acct_other", true, 1));
            for refused in [&replaced, &tampered, &other_key] {
                harness.api.admin_post(apply_path, &apply(refused))
                    .await?.expect(StatusCode::BAD_REQUEST)?;
            }
            let screened_at = |pool: PgPool| async move {
                let at: chrono::DateTime<Utc> =
                    sql::value_for(&pool, "SELECT screened_at FROM treasuries WHERE id = $1", pending).await?;
                anyhow::Ok(at)
            };
            let screened_before = screened_at(harness.pool.clone()).await?;
            let restored = harness.api.admin_post(apply_path, &apply(&applied))
                .await?.expect(StatusCode::OK)?;
            ensure!(restored.body["applied"] == true, "{}", restored.body);
            ensure!(restored.body["treasury"]["status"] == "active");
            let again = harness.api.admin_post(apply_path, &apply(&applied))
                .await?;
            ensure!(again.body["applied"] == false, "{}", again.body);
            // Its events are not sent again: the merchant has them, and new ones would carry the
            // restore's time. Screening is unavailable here, so the restored `screened_at` stands
            // for the rescreen after the unfreeze.
            let announced: i64 =
                sql::value(&harness.pool, "SELECT count(*) FROM events WHERE type LIKE 'treasury.%'").await?;
            ensure!(announced == 0);
            ensure!(screened_at(harness.pool.clone()).await? == screened_before);
            // As in force when it applied: B from its application, A until then.
            let history: Vec<(String, Option<i64>, Option<i64>)> = sqlx::query_as(
                "SELECT address, extract(epoch FROM applied_at)::bigint, \
                        extract(epoch FROM replaced_at)::bigint \
                 FROM treasuries WHERE account_id = $1 ORDER BY created_at",
            )
            .bind(harness.account.id)
            .fetch_all(&harness.pool)
            .await?;
            ensure!(
                history[1] == (format!("{changed:#x}"), Some(applied_at), None)
                    && history[0].2 == Some(applied_at),
                "{history:?}"
            );
            let verified = harness.api.admin_post("/v1/admin/restore/treasuries/verify", &verify)
                .await?;
            ensure!(
                results(&verified.body)
                    == vec![
                        (json!("matches"), json!("active"), json!("matches")),
                        (json!("matches"), json!("replaced"), json!("matches")),
                    ],
                "{}",
                verified.body
            );
            let audited: i64 = sql::value(&harness.pool, "SELECT count(*) FROM audit WHERE action = 'restore.treasury_apply'").await?;
            ensure!(audited == 1);

            // The deposit address and the quotes are re-issued over the treasury in force when
            // each was issued.
            let reissued = harness.api.admin_post(path, &address_request).await?.ok()?;
            ensure!(reissued["deposit_address"]["address"] == format!("{forwarder:#x}"));
            // An address given out over A before B applied comes back over A, superseded as B's
            // application left it: still watched from the restored cursor, and credited.
            let early_salt = deposit_address_salt(harness.account_id(), true, "team-early-da", 1);
            let early = over(former, early_salt);
            let mut early_request = address_request.clone();
            early_request["client_reference_id"] = json!("team-early-da");
            early_request["address"] = json!(format!("{early:#x}"));
            let reissued_early = harness.api.admin_post(path, &early_request).await?.ok()?;
            ensure!(
                reissued_early["deposit_address"]["address"]
                    == format!("{:#x}", over(changed, early_salt)),
                "{}",
                reissued_early
            );
            let superseded: Option<chrono::DateTime<Utc>> =
                sql::value_for(&harness.pool, "SELECT superseded_at FROM addresses WHERE address = $1", format!("{early:#x}")).await?;
            ensure!(superseded.is_some());
            let watched = db::list_scan_addresses(&harness.pool, 1)
                .await?
                .into_iter()
                .find(|scan| scan.address == early)
                .context("the superseded network is scanned")?;
            ensure!(watched.created_block == 100 && watched.backfilled_through.is_none());
            // By its version alone, an address gets a network over every treasury in force since
            // the restore point: over A superseded, over B current.
            let mut by_version = address_request.clone();
            by_version["client_reference_id"] = json!("team-v");
            by_version["address"] = Value::Null;
            by_version["version"] = json!(1);
            harness.api.admin_post(path, &by_version).await?.ok()?;
            let version_salt = deposit_address_salt(harness.account_id(), true, "team-v", 1);
            let networks: Vec<(String, bool)> = sqlx::query_as(
                "SELECT address, superseded_at IS NOT NULL FROM addresses \
                 WHERE deposit_address_id = (SELECT id FROM deposit_addresses \
                     WHERE customer_id = (SELECT id FROM customers \
                         WHERE client_reference_id = 'team-v')) \
                 ORDER BY superseded_at IS NOT NULL",
            )
            .fetch_all(&harness.pool)
            .await?;
            ensure!(
                networks
                    == vec![
                        (format!("{:#x}", over(changed, version_salt)), false),
                        (format!("{:#x}", over(former, version_salt)), true),
                    ],
                "{networks:?}"
            );
            // The rescan credits the payment to the same deposit of the re-issued address, at its
            // delivered credit.
            let imported = harness.import_events(&json!([credited_delivery]))
                .await?;
            ensure!(imported.body["data"][0]["result"] == "imported", "{}", imported.body);
            let reissued_address: Uuid = sql::value_for(&harness.pool, "SELECT id FROM addresses WHERE address = $1 AND chain_id = 1", format!("{forwarder:#x}")).await?;
            let rederived =
                record_deposit(&harness, tx_hash, reissued_address, tokens(100))
                    .await?;
            ensure!(rederived == deposit);
            reconfirm(&harness).await?;
            confirm(&harness, deposit, forwarder, 20_000_000).await?;
            let valued = valuation(&harness, deposit).await?;
            ensure!((&valued.2, &valued.3) == (&credited.2, &credited.3), "{valued:?}");
            let customer: String = sql::value_for(&harness.pool, "SELECT customer.client_reference_id FROM deposits AS deposit \
                 JOIN customers AS customer ON customer.id = deposit.customer_id \
                 WHERE deposit.id = $1", deposit).await?;
            ensure!(customer == "team-b");
            ensure!(restore.restored_cursors.get(&1) == Some(&100));
            Ok(())
        })
    .await
}

/// The merchant's record of quote `id` for `customer` at `address`, created at `created`.

#[tokio::test]
async fn a_restore_without_a_restore_point_reissues_nothing() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        // A restored database without a heartbeat.
        let mut transaction = harness.owner.begin().await?;
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *transaction)
            .await?;
        sqlx::query("DELETE FROM heartbeat")
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        let restore = harness.restore().await?;
        ensure!(restore.restore_point.is_none());
        let address = harness.derived_address("team-np", 1);
        let answer = harness
            .api
            .admin_post(
                "/v1/admin/restore/deposit_addresses",
                &json!({
                    "account": harness.account_id(),
                    "livemode": true,
                    "client_reference_id": "team-np",
                    "address": format!("{address:#x}"),
                    "reason": "the merchant's export",
                }),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(
            answer["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("no restore point")),
            "{}",
            answer
        );
        let (addresses, quotes): (i64, i64) = sql::row(
            &harness.pool,
            "SELECT (SELECT count(*) FROM deposit_addresses), (SELECT count(*) FROM quotes)",
        )
        .await?;
        ensure!((addresses, quotes) == (0, 0));
        Ok(())
    })
    .await
}
