//! Reversed deposits lost in the restore, brought back from their deliveries.

use super::*;

/// A token without a route: a transfer of it is rejected as `unsupported_asset`.
const UNROUTED_TOKEN: Address = Address::repeat_byte(0x57);

#[tokio::test]
async fn a_restored_unverified_reversed_record_preserves_its_canonical_successor() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let receiver = harness.receiver().await?;
        let (forwarder, address_id) = harness.deposit_address("team-reorg").await?;
        harness.scan_to(5, Utc::now()).await?;
        // The backup is taken here: it predates both deposits.
        let pipeline = Pipeline::new(&harness)?;

        // The router pays 100 PHA, credited at $25.00 before finality; its transaction is
        // re-included against other state and the same receipt position pays 90 PHA: the
        // finality watch reverses the first deposit and the second is credited at $22.50.
        let first = router_transfer(harness.route.asset.contract, forwarder, 10, 0xaa, 100);
        pipeline.chain.set(12, 5, Some(first.clone()));
        pipeline.fast_scan(&harness, &first, address_id).await?;
        pipeline.settle().await?;
        let old = deposit_id(1, ROUTER_TX, 0);
        let initial: Value = sql::value_for(
            pool,
            "SELECT evidence FROM transitions WHERE deposit_id=$1 ORDER BY created_at DESC LIMIT 1",
            old,
        )
        .await?;
        ensure!(
            seed::deposit(pool, old).await?.state == topup_core::deposit::DepositState::Credited,
            "original did not credit: {initial}"
        );
        ensure!(
            valuation(&harness, old)
                .await
                .context("original valuation")?
                .0
                == "credited"
        );
        let second = router_transfer(harness.route.asset.contract, forwarder, 11, 0xbb, 90);
        pipeline.chain.set(30, 20, Some(second));
        ensure!(pipeline.watch_once(&harness).await?.reversed == 1);
        pipeline.settle().await?;
        let new = topup_core::identity::deposit_revision_id(1, ROUTER_TX, 0, 1);
        let credited = valuation(&harness, new)
            .await
            .context("successor valuation")?;
        ensure!(
            credited.0 == "credited" && credited.3 == "2250",
            "{credited:?}"
        );
        harness.deliver().await?;
        let (old_id, new_id) = (
            topup::ids::format(topup::ids::DEPOSIT, old),
            topup::ids::format(topup::ids::DEPOSIT, new),
        );
        let deliveries = vec![
            received(&receiver, "deposit.credited", &old_id)?,
            received(&receiver, "deposit.reversed", &old_id)?,
            received(&receiver, "deposit.credited", &new_id)?,
        ];

        // The restore loses both deposits and their events; the merchant's receiver has
        // every delivery.
        harness.forget_deposits(&[old, new]).await?;
        harness.restore().await?;
        let imported = harness.import_events(&json!(deliveries)).await?.ok()?;
        for result in imported["data"].as_array().context("results")? {
            ensure!(result["result"] == "imported", "{}", imported);
        }
        ensure!(
            imported["data"][1]["reversed_deposit"] == "restored"
                && imported["data"][0]["reversed_deposit"].is_null(),
            "{}",
            imported
        );

        // Historical reversed evidence reconstructed from delivered events has no dual
        // marker. It must not be compared with the active canonical successor.
        let historical: bool = sql::value_for(
            pool,
            "SELECT state='reversed' AND dual_verified_at IS NULL FROM deposits WHERE id=$1",
            old,
        )
        .await?;
        ensure!(historical);
        ensure!(pipeline.finalized_scan(&harness).await? == 1);
        ensure!(
            db::chain_reads::coverage(pool, 1)
                .await?
                .context("coverage")?
                .number
                == 20
        );
        let frozen: bool = sql::value(
            pool,
            "SELECT EXISTS(SELECT 1 FROM reconciliation_blocks WHERE scope='chain' AND chain_id=1)",
        )
        .await?;
        ensure!(
            !frozen,
            "historical restored reversal froze its canonical successor"
        );
        let recorded: Vec<(Uuid, String, i64, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, state, revision, replaces FROM deposits \
                 WHERE chain_id = 1 AND tx_hash = $1 ORDER BY revision",
        )
        .bind(format!("{ROUTER_TX:#x}"))
        .fetch_all(pool)
        .await?;
        ensure!(
            recorded
                == vec![
                    (old, "reversed".to_owned(), 0, None),
                    (new, "detected".to_owned(), 1, Some(old)),
                ],
            "{recorded:?}"
        );
        // Each deposit renders as the merchant last received it.
        for (id, status, amount, replaces, replaced_by) in [
            (&old_id, "reversed", 2_500, Value::Null, json!(new_id)),
            (&new_id, "pending", 0, json!(old_id), Value::Null),
        ] {
            let read = harness
                .api
                .admin_get(&format!("/v1/admin/deposits/{id}"))
                .await?
                .ok()?;
            ensure!(read["status"] == status, "{}", read);
            ensure!(read["replaces"] == replaces, "{}", read);
            ensure!(read["replaced_by"] == replaced_by, "{}", read);
            if status == "reversed" {
                ensure!(read["amount"] == amount, "{}", read);
                ensure!(read["amount_reversed"] == amount, "{}", read);
            }
        }
        // The second deposit is valued at its delivered credit, not at today's spot; nothing
        // is sent again.
        confirm(&harness, new, forwarder, 20_000_000).await?;
        let restored = valuation(&harness, new)
            .await
            .context("successor valuation")?;
        ensure!(
            (restored.2.as_str(), restored.3.as_str()) == ("25000000", "2250"),
            "{restored:?}"
        );
        let queued = sql::count(pool, "SELECT count(*) FROM webhook_deliveries").await?;
        ensure!(queued == 0, "{queued} deliveries queued");
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        ensure!(
            status.body["delivered_events"]["findings"] == json!([]),
            "{}",
            status.body
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_rejected_deposit_reversed_before_finality_round_trips_through_a_restore() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let receiver = harness.receiver().await?;
        let (forwarder, address_id) = harness.deposit_address("team-token").await?;
        harness.scan_to(5, Utc::now()).await?;
        let pipeline = Pipeline::new(&harness)?;

        // A token without a route is rejected unvalued; its final receipt no longer has
        // that transfer, so the rejected deposit is reversed, still unvalued.
        let transfer = router_transfer(UNROUTED_TOKEN, forwarder, 10, 0xaa, 100);
        pipeline.chain.set(12, 5, Some(transfer.clone()));
        pipeline.fast_scan(&harness, &transfer, address_id).await?;
        pipeline.chain.set(30, 20, Some(transfer));
        pipeline.chain.0.lock().expect("chain state").transfer = None;
        ensure!(pipeline.watch_once(&harness).await?.reversed == 1);
        harness.deliver().await?;
        let deposit = deposit_id(1, ROUTER_TX, 0);
        let public_id = topup::ids::format(topup::ids::DEPOSIT, deposit);
        let deliveries = vec![
            received(&receiver, "deposit.rejected", &public_id)?,
            received(&receiver, "deposit.reversed", &public_id)?,
        ];
        ensure!(delivered_body(&deliveries[1])?["data"]["object"]["amount"].is_null());

        harness.forget_deposits(&[deposit]).await?;
        let restore = harness.restore().await?;
        let imported = harness.import_events(&json!(deliveries)).await?.ok()?;
        ensure!(
            imported["data"][0]["result"] == "imported"
                && imported["data"][1]["result"] == "imported"
                && imported["data"][1]["reversed_deposit"] == "restored",
            "{}",
            imported
        );
        // Imported again, the deposit is in the ledger already.
        let again = harness.import_events(&json!([deliveries[1]])).await?;
        ensure!(
            again.body["data"][0]["result"] == "matches"
                && again.body["data"][0]["reversed_deposit"] == "recorded",
            "{}",
            again.body
        );
        // The reversed deposit is back as the merchant last received it, with no credit.
        let read = harness
            .api
            .admin_get(&format!("/v1/admin/deposits/{public_id}"))
            .await?
            .ok()?;
        ensure!(read["status"] == "reversed" && read["amount"].is_null());
        let credits: i64 = sql::value(
            &harness.pool,
            "SELECT count(*) FROM restore_delivered_credits",
        )
        .await?;
        ensure!(credits == 0);

        // The rescan finds nothing at the position, and after the unfreeze nothing is sent.
        ensure!(pipeline.finalized_scan(&harness).await? == 0);
        let sent = receiver.deliveries().len();
        harness.unfreeze(&restore).await?;
        harness.deliver().await?;
        ensure!(
            receiver.deliveries().len() == sent,
            "{:?}",
            receiver.deliveries()
        );
        Ok(())
    })
    .await
}

