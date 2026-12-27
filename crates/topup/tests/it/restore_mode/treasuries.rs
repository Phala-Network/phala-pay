//! Treasury changes lost in the restore, applied again from their deliveries.

use super::*;

#[tokio::test]
async fn a_treasury_cancellation_lost_in_the_restore_is_applied_again() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let pending = seed::schedule_treasury(
            pool,
            harness.account.id,
            true,
            1,
            Address::repeat_byte(0x42),
            Utc::now() + TimeDelta::hours(48),
        )
        .await?;
        harness.restore().await?;
        let pending_id = topup::ids::format(topup::ids::TREASURY, pending);
        let missing_id = topup::ids::format(topup::ids::TREASURY, Uuid::new_v4());
        let received = |reapply: bool| {
            json!({
                "account": harness.account_id(),
                "livemode": true,
                "treasuries": [
                    {"id": pending_id, "object": "treasury", "status": "canceled", "chain_id": 1,
                     "address": format!("{:#x}", Address::repeat_byte(0x42))},
                    {"id": missing_id, "status": "pending", "chain_id": 1,
                     "address": format!("{:#x}", Address::repeat_byte(0x43))},
                ],
                "reapply": reapply,
                "reason": "treasury events the merchant received",
            })
        };
        let path = "/v1/admin/restore/treasuries/verify";
        let verified = harness.api.admin_post(path, &received(false)).await?.ok()?;
        ensure!(verified["data"][0]["result"] == "cancellation_lost");
        ensure!(verified["data"][0]["status"] == "pending");
        ensure!(verified["data"][1]["result"] == "missing");
        ensure!(verified["data"][1]["status"].is_null());

        let reapplied = harness.api.admin_post(path, &received(true)).await?;
        ensure!(reapplied.body["data"][0]["result"] == "canceled");
        ensure!(reapplied.body["data"][0]["status"] == "canceled");
        let again = harness.api.admin_post(path, &received(true)).await?;
        ensure!(again.body["data"][0]["result"] == "matches");
        let canceled: Option<chrono::DateTime<Utc>> = sql::value_for(
            pool,
            "SELECT canceled_at FROM treasuries WHERE id = $1",
            pending,
        )
        .await?;
        ensure!(canceled.is_some());
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_treasury_crediting_pause_lost_in_the_restore_is_applied_again() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let current: Uuid = sql::value_for(
            pool,
            "SELECT id FROM treasuries WHERE account_id = $1 AND replaced_at IS NULL",
            harness.account.id,
        )
        .await?;
        harness.restore().await?;
        let paused_by = || async {
            let owners: Vec<String> = sql::value_for(
                pool,
                "SELECT crediting_paused_by FROM treasuries WHERE id = $1",
                current,
            )
            .await?;
            anyhow::Ok(owners)
        };
        let received = |owners: Value, reapply: bool| {
            json!({
                "account": harness.account_id(),
                "livemode": true,
                "treasuries": [{
                    "id": topup::ids::format(topup::ids::TREASURY, current),
                    "status": "active",
                    "chain_id": 1,
                    "address": format!("{:#x}", seed::FIXTURE_TREASURY),
                    "crediting_paused": true,
                    "crediting_paused_by": owners,
                }],
                "reapply": reapply,
                "reason": "treasury.updated the merchant received",
            })
        };
        let path = "/v1/admin/restore/treasuries/verify";
        // The merchant paused crediting to the treasury after the restore point.
        let lost = harness
            .api
            .admin_post(path, &received(json!(["merchant"]), false))
            .await?
            .expect(StatusCode::OK)?;
        ensure!(lost.body["data"][0]["result"] == "matches");
        ensure!(lost.body["data"][0]["crediting"] == "pause_lost");
        ensure!(paused_by().await?.is_empty());
        let paused = harness
            .api
            .admin_post(path, &received(json!(["merchant"]), true))
            .await?;
        ensure!(paused.body["data"][0]["crediting"] == "paused");
        ensure!(paused_by().await? == vec!["merchant".to_owned()]);
        let announced: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM events WHERE type = 'treasury.updated' AND object_id = $1",
            current,
        )
        .await?;
        ensure!(announced == 1);

        // A resume lost in the window is applied again; the operator's pause is not the
        // merchant's to lift.
        sql::execute_for(
            pool,
            "UPDATE treasuries SET crediting_paused_by = ARRAY['merchant', 'operator'] \
                 WHERE id = $1",
            current,
        )
        .await?;
        let resumed = harness
            .api
            .admin_post(path, &received(json!(["operator"]), true))
            .await?;
        ensure!(resumed.body["data"][0]["crediting"] == "resumed");
        ensure!(paused_by().await? == vec!["operator".to_owned()]);
        let matches = harness
            .api
            .admin_post(path, &received(json!(["operator"]), true))
            .await?;
        ensure!(matches.body["data"][0]["crediting"] == "matches");
        Ok(())
    })
    .await
}

