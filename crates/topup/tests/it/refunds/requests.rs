//! The merchant's refund requests, their amounts, cancellation and lists.

use super::*;

#[tokio::test]
async fn a_missing_bound_route_version_never_uses_the_current_refund_floor() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant
            .deposit(
                100,
                DepositState::Rejected,
                Some(RejectReason::AssetNotAccepted),
            )
            .await?;
        let mut current = routes::pha();
        current.version = 2;
        current.merchant.min_refund_atomic = topup_core::route::Bounded::at(atomic(1));
        let routes =
            topup::routes::RouteSet::new(vec![current.clone()]).map_err(anyhow::Error::msg)?;
        let error = topup::payment_config::refund_floor(
            &mut *pool.acquire().await?,
            &routes,
            deposit,
            &current,
        )
        .await
        .expect_err("a missing bound version must fail closed");
        ensure!(
            error.to_string().contains("version 1 is not loaded"),
            "{error}"
        );
        let merchant = merchant.through(refund_state(pool, vec![current]));
        let error = merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .refused(StatusCode::INTERNAL_SERVER_ERROR, "internal_error")?;
        ensure!(!error.to_string().contains("version 1"));
        ensure!(sql::count(pool, "SELECT count(*) FROM refunds").await? == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_refused_or_repeated_refund_call_holds_no_lock_once_it_answers() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(150).await?;
        // Connected, and each probe prepared, up front: a probe right after a response is then a
        // single round trip, which reaches the server before a dropped transaction's queued
        // rollback would.
        let mut probe = sqlx::PgConnection::connect(&database.app_url).await?;
        ensure!(unlocked(&mut probe, DEPOSIT_ROW, deposit).await?);

        merchant
            .request_refund(deposit, REFUND_DESTINATION, "151")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        ensure!(
            unlocked(&mut probe, DEPOSIT_ROW, deposit).await?,
            "a refused refund request left its deposit locked"
        );

        let id = merchant.refund(deposit, "100").await?;
        let refund_uuid = refund_id(&id)?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(unlocked(&mut probe, REFUND_ROW, refund_uuid).await?);
        for call in [
            "repeated mark_paid",
            "mark_paid with another transaction",
            "cancel",
        ] {
            let (answer, expected) = match call {
                "repeated mark_paid" => (merchant.mark_paid(&id, REFUND_TX).await?, StatusCode::OK),
                "cancel" => (merchant.cancel(&id).await?, StatusCode::BAD_REQUEST),
                _ => (
                    merchant.mark_paid(&id, OTHER_TX).await?,
                    StatusCode::BAD_REQUEST,
                ),
            };
            ensure!(
                unlocked(&mut probe, REFUND_ROW, refund_uuid).await?,
                "a {call} left the refund locked"
            );
            answer.expect(expected)?;
        }
        // So the verification worker, which skips locked refunds, claims it straight away.
        let not_final = RefundReceipt::Pending { block_number: 101 };
        ensure!(verify(pool, not_final).await? == Verification::Waiting);
        Ok(())
    })
    .await
}

const DEPOSIT_ROW: &str = "SELECT id FROM deposits WHERE id = $1 FOR UPDATE SKIP LOCKED";

const REFUND_ROW: &str = "SELECT id FROM refunds WHERE id = $1 FOR UPDATE SKIP LOCKED";

/// Whether no other transaction holds row `id`, taken as the workers take rows: `FOR UPDATE SKIP
/// LOCKED`, which returns nothing for a locked row.
async fn unlocked(probe: &mut sqlx::PgConnection, query: &'static str, id: Uuid) -> Result<bool> {
    let row: Option<Uuid> = sqlx::query_scalar(query)
        .bind(id)
        .fetch_optional(&mut *probe)
        .await?;
    Ok(row == Some(id))
}