/// A delivered `deposit.reversed` of deposit revision `revision` at the router transaction's
/// position 0 on chain 1, paid to `address`, whose successor is `replaced_by`.
fn reversed_event(
    harness: &Harness,
    revision: u64,
    address: Address,
    replaced_by: Option<Uuid>,
) -> Value {
    let deposit = topup_core::identity::deposit_revision_id(1, ROUTER_TX, 0, revision);
    json!({
        "id": topup::ids::format(
            topup::ids::EVENT,
            topup_core::identity::reversed_event_id(deposit)
        ),
        "object": "event",
        "account": harness.account_id(),
        "livemode": true,
        "type": "deposit.reversed",
        "created": 1_790_000_100,
        "actor": "system",
        "request": null,
        "data": {"object": {
            "id": topup::ids::format(topup::ids::DEPOSIT, deposit),
            "object": "deposit",
            "livemode": true,
            "status": "reversed",
            "chain_id": 1,
            "tx_hash": format!("{ROUTER_TX:#x}"),
            "receipt_log_index": 0,
            "revision": revision,
            "log_index": 3,
            "block_number": 110,
            "block_hash": format!("{:#x}", B256::repeat_byte(0xaa)),
            "block_time": 1_790_000_000,
            "address": format!("{address:#x}"),
            "asset_contract": format!("{UNROUTED_TOKEN:#x}"),
            "from_address": format!("{:#x}", Address::repeat_byte(0x66)),
            "amount_atomic": "1000",
            "amount": null,
            "exchange_rate": null,
            "price_source": null,
            "valued_at": null,
            "replaces": null,
            "replaced_by": replaced_by.map(|id| topup::ids::format(topup::ids::DEPOSIT, id)),
            "created": 1_790_000_010,
            "metadata": {},
        }},
    })
}

