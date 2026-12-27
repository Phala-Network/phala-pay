//! The operator's nudge and daily report.

use super::*;

#[tokio::test]
async fn admin_nudge_reschedules_only_a_deposit_the_pump_claims() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let detected = merchant.deposit(100, DepositState::Detected, None).await?;
        let credited = merchant.deposit(100, DepositState::Credited, None).await?;
        let rejected = merchant.rejected_deposit(100).await?;
        sql::execute(
            pool,
            "UPDATE deposits SET next_attempt_at = now() + interval '1 day'",
        )
        .await?;
        let api = &merchant.api.api;
        let nudge =
            |id: String| api.admin_post(&format!("/v1/admin/deposits/{id}/nudge"), &Value::Null);

        // The deposit is named by its `dep_` id, the only form; a bare UUID names nothing.
        let id = format!("dep_{}", detected.simple());
        let nudged = nudge(id.clone()).await?.ok()?;
        ensure!(nudged["deposit_id"] == id, "{nudged}");
        nudge(detected.to_string())
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        let (state, due): (String, bool) = sql::row_for(
            pool,
            "SELECT state, next_attempt_at <= now() FROM deposits WHERE id = $1",
            detected,
        )
        .await?;
        ensure!(state == "detected" && due);

        // A credited deposit waits for its sweep and a rejected one is final: the pump claims
        // neither, so a nudge is refused rather than silently doing nothing.
        for (deposit, state) in [(credited, "credited"), (rejected, "rejected")] {
            let refused = nudge(format!("dep_{}", deposit.simple())).await?;
            let error = refused.refused(StatusCode::BAD_REQUEST, "deposit_unexpected_state")?;
            ensure!(
                error["message"]
                    .as_str()
                    .is_some_and(|message| message.contains(state)),
                "{error}"
            );
        }
        let audits: Vec<String> = sqlx::query_scalar(
            "SELECT subject FROM audit WHERE action = 'deposit_nudged' ORDER BY subject",
        )
        .fetch_all(pool)
        .await?;
        ensure!(
            audits == vec![format!("deposit:dep_{}", detected.simple())],
            "{audits:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn admin_daily_report_uses_seeded_integer_facts() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let rejected = merchant.rejected_deposit(100).await?;
        let unsupported = merchant.rejected_deposit(25).await?;
        let credited = merchant.deposit(200, DepositState::Credited, None).await?;
        sql::execute_for(
            pool,
            r#"
            UPDATE deposits
            SET route = NULL,
                route_version = NULL,
                reason = 'unsupported_asset',
                asset_contract = '0x7777777777777777777777777777777777777777'
            WHERE id = $1
            "#,
            unsupported,
        )
        .await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET next_attempt_at = now() + interval '1 day', created_at = \
            now() - interval '2 hours' WHERE id = ANY($1)",
            [rejected, credited],
        )
        .await?;
        // The credited deposit's fulfillment event is still waiting for the account's endpoint.
        sqlx::query(
            r#"
            WITH event AS (
                INSERT INTO events (id, account_id, livemode, type, object_type, object_id,
                                    created, actor, data)
                VALUES ($1, $2, true, 'deposit.credited', 'deposit', $3, now() - interval '1 hour',
                        'system',
                        '{"object": {"receipt_log_index": 0, "revision": 0,
                                     "block_hash": "0x", "block_time": 0}}')
                RETURNING id, account_id
            )
            INSERT INTO webhook_deliveries (event_id, endpoint_id, next_attempt_at)
            SELECT event.id, endpoint.id, now()
            FROM event
            JOIN webhook_endpoints AS endpoint ON endpoint.account_id = event.account_id
            "#,
        )
        .bind(Uuid::new_v4())
        .bind(merchant.account.id)
        .bind(credited)
        .execute(pool)
        .await?;
        // A merchant swept 120 of the route's token from the credited deposit's forwarder.
        sql::execute_for(
            pool,
            r#"
            INSERT INTO flushed
                (chain_id, tx_hash, log_index, address_id, token, treasury, amount_atomic,
                 block_number, block_hash)
            SELECT deposit.chain_id, '0x' || repeat('ab', 32), 0, deposit.address_id,
                   deposit.asset_contract, address.treasury, 120, deposit.block_number + 1,
                   '0x' || repeat('cd', 32)
            FROM deposits AS deposit
            JOIN addresses AS address ON address.id = deposit.address_id
            WHERE deposit.id = $1
            "#,
            credited,
        )
        .await?;
        seed_open_lock(pool, merchant.account.id).await?;
        seed_expired_lock(pool, merchant.account.id).await?;
        seed_refund_row(pool, rejected, 20).await?;
        // The report sums the open reserved locks, as lock creation would have reserved them.
        sql::execute(
            pool,
            "UPDATE quotes SET exposure_reserved = true WHERE expires_at > now()",
        )
        .await?;

        let report = merchant
            .api
            .api
            .admin_get("/v1/admin/reports/daily")
            .await?
            .ok()?;
        ensure!(report["exposure_minor"] == "50");
        let routes = report["routes"].as_array().context("report routes")?;
        let route = routes
            .iter()
            .find(|route| route["route"] == "phala-cloud-ethereum-pha-usd")
            .context("configured route report")?;
        ensure!(route["route"] == "phala-cloud-ethereum-pha-usd");
        // Forwarders hold deposits that are not reversed minus what finalized sweeps moved.
        ensure!(route["unflushed_balance_atomic"] == "180");
        ensure!(route["open_rate_lock_exposure_atomic"] == "50");
        ensure!(route["rejected_holds_atomic"] == "100");
        ensure!(route["deposits_by_state"]["rejected"] == 1);
        ensure!(route["deposits_by_state"]["credited"] == 1);
        ensure!(route["credited_undelivered"] == 1);
        ensure!(
            route["credited_undelivered_max_age_seconds"]
                .as_u64()
                .context("undelivered age")?
                >= 3_600
        );
        ensure!(route["refunds_by_status"]["pending"] == 1);
        ensure!(
            route["age_in_state_max_seconds"]["credited"]
                .as_u64()
                .context("credited age")?
                >= 7_000
        );
        ensure!(route.get("flush_planning").is_none());
        let unrouted = routes
            .iter()
            .find(|route| route["route"] == "unrouted:1:0x7777777777777777777777777777777777777777")
            .context("unrouted asset report")?;
        ensure!(unrouted["unflushed_balance_atomic"] == "25");
        ensure!(unrouted["rejected_holds_atomic"] == "25");
        ensure!(unrouted["deposits_by_state"]["rejected"] == 1);
        Ok(())
    })
    .await
}

