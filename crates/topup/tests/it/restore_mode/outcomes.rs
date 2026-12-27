//! Delivered credits and rejections, which stand whatever the rescan would decide.

use super::*;

/// A delivered `deposit.credited` of `deposit`, for a transfer of `amount_atomic` to `address`.
fn credited_event(harness: &Harness, tx_hash: B256, forwarder: Address) -> Value {
    let deposit = deposit_id(1, tx_hash, 0);
    json!({
        "id": topup::ids::format(topup::ids::EVENT, credited_event_id(deposit)),
        "object": "event",
        "account": harness.account_id(),
        "livemode": true,
        "type": "deposit.credited",
        "created": 1_790_000_000,
        "actor": "system",
        "request": null,
        "data": {"object": {
            "id": topup::ids::format(topup::ids::DEPOSIT, deposit),
            "object": "deposit",
            "livemode": true,
            "status": "credited",
            "chain_id": 1,
            "tx_hash": format!("{tx_hash:#x}"),
            "address": format!("{forwarder:#x}"),
            "asset_contract": format!("{:#x}", harness.route.asset.contract),
            "from_address": format!("{:#x}", Address::repeat_byte(0x74)),
            "amount_atomic": "100000000000000000000",
            "amount": 2_500,
            "currency": "usd",
            "exchange_rate": "0.25000000",
            "price_source": "spot",
            "valued_at": 1_790_000_000,
            "receipt_log_index": 0,
            "revision": 0,
            "log_index": 0,
            "block_number": 120,
            "block_hash": format!("{:#x}", B256::repeat_byte(0xb1)),
            "block_time": 1_789_999_990,
            "replaces": null,
            "replaced_by": null,
            "created": 1_789_999_995,
            "metadata": {},
        }},
    })
}

/// The `deposit.rejected` event of the same payment, refused as below the minimum.
fn rejected_event(harness: &Harness, tx_hash: B256, forwarder: Address) -> Value {
    let mut event = credited_event(harness, tx_hash, forwarder);
    event["id"] = json!(topup::ids::format(
        topup::ids::EVENT,
        event_id("deposit.rejected", deposit_id(1, tx_hash, 0))
    ));
    event["type"] = json!("deposit.rejected");
    event["data"]["object"]["status"] = json!("rejected");
    event["data"]["object"]["rejection_reason"] = json!("below_minimum");
    event
}