#[tokio::test]
async fn a_reversed_deposit_is_restored_only_on_its_own_account_and_untaken_position() -> Result<()>
{
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-own").await?;
        // Another account's issued address.
        let (_, other_customer) = seed::create_account_and_customer(
            &harness.pool,
            &NewAccount::named("other"),
            "team-other",
        )
        .await?;
        let theirs = Address::repeat_byte(0x3c);
        seed::insert_address(
            &harness.pool,
            &seed::NewAddress {
                address: theirs,
                ..seed::NewAddress::of(other_customer.id, 0x3c)
            },
        )
        .await?;
        harness.restore().await?;
        let import = |event| harness.import_events(&json!([harness.delivered(&event)]));
        let deposits = |pool: PgPool| async move {
            let count = sql::count(&pool, "SELECT count(*) FROM deposits").await?;
            anyhow::Ok(count)
        };

        // Neither another account's address nor one never issued takes the deposit.
        for address in [theirs, Address::repeat_byte(0x3d)] {
            let answer = import(reversed_event(&harness, 0, address, None)).await?;
            ensure!(
                answer.body["data"][0]["reversed_deposit"] == "address_unknown",
                "{}",
                answer.body
            );
        }
        ensure!(deposits(harness.pool.clone()).await? == 0);

        // The rescan reached the position first and recorded the final transfer under the
        // reversed deposit's id: it is not restored over it, and the status says so.
        record_deposit(&harness, ROUTER_TX, address_id, tokens(100)).await?;
        let successor = topup_core::identity::deposit_revision_id(1, ROUTER_TX, 0, 1);
        let answer = import(reversed_event(&harness, 0, forwarder, Some(successor))).await?;
        ensure!(
            answer.body["data"][0]["reversed_deposit"] == "rescanned",
            "{}",
            answer.body
        );
        let state: String = sql::value_for(
            &harness.pool,
            "SELECT state FROM deposits WHERE id = $1",
            deposit_id(1, ROUTER_TX, 0),
        )
        .await?;
        ensure!(state == "detected");
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        let findings = &status.body["delivered_events"]["findings"];
        ensure!(
            findings
                .as_array()
                .is_some_and(|findings| findings.iter().any(|finding| {
                    finding["type"] == "deposit.reversed" && finding["status"] == "rescanned"
                })),
            "{}",
            status.body
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_successor_the_reversal_did_not_name_is_not_a_rescan_conflict() -> Result<()> {
    support::with_database(async |database| {
        let harness = Harness::new(database).await?;
        let (forwarder, address_id) = harness.deposit_address("team-unnamed").await?;
        harness.restore().await?;
        // The reversal recorded no successor: the transfer that took the position paid no
        // issued address then.
        let reversed = harness.delivered(&reversed_event(&harness, 0, forwarder, None));
        let answer = harness.import_events(&json!([reversed])).await?;
        ensure!(
            answer.body["data"][0]["reversed_deposit"] == "restored",
            "{}",
            answer.body
        );
        // The rescan records the final transfer at the next revision: a successor, not a
        // conflict, though no delivery named it.
        record_deposit(&harness, ROUTER_TX, address_id, tokens(100)).await?;
        let successor = topup_core::identity::deposit_revision_id(1, ROUTER_TX, 0, 1);
        let state: String = sql::value_for(
            &harness.pool,
            "SELECT state FROM deposits WHERE id = $1",
            successor,
        )
        .await?;
        ensure!(state == "detected");
        let again = harness.import_events(&json!([reversed])).await?;
        ensure!(
            again.body["data"][0]["reversed_deposit"] == "recorded",
            "{}",
            again.body
        );
        let status = harness.api.admin_get("/v1/admin/restore").await?;
        ensure!(
            status.body["delivered_events"]["findings"]
                .as_array()
                .is_some_and(|findings| findings
                    .iter()
                    .all(|finding| finding["status"] != "rescanned")),
            "{}",
            status.body
        );
        Ok(())
    })
    .await
}