async fn seed_refund_row(pool: &PgPool, deposit_id: Uuid, amount: u64) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO refunds (
            id, account_id, livemode, chain_id, deposit_id, amount_atomic, destination_address,
            status
        )
        SELECT $1, account_id, livemode, chain_id, id, $3::text::numeric, $4, 'pending'
        FROM deposits WHERE id = $2
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(deposit_id)
    .bind(amount.to_string())
    .bind(REFUND_DESTINATION)
    .execute(pool)
    .await?;
    Ok(())
}

async fn seed_open_lock(pool: &PgPool, product_id: Uuid) -> Result<()> {
    seed_lock(pool, product_id, "open-lock", 50, "1 hour").await
}

async fn seed_expired_lock(pool: &PgPool, product_id: Uuid) -> Result<()> {
    seed_lock(pool, product_id, "expired-lock", 70, "-1 hour").await
}

async fn seed_lock(
    pool: &PgPool,
    product_id: Uuid,
    external_id: &str,
    amount: u64,
    expiry: &str,
) -> Result<()> {
    let customer = seed::customer(pool, product_id, true, external_id).await?;
    let address = seed::insert_address(
        pool,
        &NewAddress {
            salt: B256::from(U256::from(Uuid::new_v4().as_u128())),
            address: Address::from_word(B256::from(U256::from(Uuid::new_v4().as_u128()))),
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;
    sqlx::query(
        r#"
        UPDATE quotes
        SET amount_atomic = $2::text::numeric, price_scaled = 100000000,
            credit_minor = $2::text::numeric, expires_at = now() + $3::text::interval,
            status = 'open', closed_at = NULL
        WHERE id = $1
        "#,
    )
    .bind(address.quote_id)
    .bind(amount.to_string())
    .bind(expiry)
    .execute(pool)
    .await?;
    Ok(())
}