#[tokio::test]
async fn only_an_unpaid_refund_is_canceled_and_missing_receipts_keep_the_reservation() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(150).await?;
        let first = merchant.refund(deposit, "100").await?;
        // A pending refund reserves its amount.
        let error = merchant
            .request_refund(deposit, REFUND_DESTINATION, "60")
            .await?
            .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;
        ensure!(error["param"] == "amount_atomic", "{error}");

        for _ in 0..2 {
            let canceled = merchant.cancel(&first).await?.ok()?;
            ensure!(canceled["status"] == "canceled", "{canceled}");
        }
        merchant
            .mark_paid(&first, REFUND_TX)
            .await?
            .refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;

        // Once marked paid, a refund cannot be canceled: its transaction could still pay it, and
        // a new refund would pay the deposit back twice. It keeps its reservation.
        let second = merchant.refund(deposit, "150").await?;
        merchant.mark_paid(&second, REFUND_TX).await?.ok()?;
        merchant
            .cancel(&second)
            .await?
            .refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;
        merchant
            .request_refund(deposit, REFUND_DESTINATION, "1")
            .await?
            .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;

        // Missing receipts cannot prove a drop, even after a sender and nonce were recorded.
        // Keep the reservation: a replacement may increment the nonce without paying a refund.
        let sender = Address::repeat_byte(0x5e);
        let missing = || vec![RefundReceipt::Missing];
        let worker = test_worker_with(pool, missing(), missing(), Some((sender, 7)));
        ensure!(worker.check_once().await? == Verification::Waiting);
        let second_id = refund_id(&second)?;
        ensure!(refund_status(pool, second_id).await? == "pending");
        let origin: (Option<String>, Option<String>) = sql::row_for(
            pool,
            "SELECT tx_from, tx_nonce::text FROM refunds WHERE id = $1",
            second_id,
        )
        .await?;
        ensure!(origin == (Some(format!("{sender:#x}")), Some("7".to_owned())));
        // Losing the transaction after its origin was recorded still cannot release funds.
        let worker = test_worker_with(pool, missing(), missing(), None);
        ensure!(worker.check_once().await? == Verification::Waiting);
        let dropped = merchant.get(&second).await?.ok()?;
        ensure!(
            dropped["status"] == "pending" && dropped["failure_reason"].is_null(),
            "{dropped}"
        );
        merchant
            .request_refund(deposit, REFUND_DESTINATION, "1")
            .await?
            .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;
        // The list pages newest first and filters by deposit and status.
        let deposit_id = format!("dep_{}", deposit.simple());
        let list = merchant
            .api
            .get(&format!("/v1/refunds?deposit={deposit_id}"))
            .await?
            .ok()?;
        let ids: Vec<&str> = list["data"]
            .as_array()
            .context("data")?
            .iter()
            .filter_map(|refund| refund["id"].as_str())
            .collect();
        ensure!(ids == [second.as_str(), first.as_str()], "{list}");
        let canceled = merchant
            .api
            .get("/v1/refunds?status=canceled&limit=1")
            .await?
            .ok()?;
        ensure!(canceled["has_more"] == false && canceled["data"][0]["id"] == first);
        let failed = merchant.api.get("/v1/refunds?status=failed").await?.ok()?;
        ensure!(
            failed["has_more"] == false && failed["data"] == json!([]),
            "{failed}"
        );
        merchant
            .api
            .get("/v1/refunds?status=done")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let actions: Vec<String> = sqlx::query_scalar(
            "SELECT action FROM audit WHERE action LIKE 'refund_%' ORDER BY created_at, action",
        )
        .fetch_all(pool)
        .await?;
        ensure!(
            actions
                .iter()
                .filter(|action| *action == "refund.cancel")
                .count()
                == 1
        );
        ensure!(
            actions
                .iter()
                .filter(|action| *action == "refund.mark_paid")
                .count()
                == 1
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refunds_take_back_the_credit_pro_rata_in_each_deposit_snapshot() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let client_reads = Arc::new(ClientReadLimiter::default());
        let api = Api::new(AppState {
            client_reads: Arc::clone(&client_reads),
            ..refund_state(pool, vec![routes::pha()])
        });
        let merchant = Seller::on(&api, pool, "phala-cloud").await?;
        let deposit = merchant.deposit(300, DepositState::Credited, None).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET credit_minor = 1000 WHERE id = $1",
            deposit,
        )
        .await?;

        // A third of the tokens takes back a third of the credit, rounded down: 333 of 1000.
        let first = merchant.refund(deposit, "100").await?;
        merchant.mark_paid(&first, REFUND_TX).await?.ok()?;
        ensure!(verify(pool, payment(FIXTURE_TREASURY, 100, 0)).await? == Verification::Succeeded);
        // The payer's view of the deposit's quote still states what the payment credited: a
        // refund takes credit back in the merchant's ledger, it does not change the credit.
        let quote: Uuid = sql::value_for(
            pool,
            "SELECT address.quote_id FROM deposits AS deposit \
             JOIN addresses AS address ON address.id = deposit.address_id WHERE deposit.id = $1",
            deposit,
        )
        .await?;
        let secret = support::issue_client_secret(pool, &client_reads, quote).await?;
        let view = support::client_quote(&api, &secret).await?;
        ensure!(
            view["payment_status"] == "credited" && view["amount_credited"] == 1000,
            "{view}"
        );
        age_attachment(pool, &first).await?;
        // The rest, paid by a second log of the same transaction, takes back all of it.
        let second = merchant.refund(deposit, "200").await?;
        merchant.mark_paid(&second, REFUND_TX).await?.ok()?;
        let both = finalized(vec![
            transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 100, 0),
            transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 200, 1),
        ]);
        ensure!(verify(pool, both).await? == Verification::Succeeded);

        // Each `deposit.refunded` carries the cumulative amounts at its refund.
        let snapshots: Vec<Value> = sqlx::query_scalar(
            "SELECT data -> 'object' FROM events WHERE type = 'deposit.refunded' \
             ORDER BY created, id",
        )
        .fetch_all(pool)
        .await?;
        let mut cumulative: Vec<(Value, Value, Value)> = snapshots
            .iter()
            .map(|deposit| {
                (
                    deposit["amount_refunded_atomic"].clone(),
                    deposit["amount_refunded"].clone(),
                    deposit["amount_reversed"].clone(),
                )
            })
            .collect();
        cumulative.sort_by_key(|(atomic, _, _)| atomic.to_string());
        ensure!(
            cumulative
                == [
                    (json!("100"), json!(333), json!(0)),
                    (json!("300"), json!(1000), json!(0)),
                ],
            "{snapshots:?}"
        );
        let current = merchant
            .api
            .get(&format!("/v1/deposits/dep_{}", deposit.simple()))
            .await?
            .ok()?;
        ensure!(
            current["amount"] == 1000
                && current["amount_refunded"] == 1000
                && current["refunded"] == true,
            "{current}"
        );
        let view = support::client_quote(&api, &secret).await?;
        ensure!(
            view["payment_status"] == "credited" && view["amount_credited"] == current["amount"],
            "{view}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn only_a_refundable_deposit_to_a_screened_destination_is_refunded() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;

        let error = merchant
            .request_refund(deposit, SANCTIONED, "100")
            .await?
            .refused(StatusCode::BAD_REQUEST, "destination_sanctioned")?;
        ensure!(error["param"] == "destination_address", "{error}");
        // Screening that cannot answer refuses too, for a retry.
        let unscreened = merchant.through(AppState {
            screening: Arc::new(StaticScreener::Unavailable),
            ..refund_state(pool, vec![routes::pha()])
        });
        unscreened
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?;
        ensure!(sql::count(pool, "SELECT count(*) FROM refunds").await? == 0);

        // Not refundable: a deposit still in the pipeline, and sanctioned funds.
        let detected = merchant.deposit(100, DepositState::Detected, None).await?;
        let sanctioned = merchant
            .deposit(100, DepositState::Rejected, Some(RejectReason::Sanctioned))
            .await?;
        for deposit in [detected, sanctioned] {
            merchant
                .request_refund(deposit, REFUND_DESTINATION, "100")
                .await?
                .refused(StatusCode::BAD_REQUEST, "deposit_not_refundable")?;
        }
        // A credited deposit the merchant chooses to refund.
        let credited = merchant.deposit(100, DepositState::Credited, None).await?;
        merchant.refund(credited, "100").await?;
        Ok(())
    })
    .await
}