#[tokio::test]
async fn a_delivered_event_is_kept_as_delivered_and_never_sent_again() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-9").await?;
        harness.restore().await?;

        // The merchant received deposit.credited for a deposit credited after the restore
        // point; the rescan has not re-derived it yet.
        let tx_hash = B256::repeat_byte(0x5a);
        let deposit = deposit_id(1, tx_hash, 0);
        let event_id = credited_event_id(deposit);
        let delivered = credited_event(&harness, tx_hash, forwarder);
        let imported = harness
            .import_events(&json!([harness.delivered(&delivered)]))
            .await?
            .expect(StatusCode::OK)?;
        ensure!(imported.body["data"][0]["result"] == "imported");
        let stored = |id: Uuid| {
            let pool = harness.pool.clone();
            async move {
                let stored: (Value, i64, i64) = sql::row_for(
                    &pool,
                    "SELECT data, extract(epoch FROM created)::bigint, \
                                (SELECT count(*) FROM webhook_deliveries WHERE event_id = $1) \
                         FROM events WHERE id = $1",
                    id,
                )
                .await?;
                anyhow::Ok(stored)
            }
        };
        ensure!(stored(event_id).await? == (delivered["data"].clone(), 1_790_000_000, 0));

        // After the unfreeze the rescan credits the deposit again: its event is recorded
        // already, so nothing is delivered and the delivered body stays.
        let mut transaction = harness.pool.begin().await?;
        db::enqueue_in(
            &mut transaction,
            &topup::routes::RouteSet::default(),
            &db::NewOutboxEvent {
                id: event_id,
                event_type: "deposit.credited".to_owned(),
                account_id: harness.account.id,
                livemode: true,
                object: db::EventObject::Deposit(deposit),
                next_attempt_at: Utc::now(),
                actor: db::SYSTEM_ACTOR.to_owned(),
                request: None,
                signing_key_version: None,
            },
            None,
        )
        .await?;
        transaction.commit().await?;
        ensure!(stored(event_id).await? == (delivered["data"].clone(), 1_790_000_000, 0));

        // Importing it again matches.
        let again = harness
            .import_events(&json!([harness.delivered(&delivered)]))
            .await?;
        ensure!(again.body["data"][0]["result"] == "matches");

        // Only what the service signed is imported: a body changed after signing, a body
        // signed by another key, and a signature of another account are refused, and
        // nothing of the request is imported.
        let mut altered = harness.delivered(&delivered);
        let mut body = delivered.clone();
        body["data"]["object"]["amount"] = json!(9_999);
        altered["body"] = json!(body.to_string());
        let forged = delivery(&body, &SigningKey::from_bytes(&[5; 32]));
        let other_account = delivery(&body, &webhook_key("acct_other", true, 1));
        let mut other_id = harness.delivered(&delivered);
        other_id["webhook_id"] = json!(topup::ids::format(topup::ids::EVENT, Uuid::new_v4()));
        for refused in [altered, forged, other_account, other_id] {
            let answer = harness
                .import_events(&json!([refused]))
                .await?
                .expect(StatusCode::BAD_REQUEST)?
                .body;
            ensure!(answer["error"]["param"] == "deliveries");
        }
        ensure!(stored(event_id).await? == (delivered["data"].clone(), 1_790_000_000, 0));
        // A key rolled after the restore point, lost with it, still verifies.
        let mut rolled = delivered.clone();
        rolled["id"] = json!(topup::ids::format(
            topup::ids::EVENT,
            topup_core::identity::event_id("deposit.rejected", deposit)
        ));
        rolled["type"] = json!("deposit.rejected");
        let answer = harness
            .import_events(&json!([delivery(
                &rolled,
                &webhook_key(harness.account_id(), true, 2),
            )]))
            .await?;
        ensure!(
            answer.body["data"][0]["result"] == "imported",
            "{}",
            answer.body
        );
        // Up to four rolls lost with the restore are tried, and no more.
        for (version, verifies) in [(5, true), (6, false)] {
            let answer = harness
                .import_events(&json!([delivery(
                    &rolled,
                    &webhook_key(harness.account_id(), true, version),
                )]))
                .await?;
            ensure!(
                (answer.status == StatusCode::OK) == verifies,
                "v{version}: {}",
                answer.body
            );
        }

        // Compared with the ledger: pending until the rescan values the deposit.
        let findings = |body: &Value| body["delivered_events"]["findings"].clone();
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        ensure!(status.body["delivered_events"]["imported"] == 2);
        ensure!(findings(&status.body)[0]["status"] == "pending");
        record_deposit(&harness, tx_hash, address_id, tokens(100)).await?;
        sqlx::query("UPDATE deposits SET credit_minor = 2600 WHERE id = $1")
            .bind(deposit)
            .execute(&harness.owner)
            .await?;
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        let finding = &findings(&status.body)[0];
        ensure!(finding["status"] == "mismatch", "{finding}");
        ensure!(finding["delivered_amount"] == "2500" && finding["ledger_amount"] == "2600");
        sqlx::query("UPDATE deposits SET credit_minor = 2500 WHERE id = $1")
            .bind(deposit)
            .execute(&harness.owner)
            .await?;
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        ensure!(findings(&status.body) == json!([]));

        // An event whose id is not the one its type and deposit derive is refused.
        let mut forged = delivered.clone();
        forged["id"] = json!(topup::ids::format(topup::ids::EVENT, Uuid::new_v4()));
        harness
            .import_events(&json!([harness.delivered(&forged)]))
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_restored_deposit_keeps_its_delivered_credit_for_its_refunds_and_reversal() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-5").await?;
        let restore = harness.restore().await?;

        // The merchant was told 100 PHA credited $25.00 at $0.25, after the restore point.
        let tx_hash = B256::repeat_byte(0x6b);
        let deposit = deposit_id(1, tx_hash, 0);
        let delivered = credited_event(&harness, tx_hash, forwarder);
        let imported = harness
            .import_events(&json!([harness.delivered(&delivered)]))
            .await?;
        ensure!(
            imported.body["data"][0]["result"] == "imported",
            "{}",
            imported.body
        );

        // The rescan re-derives it; spot is now $0.20, which would credit $20.00.
        record_deposit(&harness, tx_hash, address_id, tokens(100)).await?;
        confirm(&harness, deposit, forwarder, 20_000_000).await?;
        ensure!(
            valuation(&harness, deposit).await?
                == (
                    "confirmed".to_owned(),
                    "spot".to_owned(),
                    "25000000".to_owned(),
                    "2500".to_owned()
                )
        );
        let valued_at: i64 = sql::value_for(
            pool,
            "SELECT extract(epoch FROM valuation_at)::bigint FROM deposits WHERE id = $1",
            deposit,
        )
        .await?;
        ensure!(valued_at == 1_790_000_000);
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        ensure!(status.body["delivered_events"]["findings"] == json!([]));

        // Its refunds and its reversal reference the delivered credit.
        sqlx::query("UPDATE deposits SET state = 'credited', final_at = now() WHERE id = $1")
            .bind(deposit)
            .execute(&harness.owner)
            .await?;
        sqlx::query(
            "INSERT INTO refunds (id, account_id, livemode, chain_id, deposit_id, \
                 amount_atomic, destination_address, status, tx_hash, receipt_log_index, paid_at) \
                 SELECT $1, account_id, livemode, chain_id, id, 25000000000000000000, $3, \
                        'succeeded', $4, 0, now() \
                 FROM deposits WHERE id = $2",
        )
        .bind(Uuid::new_v4())
        .bind(deposit)
        .bind(format!("{:#x}", Address::repeat_byte(0x75)))
        .bind(format!("{:#x}", B256::repeat_byte(0x76)))
        .execute(&harness.owner)
        .await?;
        harness.unfreeze(&restore).await?;
        let path = format!(
            "/v1/deposits/{}",
            topup::ids::format(topup::ids::DEPOSIT, deposit)
        );
        let object = harness.merchant.get(&path).await?.expect(StatusCode::OK)?;
        ensure!(object.body["amount"] == 2_500 && object.body["exchange_rate"] == "0.25000000");
        ensure!(object.body["amount_refunded"] == 625, "{}", object.body);
        sqlx::query("DELETE FROM refunds WHERE deposit_id = $1")
            .bind(deposit)
            .execute(&harness.owner)
            .await?;
        sqlx::query("UPDATE deposits SET state = 'reversed', final_at = NULL WHERE id = $1")
            .bind(deposit)
            .execute(&harness.owner)
            .await?;
        let object = harness.merchant.get(&path).await?;
        ensure!(object.body["amount_reversed"] == 2_500, "{}", object.body);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_delivered_credit_the_chain_contradicts_holds_the_deposit_until_discarded() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-6").await?;
        harness.restore().await?;

        // A delivered credit of 100 PHA, but the chain's transfer is 50 PHA.
        let tx_hash = B256::repeat_byte(0x7c);
        let deposit = deposit_id(1, tx_hash, 0);
        let delivered = credited_event(&harness, tx_hash, forwarder);
        harness
            .import_events(&json!([harness.delivered(&delivered)]))
            .await?;
        record_deposit(&harness, tx_hash, address_id, tokens(50)).await?;
        let finding =
            harness.api.admin_get("/v1/admin/restore").await?.body["delivered_events"]["findings"]
                [0]
            .clone();
        ensure!(finding["status"] == "contradicted", "{finding}");

        // The confirm step holds it: not valued, not credited.
        reconfirm(&harness).await?;
        confirm(&harness, deposit, forwarder, 20_000_000).await?;
        let (state, attempt_error): (String, Option<String>) = sql::row_for(
            pool,
            "SELECT state, (SELECT evidence ->> 'error' FROM transitions \
                                WHERE deposit_id = $1 ORDER BY created_at DESC LIMIT 1) \
                 FROM deposits WHERE id = $1",
            deposit,
        )
        .await?;
        ensure!(state == "detected", "{state}");
        ensure!(attempt_error.as_deref() == Some("delivered_event_contradicts_chain"));
        let credit: Option<String> = sql::value_for(
            pool,
            "SELECT credit_minor::text FROM deposits WHERE id = $1",
            deposit,
        )
        .await?;
        ensure!(credit.is_none());

        // The operator discards the delivered credit; the deposit is valued from the chain.
        let path = "/v1/admin/restore/delivered_credits/discard";
        let request = json!({
            "deposit": topup::ids::format(topup::ids::DEPOSIT, deposit),
            "reason": "INC-7: chain shows 50 PHA; settled with the merchant",
        });
        let discarded = harness.api.admin_post(path, &request).await?.ok()?;
        ensure!(discarded["discarded"] == true);
        harness.api.admin_post(path, &request).await?.ok()?;
        harness
            .api
            .admin_post(
                path,
                &json!({
                    "deposit": topup::ids::format(topup::ids::DEPOSIT, Uuid::new_v4()),
                    "reason": "x",
                }),
            )
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        let audited: i64 = sql::value(
            pool,
            "SELECT count(*) FROM audit WHERE action = 'restore.delivered_credit_discard'",
        )
        .await?;
        ensure!(audited == 1);
        sqlx::query("UPDATE deposits SET next_attempt_at = now() WHERE id = $1")
            .bind(deposit)
            .execute(&harness.owner)
            .await?;
        confirm(&harness, deposit, forwarder, 20_000_000).await?;
        ensure!(
            valuation(&harness, deposit).await?
                == (
                    "confirmed".to_owned(),
                    "spot".to_owned(),
                    "20000000".to_owned(),
                    "1000".to_owned()
                )
        );
        let finding =
            harness.api.admin_get("/v1/admin/restore").await?.body["delivered_events"]["findings"]
                [0]
            .clone();
        ensure!(finding["status"] == "mismatch", "{finding}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_credit_delivered_by_the_service_round_trips_through_a_restore() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let receiver = harness.receiver().await?;
        let (forwarder, address_id) = harness.deposit_address("team-rt").await?;

        // The service credits 100 PHA at $0.25 through the real steps and delivers
        // deposit.credited, which the merchant's receiver records.
        let tx_hash = B256::repeat_byte(0x9a);
        let deposit = record_deposit(&harness, tx_hash, address_id, tokens(100)).await?;
        let steps = |confirm: ConfirmStep| -> Result<StepSet> {
            let screen = topup::steps::screen::ScreenStep::new(
                harness.pool.clone(),
                [topup::steps::screen::ScreenRoute::new(
                    harness.route.clone(),
                    Arc::new(Sanctions(topup_core::screening::SanctionsVerdict::Clear)),
                )],
            )?;
            Ok(StepSet::new(Box::new(confirm), Box::new(screen)))
        };
        for _ in ["confirm", "screen and credit"] {
            let step = confirm_step(&harness, deposit, forwarder, 25_000_000).await?;
            run_pump(&harness, deposit, steps(step)?).await?;
        }
        let credited = valuation(&harness, deposit).await?;
        ensure!(credited.0 == "credited", "{credited:?}");
        // In whole seconds, as the API renders `valued_at` and the delivery carries it.
        let valued_at = |pool: PgPool| async move {
            let at: i64 = sql::value_for(
                &pool,
                "SELECT floor(extract(epoch FROM valuation_at))::bigint FROM deposits \
                     WHERE id = $1",
                deposit,
            )
            .await?;
            anyhow::Ok(at)
        };
        let first_valued_at = valued_at(harness.pool.clone()).await?;
        let worker = topup::outbox::DeliveryWorker::new(
            harness.pool.clone(),
            Arc::new(KeySigner),
            true,
            topup::outbox::DeliveryConfig {
                proxy: None,
                ..topup::outbox::DeliveryConfig::default()
            },
        )?;
        ensure!(worker.run_once().await? >= 1);
        let delivered = receiver
            .deliveries()
            .into_iter()
            .find(|delivery| {
                delivery["webhook_id"]
                    == topup::ids::format(topup::ids::EVENT, credited_event_id(deposit))
            })
            .context("the receiver recorded deposit.credited")?;

        // The restore loses the credit and its event: the rescan finds the deposit detected.
        for statement in [
            "DELETE FROM webhook_deliveries WHERE event_id = $1",
            "DELETE FROM events WHERE id = $1",
        ] {
            sqlx::query(statement)
                .bind(credited_event_id(deposit))
                .execute(&harness.owner)
                .await?;
        }
        sqlx::query(
            "UPDATE deposits SET state = 'detected', valuation_at = NULL, price_scaled = NULL, \
                 price_source = NULL, credit_minor = NULL, quote = NULL, next_attempt_at = now() \
                 WHERE id = $1",
        )
        .bind(deposit)
        .execute(&harness.owner)
        .await?;
        harness.restore().await?;

        // The delivery as recorded verifies and carries the delivered credit into the ledger,
        // though spot is now $0.20.
        let imported = harness.import_events(&json!([delivered])).await?;
        ensure!(
            imported.body["data"][0]["result"] == "imported",
            "{}",
            imported.body
        );
        confirm(&harness, deposit, forwarder, 20_000_000).await?;
        let restored = valuation(&harness, deposit).await?;
        ensure!(
            (
                restored.1.as_str(),
                restored.2.as_str(),
                restored.3.as_str()
            ) == (
                credited.1.as_str(),
                credited.2.as_str(),
                credited.3.as_str()
            ),
            "{restored:?} != {credited:?}"
        );
        ensure!(valued_at(harness.pool.clone()).await? == first_valued_at);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn delivered_outcomes_stand_whatever_the_reconfirmed_settings_accept() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-delivered").await?;
        let restore = harness.restore().await?;
        let credited_hash = B256::repeat_byte(0x61);
        let credited = deposit_id(1, credited_hash, 0);
        let rejected_hash = B256::repeat_byte(0x62);
        let rejected = deposit_id(1, rejected_hash, 0);
        let delivered_credit = credited_event(&harness, credited_hash, forwarder);
        let delivered_rejection = rejected_event(&harness, rejected_hash, forwarder);
        harness
            .import_events(&json!([
                harness.delivered(&delivered_credit),
                harness.delivered(&delivered_rejection),
            ]))
            .await?
            .ok()?;
        let amount = tokens(100);
        record_deposit(&harness, credited_hash, address_id, amount).await?;
        harness.unfreeze(&restore).await?;

        // The reconfirmed settings accept nothing, yet the delivered credit stands.
        let none = harness
            .merchant
            .post("/v1/payment_settings", &json!({"chains": []}))
            .await?
            .ok()?;
        ensure!(binding(&harness, credited).await? == (Some(revision_of(&none)?), None));
        confirm(&harness, credited, forwarder, 20_000_000).await?;
        ensure!(
            valuation(&harness, credited).await?
                == (
                    "confirmed".to_owned(),
                    "spot".to_owned(),
                    "25000000".to_owned(),
                    "2500".to_owned()
                )
        );

        // Settings that accept PHA, and its amount within every bound, do not undo the
        // delivered rejection.
        let pha = harness
            .merchant
            .post(
                "/v1/payment_settings",
                &json!({"chains": [{"chain_id": 1, "assets": [{"asset": "pha"}]}]}),
            )
            .await?
            .ok()?;
        record_deposit(&harness, rejected_hash, address_id, amount).await?;
        ensure!(binding(&harness, rejected).await? == (Some(revision_of(&pha)?), None));
        confirm(&harness, rejected, forwarder, 20_000_000).await?;
        ensure!(
            outcome(&harness, rejected).await?
                == ("rejected".to_owned(), Some("below_minimum".to_owned()))
        );
        Ok(())
    })
    .await
}