/// A `treasury.updated` announcing that `treasury` became `active` from `pending`, as the time-lock
/// renders it, at `created`.
fn application_event(
    harness: &Harness,
    treasury: Uuid,
    chain_id: u64,
    address: Address,
    created: i64,
) -> Value {
    json!({
        "id": topup::ids::format(topup::ids::EVENT, Uuid::new_v4()),
        "object": "event",
        "account": harness.account_id(),
        "livemode": true,
        "type": "treasury.updated",
        "created": created,
        "actor": "system",
        "request": null,
        "data": {
            "object": {
                "id": topup::ids::format(topup::ids::TREASURY, treasury),
                "object": "treasury",
                "livemode": true,
                "chain_id": chain_id,
                "address": format!("{address:#x}"),
                "kind": "eoa",
                "status": "active",
            },
            "previous_attributes": {"status": "pending"},
        },
    })
}

#[tokio::test]
async fn a_treasury_change_is_applied_again_only_as_its_signed_application_shows_it() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let now = Utc::now().timestamp();
        let changed = Address::repeat_byte(0xb3);
        // A change the merchant canceled, restored canceled.
        let canceled = seed::schedule_treasury(
            pool,
            harness.account.id,
            true,
            1,
            Address::repeat_byte(0xb4),
            Utc::now() - TimeDelta::hours(1),
        )
        .await?;
        sql::execute_for(
            pool,
            "UPDATE treasuries SET canceled_at = now(), cancellation_reason = 'requested' \
                 WHERE id = $1",
            canceled,
        )
        .await?;
        // A change whose time-lock ends in an hour.
        let pending = seed::schedule_treasury(
            pool,
            harness.account.id,
            true,
            1,
            changed,
            Utc::now() + TimeDelta::hours(1),
        )
        .await?;
        harness.restore().await?;
        let apply = |event: &Value| {
            let delivery = harness.delivered(event);
            let harness = &harness;
            async move {
                harness
                    .api
                    .admin_post(
                        "/v1/admin/restore/treasuries/apply",
                        &json!({"delivery": delivery, "reason": "INC-1"}),
                    )
                    .await
            }
        };
        let refused = |answer: &Answer, status: StatusCode| {
            ensure!(
                answer.status == status,
                "{}: {}",
                answer.status,
                answer.body
            );
            Ok(())
        };

        // Unknown to the restored database: the merchant proves it again after the unfreeze.
        refused(
            &apply(&application_event(
                &harness,
                Uuid::new_v4(),
                1,
                changed,
                now,
            ))
            .await?,
            StatusCode::NOT_FOUND,
        )?;
        // Canceled in the restored database, yet signed as applied: escalate.
        refused(
            &apply(&application_event(
                &harness,
                canceled,
                1,
                Address::repeat_byte(0xb4),
                now,
            ))
            .await?,
            StatusCode::BAD_REQUEST,
        )?;
        // Signed correctly, but naming another address or chain than the restored change.
        for (chain_id, address) in [(1, Address::repeat_byte(0xee)), (8453, changed)] {
            refused(
                &apply(&application_event(
                    &harness, pending, chain_id, address, now,
                ))
                .await?,
                StatusCode::BAD_REQUEST,
            )?;
        }
        // An object of another mode than its event's.
        let mut other_mode = application_event(&harness, pending, 1, changed, now);
        other_mode["data"]["object"]["livemode"] = json!(false);
        refused(&apply(&other_mode).await?, StatusCode::BAD_REQUEST)?;
        // Applied before its time-lock ended, or in the future.
        for created in [now, now + 7_200] {
            refused(
                &apply(&application_event(&harness, pending, 1, changed, created)).await?,
                StatusCode::BAD_REQUEST,
            )?;
        }

        // Once its time-lock ended it applies, screened when screening answers: a sanctions
        // list naming it now refuses it; a clear answer records the screening.
        sql::execute_for(
            pool,
            "UPDATE treasuries SET effective_at = now() - interval '10 minutes' WHERE id = $1",
            pending,
        )
        .await?;
        let event = application_event(&harness, pending, 1, changed, now - 60);
        harness.screening.answer(Some(true));
        refused(&apply(&event).await?, StatusCode::BAD_REQUEST)?;
        let status: Option<chrono::DateTime<Utc>> = sql::value_for(
            pool,
            "SELECT applied_at FROM treasuries WHERE id = $1",
            pending,
        )
        .await?;
        ensure!(status.is_none());
        harness.screening.answer(Some(false));
        let applied = apply(&event).await?;
        ensure!(applied.status == StatusCode::OK, "{}", applied.body);
        ensure!(applied.body["applied"] == true);
        let (applied_at, screened_now): (i64, bool) = sql::row_for(
            pool,
            "SELECT extract(epoch FROM applied_at)::bigint, \
                        screened_at > now() - interval '1 minute' \
                 FROM treasuries WHERE id = $1",
            pending,
        )
        .await?;
        ensure!(applied_at == now - 60 && screened_now);
        // Audited in the transaction that applied it, once.
        let audited: i64 = sql::value(
            pool,
            "SELECT count(*) FROM audit WHERE action = 'restore.treasury_apply'",
        )
        .await?;
        ensure!(audited == 1);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_time_lock_change_records_when_it_applied_not_when_its_pass_began() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let pending = seed::schedule_treasury(
            pool,
            harness.account.id,
            true,
            1,
            Address::repeat_byte(0xb5),
            Utc::now() - TimeDelta::hours(1),
        )
        .await?;
        let routes = Arc::new(
            topup::routes::RouteSet::new(vec![harness.route.clone()])
                .map_err(anyhow::Error::msg)?,
        );
        // A pass that began half an hour ago, screening a batch, reaches the change now.
        let pass_began = Utc::now() - TimeDelta::minutes(30);
        ensure!(topup::treasuries::apply_due(pool, &routes, &fakes::CLEAR, pass_began).await? == 1);
        let (applied_late, replaced_late): (bool, bool) = sqlx::query_as(
            "SELECT (SELECT applied_at > now() - interval '1 minute' FROM treasuries \
                         WHERE id = $1), \
                        (SELECT replaced_at > now() - interval '1 minute' FROM treasuries \
                         WHERE account_id = $2 AND replaced_at IS NOT NULL)",
        )
        .bind(pending)
        .bind(harness.account.id)
        .fetch_one(pool)
        .await?;
        ensure!(applied_late && replaced_late);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_replaced_treasury_is_a_lost_replacement_only_beside_its_lost_application() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let changed = Address::repeat_byte(0xb6);
        let pending = seed::schedule_treasury(
            pool,
            harness.account.id,
            true,
            1,
            changed,
            Utc::now() - TimeDelta::hours(1),
        )
        .await?;
        let former: Uuid = sql::value_for(
            pool,
            "SELECT id FROM treasuries WHERE account_id = $1 AND applied_at IS NOT NULL",
            harness.account.id,
        )
        .await?;
        harness.restore().await?;
        let object = |id: Uuid, address: Address, status: &str| {
            json!({
                "id": topup::ids::format(topup::ids::TREASURY, id),
                "status": status,
                "chain_id": 1,
                "address": format!("{address:#x}"),
            })
        };
        let verify = |treasuries: Vec<Value>| {
            let harness = &harness;
            async move {
                let answer = harness
                    .api
                    .admin_post(
                        "/v1/admin/restore/treasuries/verify",
                        &json!({
                            "account": harness.account_id(),
                            "livemode": true,
                            "treasuries": treasuries,
                            "reason": "treasury events",
                        }),
                    )
                    .await?
                    .ok()?;
                Ok::<_, anyhow::Error>(
                    answer["data"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|row| row["result"].as_str().unwrap_or_default().to_owned())
                        .collect::<Vec<_>>(),
                )
            }
        };
        let replaced = object(former, seed::FIXTURE_TREASURY, "replaced");
        // Beside its application, in either order.
        ensure!(
            verify(vec![replaced.clone(), object(pending, changed, "active")]).await?
                == ["replacement_lost", "application_lost"]
        );
        // Alone, beside the pending change received canceled, or beside another address
        // received active, it is not explained: `differs`.
        ensure!(verify(vec![replaced.clone()]).await? == ["differs"]);
        ensure!(
            verify(vec![replaced.clone(), object(pending, changed, "canceled")]).await?
                == ["differs", "cancellation_lost"]
        );
        ensure!(
            verify(vec![
                replaced,
                object(pending, Address::repeat_byte(0xb7), "active")
            ])
            .await?
                == ["differs", "differs"]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_treasury_change_on_a_chain_without_a_route_stays_pending() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let harness = Harness::new(database).await?;
        let changed = Address::repeat_byte(0xb8);
        let pending = seed::schedule_treasury(
            pool,
            harness.account.id,
            true,
            8453,
            changed,
            Utc::now() - TimeDelta::hours(1),
        )
        .await?;
        harness.restore().await?;
        harness.screening.answer(Some(false));
        let event = application_event(
            &harness,
            pending,
            8453,
            changed,
            Utc::now().timestamp() - 60,
        );
        harness
            .api
            .admin_post(
                "/v1/admin/restore/treasuries/apply",
                &json!({"delivery": harness.delivered(&event), "reason": "INC-1"}),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let applied: Option<chrono::DateTime<Utc>> = sql::value_for(
            pool,
            "SELECT applied_at FROM treasuries WHERE id = $1",
            pending,
        )
        .await?;
        ensure!(applied.is_none());
        Ok(())
    })
    .await
}