/// The dust floor of a deposit its binding does not accept is the default of the route version
/// it was recorded on, so raising the default later never strands it (design §9).
#[tokio::test]
async fn a_raised_refund_floor_does_not_strand_a_deposit_recorded_before() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        // The account accepts nothing: the deposit is `asset_not_accepted` on version 1, whose
        // floor of 20 its 100 clears.
        let merchant = Seller::open(pool).await?;
        let deposit = merchant
            .deposit(
                100,
                DepositState::Rejected,
                Some(RejectReason::AssetNotAccepted),
            )
            .await?;
        // Version 2 raises the default floor past the deposit.
        let mut raised = routes::pha();
        raised.version = 2;
        raised.merchant.min_refund_atomic = topup_core::route::Bounded::at(atomic(1_000));
        let merchant = merchant.through(refund_state(pool, vec![routes::pha(), raised]));
        merchant.refund(deposit, "100").await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_deposit_that_could_still_be_reversed_is_not_refunded() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        sql::execute_for(
            pool,
            "UPDATE deposits SET final_at = NULL WHERE id = $1",
            deposit,
        )
        .await?;
        let refused = merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?;
        refused.refused(StatusCode::BAD_REQUEST, "deposit_not_final")?;

        sql::execute_for(
            pool,
            "UPDATE deposits SET final_at = now() WHERE id = $1",
            deposit,
        )
        .await?;
        merchant.refund(deposit, "100").await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn refund_idempotency_keys_replay_and_refuse_other_parameters() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(150).await?;
        let request = |body: &Value| merchant.api.post_keyed("/v1/refunds", body, "\"refund-1\"");
        // Without an amount the whole unrefunded remainder is requested.
        let mut body = json!({
            "deposit": format!("dep_{}", deposit.simple()),
            "destination_address": REFUND_DESTINATION,
        });
        let first = request(&body).await?.ok()?;
        ensure!(first["amount_atomic"] == "150", "{first}");
        let repeat = request(&body).await?;
        ensure!(repeat.replayed());
        ensure!(repeat.body == first);
        body["destination_address"] = json!("0x6666666666666666666666666666666666666666");
        body["amount_atomic"] = json!("150");
        let other = request(&body).await?.expect(StatusCode::BAD_REQUEST)?;
        ensure!(other.body["error"]["type"] == "idempotency_error");
        ensure!(sql::count(pool, "SELECT count(*) FROM refunds").await? == 1);
        Ok(())
    })
    .await
}

