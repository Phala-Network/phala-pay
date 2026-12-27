//! Payment settings held until the merchant confirms them.

use super::*;

/// The account's live settings state: its status, current revision, and holding restore.
async fn settings_state(harness: &Harness) -> Result<(String, Uuid, Option<Uuid>)> {
    Ok(sql::row_for(
        &harness.pool,
        "SELECT status, current_revision_id, held_by FROM payment_settings_state \
         WHERE account_id = $1 AND livemode",
        harness.account.id,
    )
    .await?)
}

/// The payment settings scenarios of a restore (docs/design/payment-settings.md §11, §12): an
/// undelivered later update, two deliveries in one second, and a merchant that holds no event.
#[tokio::test]
async fn restored_payment_settings_are_held_until_the_merchant_sends_its_complete_configuration()
-> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-held").await?;
        let restored = settings_state(&harness).await?.1;
        let restore = harness.restore().await?;
        // The transaction that records the restore holds every account and mode.
        ensure!(settings_state(&harness).await? == ("held".to_owned(), restored, Some(restore.id)));

        // The merchant removed PHA after the restore point, and that update was never
        // delivered. The two deliveries it holds share a `created` second and still accept
        // PHA: none is imported to choose or order a configuration, so none lifts the hold.
        let updated = |id: u8| {
            json!({
                "id": topup::ids::format(topup::ids::EVENT, Uuid::from_bytes([id; 16])),
                "object": "event",
                "account": harness.account_id(),
                "livemode": true,
                "type": "payment_settings.updated",
                "created": 1_790_000_000,
                "actor": "system",
                "request": null,
                "data": {"object": {
                    "object": "payment_settings",
                    "livemode": true,
                    "status": "configured",
                    "chains": [{"chain_id": 1, "assets": [{"asset": "pha"}]}],
                }},
            })
        };
        let refused = harness
            .import_events(&json!([
                harness.delivered(&updated(1)),
                harness.delivered(&updated(2)),
            ]))
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(
            refused["error"]["message"]
                == "only deposit.credited, deposit.rejected, and deposit.reversed events are \
                        imported",
            "{}",
            refused
        );
        ensure!(settings_state(&harness).await?.0 == "held");

        // A payment of PHA recorded meanwhile names the restore, not a revision, and waits.
        let deposit =
            record_deposit(&harness, B256::repeat_byte(0x91), address_id, tokens(100)).await?;
        ensure!(binding(&harness, deposit).await? == (None, Some(restore.id)));
        harness.unfreeze(&restore).await?;
        confirm(&harness, deposit, forwarder, 25_000_000).await?;
        ensure!(outcome(&harness, deposit).await? == ("detected".to_owned(), None));

        // Nothing is issued on held settings.
        let settings = harness.merchant.get("/v1/payment_settings").await?;
        ensure!(settings.body["status"] == "held", "{}", settings.body);
        let config = harness.merchant.get("/v1/config").await?;
        ensure!(config.body["assets"] == json!([]), "{}", config.body);
        let quote = harness
            .merchant
            .post(
                "/v1/quotes",
                &json!({
                    "client_reference_id": "team-held", "amount": 100, "currency": "usd",
                    "chain_id": 1, "asset": "pha"
                }),
            )
            .await?;
        ensure!(
            quote.body["error"]["code"] == "payment_settings_unconfirmed",
            "{}",
            quote.body
        );

        // A partial update is no reconfirmation: nothing of the restored settings is assumed.
        for partial in [
            json!({}),
            json!({"quote_creations_per_customer_per_minute": 5}),
        ] {
            let refused = harness
                .merchant
                .post("/v1/payment_settings", &partial)
                .await?
                .refused(StatusCode::BAD_REQUEST, "parameter_missing")?;
            ensure!(refused["param"] == "chains");
        }
        ensure!(settings_state(&harness).await?.0 == "held");
        ensure!(binding(&harness, deposit).await? == (None, Some(restore.id)));

        // The merchant's complete configuration, without PHA, lifts the hold and binds the
        // waiting payment to it, which then rejects it.
        let lifted = harness
            .merchant
            .post("/v1/payment_settings", &json!({"chains": []}))
            .await?
            .ok()?;
        ensure!(lifted["status"] == "configured", "{}", lifted);
        let revision = revision_of(&lifted)?;
        ensure!(revision != restored);
        ensure!(binding(&harness, deposit).await? == (Some(revision), None));
        // Its next attempt, as the waiting deposit's backoff comes due.
        sql::execute_for(
            &harness.pool,
            "UPDATE deposits SET next_attempt_at = now() WHERE id = $1",
            deposit,
        )
        .await?;
        confirm(&harness, deposit, forwarder, 25_000_000).await?;
        ensure!(
            outcome(&harness, deposit).await?
                == ("rejected".to_owned(), Some("asset_not_accepted".to_owned()))
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn an_unchanged_complete_configuration_reconfirms_held_settings() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-same").await?;
        let pha = json!({"chains": [{"chain_id": 1, "assets": [{"asset": "pha"}]}]});
        let mut limited = pha.clone();
        limited["quote_creations_per_customer_per_minute"] = json!(5);
        let before = harness
            .merchant
            .post("/v1/payment_settings", &limited)
            .await?
            .ok()?;
        let restored = revision_of(&before)?;
        let restore = harness.restore().await?;
        let deposit =
            record_deposit(&harness, B256::repeat_byte(0x92), address_id, tokens(100)).await?;
        harness.unfreeze(&restore).await?;
        let updates = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM events \
                     WHERE account_id = $1 AND type = 'payment_settings.updated'",
            )
            .bind(harness.account.id)
            .fetch_one(&harness.pool)
            .await
        };
        let announced = updates().await?;

        // The same chains reconfirm: a new revision and event, and the rate the merchant did
        // not send again takes its default rather than the restored value.
        let reconfirmed = harness
            .merchant
            .post("/v1/payment_settings", &pha)
            .await?
            .ok()?;
        ensure!(reconfirmed["status"] == "configured");
        ensure!(reconfirmed["quote_creations_per_customer_per_minute"].is_null());
        let revision = revision_of(&reconfirmed)?;
        ensure!(revision != restored);
        ensure!(updates().await? == announced + 1);
        ensure!(binding(&harness, deposit).await? == (Some(revision), None));
        confirm(&harness, deposit, forwarder, 25_000_000).await?;
        ensure!(
            valuation(&harness, deposit).await?
                == (
                    "confirmed".to_owned(),
                    "spot".to_owned(),
                    "25000000".to_owned(),
                    "2500".to_owned()
                )
        );

        // Once configured, a request that changes nothing writes nothing.
        let again = harness.merchant.post("/v1/payment_settings", &pha).await?;
        ensure!(revision_of(&again.body)? == revision);
        ensure!(updates().await? == announced + 1);
        Ok(())
    })
    .await
}