/// Sanctions screening that names one sender.
struct NamesSender(Address);

#[async_trait]
impl topup_adapters::risk::SanctionsSource for NamesSender {
    async fn sanctions(
        &self,
        address: Address,
        _block_number: u64,
    ) -> topup_core::screening::SanctionsResult {
        let answer = if address == self.0 {
            topup_core::screening::SanctionsVerdict::Sanctioned
        } else {
            topup_core::screening::SanctionsVerdict::Clear
        };
        topup_core::screening::SanctionsResult::new(answer)
    }
}

/// A sanctions hit on a delivered credit is compliance, not commercial policy (design §11): the
/// credit stands, the alert is raised, and its forwarder is never offered for a sweep.
#[tokio::test]
#[tracing_test::traced_test]
async fn a_sanctions_hit_keeps_a_delivered_credit_and_blocks_its_sweep() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-listed").await?;
        let restore = harness.restore().await?;
        let tx_hash = B256::repeat_byte(0x63);
        let deposit = deposit_id(1, tx_hash, 0);
        let delivered = credited_event(&harness, tx_hash, forwarder);
        harness
            .import_events(&json!([harness.delivered(&delivered)]))
            .await?
            .ok()?;
        record_deposit(&harness, tx_hash, address_id, tokens(100)).await?;
        confirm(&harness, deposit, forwarder, 20_000_000).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET final_at = now() WHERE id = $1",
            deposit,
        )
        .await?;

        // A disagreement on replay cannot undo delivered value or create a sanctions hit.
        struct SplitSanctions;
        #[async_trait]
        impl topup_adapters::risk::SanctionsSource for SplitSanctions {
            async fn sanctions(
                &self,
                _: Address,
                _block_number: u64,
            ) -> topup_core::screening::SanctionsResult {
                topup_core::screening::SanctionsResult::new(
                    topup_core::screening::SanctionsVerdict::Uncertain,
                )
            }
        }
        let before = seed::deposit(pool, deposit).await?.credit_minor;
        let split = topup::steps::screen::ScreenStep::new(
            harness.pool.clone(),
            [topup::steps::screen::ScreenRoute::new(
                harness.route.clone(),
                Arc::new(SplitSanctions),
            )],
        )?;
        run_pump(
            &harness,
            deposit,
            StepSet::new(Box::new(Unreached), Box::new(split)),
        )
        .await?;
        let held = seed::deposit(pool, deposit).await?;
        ensure!(held.state == topup_core::deposit::DepositState::Confirmed);
        ensure!(held.credit_minor == before);
        let hit: bool = sql::value_for(
            pool,
            "SELECT sanctions_hit_at IS NOT NULL FROM deposits WHERE id=$1",
            deposit,
        )
        .await?;
        ensure!(!hit);
        let recorded: Value = sql::value_for(
            pool,
            "SELECT evidence FROM transitions WHERE deposit_id=$1 ORDER BY created_at DESC LIMIT 1",
            deposit,
        )
        .await?;
        ensure!(recorded["sanctions_hold"] == true);
        sql::execute_for(
            pool,
            "UPDATE deposits SET next_attempt_at=now()-interval '1 second' WHERE id=$1",
            deposit,
        )
        .await?;

        // The list now names the sender.
        let screen = topup::steps::screen::ScreenStep::new(
            harness.pool.clone(),
            [topup::steps::screen::ScreenRoute::new(
                harness.route.clone(),
                Arc::new(NamesSender(Address::repeat_byte(0x74))),
            )],
        )?;
        run_pump(
            &harness,
            deposit,
            StepSet::new(Box::new(Unreached), Box::new(screen)),
        )
        .await?;
        ensure!(outcome(&harness, deposit).await? == ("credited".to_owned(), None));
        ensure!(logs_contain("TopupDeliveredCreditSanctioned"));
        let rejected: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM events WHERE type = 'deposit.rejected' AND object_id = $1",
            deposit,
        )
        .await?;
        ensure!(rejected == 0);
        let sanctioned: bool = sql::value_for(
            pool,
            "SELECT sanctions_hit_at IS NOT NULL FROM deposits WHERE id = $1",
            deposit,
        )
        .await?;
        ensure!(sanctioned);

        harness.unfreeze(&restore).await?;
        harness.screening.answer(Some(false));
        let refund = json!({
            "deposit": topup::ids::format(topup::ids::DEPOSIT, deposit),
            "destination_address": format!("{:#x}", Address::repeat_byte(0x75)),
        });
        harness
            .merchant
            .post("/v1/refunds", &refund)
            .await?
            .refused(StatusCode::BAD_REQUEST, "deposit_not_refundable")?;
        let sweepable = harness
            .merchant
            .get(&format!(
                "/v1/forwarders?sweepable={:#x}",
                harness.route.asset.contract
            ))
            .await?
            .ok()?;
        ensure!(sweepable["data"] == json!([]), "{}", sweepable);
        // The recorded hit is what keeps it: without it, the forwarder is offered.
        sqlx::query("UPDATE deposits SET sanctions_hit_at = NULL WHERE id = $1")
            .bind(deposit)
            .execute(&harness.owner)
            .await?;
        let offered = harness
            .merchant
            .get(&format!(
                "/v1/forwarders?sweepable={:#x}",
                harness.route.asset.contract
            ))
            .await?;
        ensure!(
            offered.body["data"][0]["address"] == format!("{forwarder:#x}"),
            "{}",
            offered.body
        );
        harness.merchant.post("/v1/refunds", &refund).await?.ok()?;
        Ok(())
    })
    .await
}