/// Batched refund pages preserve both cursor directions and filters, with the same objects
/// returned by individual reads, including when creation timestamps tie.
#[tokio::test]
async fn refund_lists_page_with_stripe_cursors_and_match_individual_reads() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        let api = Api::new(refund_state(pool, vec![routes::pha()]));
        let merchant = Seller::on(&api, pool, "refund-pages").await?;
        let first = merchant.rejected_deposit(100).await?;
        let second = merchant.rejected_deposit(100).await?;
        let base = Utc::now() - Duration::hours(1);
        let mut refunds = Vec::new();
        for number in 1..=12 {
            for deposit in [first, second] {
                let id = merchant.refund(deposit, &number.to_string()).await?;
                let refund_status = if number % 2 == 0 {
                    "pending"
                } else {
                    merchant.cancel(&id).await?.ok()?;
                    "canceled"
                };
                let created_at = base + Duration::seconds(number / 2);
                let uuid = refund_id(&id)?;
                sqlx::query("UPDATE refunds SET created_at = $2, metadata = $3 WHERE id = $1")
                    .bind(uuid)
                    .bind(created_at)
                    .bind(json!({"number": number.to_string(), "deposit": deposit.to_string()}))
                    .execute(pool)
                    .await?;
                let object = merchant.get(&id).await?.ok()?;
                ensure!(object["status"] == refund_status, "{object}");
                refunds.push((created_at, uuid, deposit, refund_status, object));
            }
        }
        refunds.sort_by_key(|refund| std::cmp::Reverse((refund.0, refund.1)));

        for deposit in [None, Some(first), Some(second)] {
            for refund_status in [None, Some("pending"), Some("canceled")] {
                let expected: Vec<Value> = refunds
                    .iter()
                    .filter(|(_, _, row_deposit, row_status, _)| {
                        deposit.is_none_or(|deposit| deposit == *row_deposit)
                            && refund_status.is_none_or(|status| status == *row_status)
                    })
                    .map(|(_, _, _, _, object)| object.clone())
                    .collect();
                let pages = expected.len().div_ceil(2);
                ensure!(pages >= 3);
                let mut query = "limit=2".to_owned();
                if let Some(deposit) = deposit {
                    query.push_str(&format!("&deposit=dep_{}", deposit.simple()));
                }
                if let Some(status) = refund_status {
                    query.push_str(&format!("&status={status}"));
                }
                // Each scenario gets a fresh request limiter so elapsed time does not
                // determine whether the pagination checks reach the API.
                let merchant = merchant.through(refund_state(pool, vec![routes::pha()]));
                let mut cursor = None;
                let mut forward = Vec::new();
                let mut last_page = Vec::new();
                for page_number in 0..pages {
                    let mut path = format!("/v1/refunds?{query}");
                    if let Some(id) = &cursor {
                        path.push_str(&format!("&starting_after={id}"));
                    }
                    let page = merchant.api.get(&path).await?.ok()?;
                    ensure!(page["object"] == "list" && page["url"] == "/v1/refunds");
                    ensure!(
                        page["has_more"] == (page_number + 1 < pages),
                        "{path}: {page}"
                    );
                    let data = page["data"].as_array().context("refund page data")?;
                    ensure!(data.len() == 2, "{path}: {page}");
                    cursor = Some(
                        data.last().context("last refund")?["id"]
                            .as_str()
                            .context("refund id")?
                            .to_owned(),
                    );
                    forward.extend(data.iter().cloned());
                    last_page = data.clone();
                }
                ensure!(
                    forward == expected,
                    "forward order or GET objects differ: {query}"
                );

                // Walk from the final forward page back to the newest page. Each
                // ending_before page stays newest first and is prepended to the result.
                let mut backward = last_page;
                for page_number in 1..pages {
                    let cursor = backward.first().context("first refund")?["id"]
                        .as_str()
                        .context("refund id")?;
                    let path = format!("/v1/refunds?{query}&ending_before={cursor}");
                    let page = merchant.api.get(&path).await?.ok()?;
                    ensure!(
                        page["has_more"] == (page_number + 1 < pages),
                        "{path}: {page}"
                    );
                    let mut data = page["data"].as_array().context("refund page data")?.clone();
                    ensure!(data.len() == 2, "{path}: {page}");
                    data.extend(backward);
                    backward = data;
                }
                ensure!(
                    backward == expected,
                    "backward order or GET objects differ: {query}"
                );
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn deposit_lists_page_with_stripe_cursors() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        seed_same_address_deposits(pool, merchant.account.id, 52).await?;
        let list = |query: &str| merchant.api.get(&format!("/v1/deposits{query}"));
        let ids = |page: &Value| -> Result<Vec<String>> {
            page["data"]
                .as_array()
                .with_context(|| format!("no data in {page}"))?
                .iter()
                .map(|deposit| deposit["id"].as_str().map(str::to_owned).context("id"))
                .collect()
        };

        let first = list("?limit=50").await?.ok()?;
        ensure!(first["object"] == "list" && first["url"] == "/v1/deposits");
        ensure!(first["has_more"] == true);
        let first_ids = ids(&first)?;
        ensure!(first_ids.len() == 50);
        let last = first_ids.last().context("last")?;
        let second = list(&format!("?limit=50&starting_after={last}"))
            .await?
            .ok()?;
        let second_ids = ids(&second)?;
        ensure!(second_ids.len() == 2 && second["has_more"] == false);
        ensure!(second_ids.iter().all(|id| !first_ids.contains(id)));
        // Paging back from the second page returns the end of the first, in the same order.
        let back = list(&format!("?limit=3&ending_before={}", second_ids[0]))
            .await?
            .ok()?;
        ensure!(ids(&back)? == first_ids[47..]);
        ensure!(back["has_more"] == true);
        let default = list("").await?.ok()?;
        ensure!(ids(&default)?.len() == 10);

        for (query, param) in [
            ("?limit=101", "limit"),
            ("?status=paid", "status"),
            ("?expand[]=quote", "expand"),
            ("?color=red", "color"),
        ] {
            let error = list(query).await?.expect(StatusCode::BAD_REQUEST)?.body;
            ensure!(error["error"]["param"] == param, "{query}: {error}");
        }
        Ok(())
    })
    .await
}

async fn seed_same_address_deposits(pool: &PgPool, product_id: Uuid, count: u64) -> Result<String> {
    let customer = seed::customer(pool, product_id, true, "support-pages").await?;
    let receiving = Address::from_str("0x5656565656565656565656565656565656565656")?;
    let address = seed::insert_address(
        pool,
        &NewAddress {
            salt: B256::from(U256::from(99_u64)),
            address: receiving,
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;
    for index in 1..=count {
        topup::db::insert_deposit(
            pool,
            &NewDeposit {
                tx_hash: B256::from(U256::from(index)),
                block_number: index,
                block_hash: B256::from(U256::from(index.checked_add(1).context("block hash")?)),
                from_address: Address::from_str("0x3333333333333333333333333333333333333333")?,
                amount_atomic: atomic(100),
                state: DepositState::Rejected,
                reason: Some(RejectReason::OutOfBounds),
                ..seed::new_deposit(address.id, 1)
            },
        )
        .await?;
    }
    Ok(format!("{receiving:#x}"))
}