/// The barrier (docs/design/payment-settings.md §7): a recorder holds its account and mode's
/// state row from before its insert to its commit, and the hold lift locks it for update.
#[tokio::test]
async fn a_recorder_racing_the_hold_lift_is_bound_by_it() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let (_, address_id) = harness.deposit_address("team-race").await?;
        harness.restore().await?;
        let scope = topup::tenancy::Scope::new(harness.account.id, true);
        let document = topup::payment_config::Document::accepting([&harness.route]);
        let amount = tokens(100);
        let wait = std::time::Duration::from_millis(300);
        let bound = std::time::Duration::from_secs(5);

        // A rescan reads `held` and records a deposit, and has not committed yet.
        let mut recorder = harness.pool.begin().await?;
        let first = db::insert_deposit_in(
            &mut recorder,
            &new_deposit(B256::repeat_byte(0x81), address_id, amount),
            db::Evidence::Finalized,
        )
        .await?
        .context("recorded")?;

        // The merchant's reconfirmation waits for that transaction, then binds its deposit.
        let (written_tx, mut written) = tokio::sync::oneshot::channel();
        let (commit, committed) = tokio::sync::oneshot::channel::<()>();
        let lift = tokio::spawn({
            let pool = harness.pool.clone();
            async move {
                let mut transaction = pool.begin().await?;
                let write =
                    topup::payment_config::write(&mut transaction, scope, &document, "test")
                        .await?;
                let revision = topup::payment_config::load(&mut transaction, scope)
                    .await?
                    .revision;
                written_tx
                    .send((write.bound, revision))
                    .map_err(|_| anyhow::anyhow!("the test stopped"))?;
                committed.await?;
                transaction.commit().await?;
                anyhow::Ok(())
            }
        });
        tokio::time::sleep(wait).await;
        ensure!(
            written.try_recv().is_err(),
            "the lift did not wait for the recorder"
        );
        recorder.commit().await?;
        let (bound_pending, revision) = tokio::time::timeout(bound, written).await??;
        ensure!(bound_pending == 1);

        // A rescan that starts during the lift waits for it and reads the new revision.
        let recording = tokio::spawn({
            let pool = harness.pool.clone();
            let deposit = new_deposit(B256::repeat_byte(0x82), address_id, amount);
            async move { db::insert_deposit(&pool, &deposit).await }
        });
        tokio::time::sleep(wait).await;
        ensure!(
            !recording.is_finished(),
            "the recorder did not wait for the lift"
        );
        commit
            .send(())
            .map_err(|_| anyhow::anyhow!("the lift stopped"))?;
        tokio::time::timeout(bound, lift).await???;
        ensure!(tokio::time::timeout(bound, recording).await???);

        ensure!(binding(&harness, first).await? == (Some(revision), None));
        let second = deposit_id(1, B256::repeat_byte(0x82), 0);
        ensure!(binding(&harness, second).await? == (Some(revision), None));
        let pending: i64 = sql::value(
            &harness.pool,
            "SELECT count(*) FROM deposits WHERE settings_hold_id IS NOT NULL",
        )
        .await?;
        ensure!(pending == 0);
        Ok(())
    })
    .await
}