/// A delivered rejection the chain contradicts holds the deposit, as a delivered credit does: the
/// whole transfer identity is checked, not only its token and amount.
#[tokio::test]
async fn a_delivered_rejection_the_chain_contradicts_holds_the_deposit() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-other-sender").await?;
        let restore = harness.restore().await?;
        let tx_hash = B256::repeat_byte(0x64);
        let deposit = deposit_id(1, tx_hash, 0);
        let mut rejection = rejected_event(&harness, tx_hash, forwarder);
        // The delivery names another sender than the chain's.
        rejection["data"]["object"]["from_address"] =
            json!(format!("{:#x}", Address::repeat_byte(0x99)));
        harness
            .import_events(&json!([harness.delivered(&rejection)]))
            .await?
            .ok()?;
        record_deposit(&harness, tx_hash, address_id, tokens(100)).await?;
        harness.unfreeze(&restore).await?;
        reconfirm(&harness).await?;
        confirm(&harness, deposit, forwarder, 20_000_000).await?;
        ensure!(outcome(&harness, deposit).await? == ("detected".to_owned(), None));
        let evidence: Value = sql::value_for(
            pool,
            "SELECT evidence FROM transitions WHERE deposit_id = $1 \
                 ORDER BY created_at DESC, id DESC LIMIT 1",
            deposit,
        )
        .await?;
        ensure!(
            evidence["error"] == "delivered_event_contradicts_chain",
            "{evidence}"
        );
        ensure!(evidence["field"] == "from_address", "{evidence}");
        let (_, findings) = restore_mode::delivered_event_findings(pool, &restore).await?;
        ensure!(
            findings
                .iter()
                .any(|finding| finding.deposit_id == deposit && finding.status == "contradicted"),
            "{findings:?}"
        );
        Ok(())
    })
    .await
}
