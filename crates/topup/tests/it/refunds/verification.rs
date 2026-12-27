//! Refund transactions checked on chain.

use super::*;

#[tokio::test]
async fn a_refund_paid_from_the_address_treasury_succeeds_at_finality() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let other = Seller::on(&merchant.api.api, pool, "builder").await?;
        let deposit = merchant.rejected_deposit(150).await?;
        let other_deposit = other.rejected_deposit(150).await?;

        // Another account's deposit is unknown.
        merchant
            .request_refund(other_deposit, REFUND_DESTINATION, "100")
            .await?
            .expect(StatusCode::NOT_FOUND)?;

        // Each pause scope level holds new refunds.
        let customer: Uuid = sql::value_for(
            pool,
            "SELECT customer_id FROM deposits WHERE id = $1",
            deposit,
        )
        .await?;
        let paused = ["refunds".to_owned()];
        let ensure_paused = async || {
            let refused = merchant
                .request_refund(deposit, REFUND_DESTINATION, "100")
                .await?;
            refused.refused(StatusCode::BAD_REQUEST, "paused")
        };
        seed::set_customer_paused_scopes(pool, customer, &paused).await?;
        ensure_paused().await?;
        seed::set_customer_paused_scopes(pool, customer, &[]).await?;
        seed::set_account_paused_scopes(pool, merchant.account.id, &paused).await?;
        ensure_paused().await?;
        seed::set_account_paused_scopes(pool, merchant.account.id, &[]).await?;
        sql::execute(
            pool,
            "INSERT INTO route_pauses (route, paused_scopes) \
             VALUES ('phala-cloud-ethereum-pha-usd', ARRAY['refunds'])",
        )
        .await?;
        ensure_paused().await?;
        sql::execute(pool, "UPDATE route_pauses SET paused_scopes = '{}'").await?;

        let refund = merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .ok()?;
        ensure!(
            refund["object"] == "refund" && refund["status"] == "pending",
            "{refund}"
        );
        ensure!(refund["deposit"] == format!("dep_{}", deposit.simple()));
        ensure!(refund["amount_atomic"] == "100");
        ensure!(
            refund["treasury"] == format!("{FIXTURE_TREASURY:#x}"),
            "{refund}"
        );
        ensure!(refund["transaction_hash"].is_null() && refund["failure_reason"].is_null());
        let id = refund["id"].as_str().context("refund id")?.to_owned();
        let refund_uuid = refund_id(&id)?;

        // The refund is invisible to another account, whatever the action.
        for invisible in [
            other.get(&id).await?,
            other.mark_paid(&id, REFUND_TX).await?,
            other.cancel(&id).await?,
        ] {
            invisible.expect(StatusCode::NOT_FOUND)?;
        }

        let error = merchant
            .mark_paid(&id, "0xdd")
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(error["error"]["param"] == "transaction_hash", "{error}");

        let marked = merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(marked["status"] == "pending" && marked["transaction_hash"] == REFUND_TX);
        // The same transaction again is a no-op; another one is refused while it is verified.
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        merchant
            .mark_paid(&id, OTHER_TX)
            .await?
            .refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;

        let paying = payment(FIXTURE_TREASURY, 100, 7);
        let worker = test_worker(
            pool,
            vec![
                RefundReceipt::Pending { block_number: 101 },
                paying.clone(),
                paying.clone(),
            ],
            vec![
                paying.clone(),
                RefundReceipt::Finalized {
                    block_number: 90,
                    block_hash: B256::repeat_byte(0x0b),
                    succeeded: true,
                    transfers: vec![transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 100, 7)],
                },
                paying,
            ],
        );
        // Not final on provider A yet, then the providers disagree on its block: it waits.
        ensure!(worker.check_once().await? == Verification::Waiting);
        ensure!(worker.check_once().await? == Verification::Waiting);
        ensure!(refund_status(pool, refund_uuid).await? == "pending");
        ensure!(worker.check_once().await? == Verification::Succeeded);
        ensure!(worker.check_once().await? == Verification::Idle);

        let refund = merchant
            .api
            .get(&format!("/v1/refunds/{id}?expand[]=deposit"))
            .await?
            .ok()?;
        ensure!(
            refund["status"] == "succeeded" && refund["receipt_log_index"] == 7,
            "{refund}"
        );
        ensure!(
            refund["deposit"]["id"] == format!("dep_{}", deposit.simple()),
            "{refund}"
        );
        ensure!(
            refund["deposit"]["amount_refunded_atomic"] == "100",
            "{refund}"
        );
        ensure!(refund["deposit"]["refunded"] == false, "{refund}");
        let event = sql::row::<(Uuid, Uuid, Uuid)>(
            pool,
            "SELECT id, account_id, object_id FROM events WHERE type = 'deposit.refunded'",
        )
        .await?;
        ensure!(
            event
                == (
                    topup_core::identity::event_id("deposit.refunded", refund_uuid),
                    merchant.account.id,
                    deposit
                )
        );

        merchant
            .cancel(&id)
            .await?
            .refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn transfers_that_do_not_pay_the_refund_fail_it_and_release_the_reservation() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        // The account has since moved to another treasury; its older addresses still pay the
        // treasury they were issued for, and refunds of their deposits come from that one.
        let current_treasury = Address::repeat_byte(0x7c);
        seed::set_treasury(pool, merchant.account.id, true, 1, current_treasury).await?;

        let cases = [
            (
                "from the account's current treasury",
                payment(current_treasury, 100, 3),
                "sender_mismatch",
            ),
            (
                "to another address",
                finalized(vec![transfer(
                    FIXTURE_TREASURY,
                    "0x5555555555555555555555555555555555555555",
                    100,
                    3,
                )]),
                "destination_mismatch",
            ),
            (
                "one base unit short",
                payment(FIXTURE_TREASURY, 99, 3),
                "amount_mismatch",
            ),
            (
                "of another token",
                finalized(vec![RefundTransfer {
                    token: Address::repeat_byte(0x77),
                    ..transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 100, 3)
                }]),
                "transfer_not_found",
            ),
            (
                "reverted",
                RefundReceipt::Finalized {
                    block_number: 90,
                    block_hash: B256::repeat_byte(0x09),
                    succeeded: false,
                    transfers: Vec::new(),
                },
                "transaction_failed",
            ),
        ];
        let mut failed = Vec::new();
        for (name, receipt, reason) in cases {
            let deposit = merchant.rejected_deposit(100).await?;
            let id = merchant.refund(deposit, "100").await?;
            merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
            ensure!(
                verify(pool, receipt).await? == Verification::Failed,
                "{name}"
            );
            let refund = merchant.get(&id).await?.ok()?;
            ensure!(refund["status"] == "failed", "{name}: {refund}");
            ensure!(refund["failure_reason"] == reason, "{name}: {refund}");
            failed.push((id.clone(), reason));
            age_attachment(pool, &id).await?;
            // The failed refund no longer holds the deposit: the whole amount can be refunded.
            merchant.refund(deposit, "100").await?;
        }

        // Each failure sends one `refund.failed` about its refund, and a `refund.updated` with
        // the status it left.
        let events: Vec<(Uuid, String, String, Uuid)> = sqlx::query_as(
            "SELECT id, type, object_type, object_id FROM events WHERE type = 'refund.failed' \
             ORDER BY created, id",
        )
        .fetch_all(pool)
        .await?;
        ensure!(events.len() == failed.len(), "{events:?}");
        let updated: i64 = sql::value(
            pool,
            "SELECT count(*) FROM events WHERE type = 'refund.updated' \
             AND data -> 'previous_attributes' ->> 'status' = 'pending' \
             AND data -> 'object' ->> 'status' = 'failed'",
        )
        .await?;
        ensure!(usize::try_from(updated)? == failed.len());
        for (id, _) in &failed {
            let refund_uuid = refund_id(id)?;
            ensure!(
                events.contains(&(
                    topup_core::identity::event_id("refund.failed", refund_uuid),
                    "refund.failed".to_owned(),
                    "refund".to_owned(),
                    refund_uuid,
                )),
                "{id}: {events:?}"
            );
        }
        // Delivered through the outbox, `data.object` is the failed refund with its reason.
        let bodies: Vec<Value> = deliver_events(pool, merchant.account.id)
            .await?
            .into_iter()
            .filter(|body| body["type"] == "refund.failed")
            .collect();
        ensure!(bodies.len() == failed.len(), "{bodies:?}");
        for (id, reason) in &failed {
            let body = bodies
                .iter()
                .find(|body| body["data"]["object"]["id"] == id.as_str())
                .with_context(|| format!("no refund.failed for {id}"))?;
            ensure!(body["type"] == "refund.failed", "{body}");
            let refund = &body["data"]["object"];
            ensure!(
                refund["object"] == "refund" && refund["status"] == "failed",
                "{body}"
            );
            ensure!(refund["failure_reason"] == *reason, "{body}");
            ensure!(refund["transaction_hash"] == REFUND_TX, "{body}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_deposit_address_refund_is_paid_from_that_networks_own_treasury() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let customer = seed::customer(pool, merchant.account.id, true, "team-42").await?;
        // The customer's deposit address on chain 1 over the fixture treasury; the account then
        // moves chain 1 to another treasury, which supersedes that network with a forwarder over
        // the new one. Both are still credited.
        let chains = [ChainContracts::of(&routes::pha(), 1000)];
        let current_treasury = Address::repeat_byte(0x7c);
        let (issued, _) =
            deposit_addresses::create(pool, &merchant.account, &customer, &chains, None).await?;
        seed::set_treasury(pool, merchant.account.id, true, 1, current_treasury).await?;
        let (moved, _) =
            deposit_addresses::create(pool, &merchant.account, &customer, &chains, None).await?;
        ensure!(moved.id == issued.id);
        let [old_network] = issued.networks.as_slice() else {
            anyhow::bail!("one network: {issued:?}");
        };
        let [current_network] = moved.networks.as_slice() else {
            anyhow::bail!("one network: {moved:?}");
        };
        ensure!(old_network.treasury == FIXTURE_TREASURY);
        ensure!(current_network.treasury == current_treasury);
        ensure!(old_network.address != current_network.address);

        // A deposit to the superseded network is refunded from that network's treasury: a
        // payment from the account's current treasury fails it, and one from the old treasury
        // pays it.
        let to_old = merchant
            .rejected_deposit_to(old_network.address_id, 100)
            .await?;
        let refund = merchant
            .request_refund(to_old, REFUND_DESTINATION, "100")
            .await?
            .ok()?;
        ensure!(
            refund["treasury"] == format!("{FIXTURE_TREASURY:#x}"),
            "{refund}"
        );
        let id = refund["id"].as_str().context("refund id")?.to_owned();
        let receipt = payment(current_treasury, 100, 3);
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(verify(pool, receipt).await? == Verification::Failed);
        let failed = merchant.get(&id).await?.ok()?;
        ensure!(failed["failure_reason"] == "sender_mismatch", "{failed}");
        age_attachment(pool, &id).await?;

        let id = merchant.refund(to_old, "100").await?;
        let receipt = payment(FIXTURE_TREASURY, 100, 4);
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(verify(pool, receipt).await? == Verification::Succeeded);

        age_attachment(pool, &id).await?;

        // A deposit to the current network is refunded from the current treasury, and the old
        // treasury does not pay it.
        let to_current = merchant
            .rejected_deposit_to(current_network.address_id, 100)
            .await?;
        let refund = merchant
            .request_refund(to_current, REFUND_DESTINATION, "100")
            .await?
            .ok()?;
        ensure!(
            refund["treasury"] == format!("{current_treasury:#x}"),
            "{refund}"
        );
        let id = refund["id"].as_str().context("refund id")?.to_owned();
        let receipt = payment(FIXTURE_TREASURY, 100, 5);
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        let worker = test_worker(pool, vec![receipt.clone()], vec![receipt]);
        ensure!(worker.check_once().await? == Verification::Failed);
        age_attachment(pool, &id).await?;
        let id = merchant.refund(to_current, "100").await?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        ensure!(verify(pool, payment(current_treasury, 100, 6)).await? == Verification::Succeeded);
        Ok(())
    })
    .await
}

/// Two pending refunds attached to [`REFUND_TX`]: the first, of `amount`, names log 7, and the
/// second, of 100, names none.
async fn rivals(pool: &PgPool, amount: u64) -> Result<(Seller, String, String)> {
    let merchant = Seller::open(pool).await?;
    let first_deposit = merchant.rejected_deposit(amount).await?;
    let second_deposit = merchant.rejected_deposit(100).await?;
    let first = merchant.refund(first_deposit, &amount.to_string()).await?;
    let second = merchant.refund(second_deposit, "100").await?;
    let named = json!({"transaction_hash": REFUND_TX, "receipt_log_index": 7});
    merchant
        .api
        .post(&format!("/v1/refunds/{first}/mark_paid"), &named)
        .await?
        .ok()?;
    age_attachment(pool, &first).await?;
    // Naming a log another refund holds is refused at once.
    merchant
        .api
        .post(&format!("/v1/refunds/{second}/mark_paid"), &named)
        .await?
        .refused(StatusCode::BAD_REQUEST, "transfer_already_used")?;
    merchant.mark_paid(&second, REFUND_TX).await?.ok()?;
    Ok((merchant, first, second))
}

/// One verification pass of the refund `id` alone, in which both providers return `receipt`.
async fn verify_only(pool: &PgPool, id: &str, receipt: RefundReceipt) -> Result<Verification> {
    sql::execute_for(
        pool,
        "UPDATE refunds SET observed_block = 0, \
         next_check_at = now() + CASE WHEN id = $1 THEN interval '0' ELSE interval '1 day' END \
         WHERE status = 'pending'",
        refund_id(id)?,
    )
    .await?;
    let worker = test_worker(pool, vec![receipt.clone()], vec![receipt]);
    Ok(worker.inner.check_once().await?)
}

#[tokio::test]
async fn a_transfer_log_pays_only_one_refund() -> Result<()> {
    for named_first in [true, false] {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (merchant, first, second) = rivals(pool, 100).await?;
            let paying = payment(FIXTURE_TREASURY, 100, 7);
            if !named_first {
                // The only log that pays it is named by a refund still pending: it waits.
                ensure!(verify_only(pool, &second, paying.clone()).await? == Verification::Waiting);
            }
            ensure!(verify_only(pool, &first, paying.clone()).await? == Verification::Succeeded);
            ensure!(verify_only(pool, &second, paying).await? == Verification::Failed);
            let refund = merchant.get(&first).await?.ok()?;
            ensure!(
                refund["status"] == "succeeded" && refund["receipt_log_index"] == 7,
                "{refund}"
            );
            let refund = merchant.get(&second).await?.ok()?;
            ensure!(refund["status"] == "failed", "{refund}");
            ensure!(
                refund["failure_reason"] == "transfer_already_used",
                "{refund}"
            );
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_log_a_pending_refund_names_wrongly_still_pays_the_refund_it_matches() -> Result<()> {
    for named_first in [true, false] {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            // Log 7 pays 100, so the refund of 50 that names it fails.
            let (merchant, first, second) = rivals(pool, 50).await?;
            let paying = payment(FIXTURE_TREASURY, 100, 7);
            if !named_first {
                ensure!(verify_only(pool, &second, paying.clone()).await? == Verification::Waiting);
                let retried: bool = sql::value_for(
                    pool,
                    "SELECT status = 'pending' AND next_check_at <= now() + interval '1 hour' \
                     FROM refunds WHERE id = $1",
                    refund_id(&second)?,
                )
                .await?;
                ensure!(retried, "the refund is not checked again");
            }
            ensure!(verify_only(pool, &first, paying.clone()).await? == Verification::Failed);
            ensure!(verify_only(pool, &second, paying).await? == Verification::Succeeded);
            let refund = merchant.get(&first).await?.ok()?;
            ensure!(refund["failure_reason"] == "amount_mismatch", "{refund}");
            let refund = merchant.get(&second).await?.ok()?;
            ensure!(refund["receipt_log_index"] == 7, "{refund}");
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_free_log_pays_a_refund_before_one_a_pending_refund_names() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (merchant, _, second) = rivals(pool, 100).await?;
        let transfers = [7, 9].map(|log| transfer(FIXTURE_TREASURY, REFUND_DESTINATION, 100, log));
        let batch = finalized(transfers.to_vec());
        ensure!(verify_only(pool, &second, batch).await? == Verification::Succeeded);
        let refund = merchant.get(&second).await?.ok()?;
        ensure!(refund["receipt_log_index"] == 9, "{refund}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[tracing_test::traced_test]
async fn an_unseen_refund_alerts_after_a_day_and_cannot_be_refunded_twice() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        let id = merchant.refund(deposit, "100").await?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        let refund_uuid = refund_id(&id)?;
        let missing = || vec![RefundReceipt::Missing];

        // Unknown to both providers, and without a sender to prove it dropped: it waits.
        let worker = test_worker(pool, missing(), missing());
        ensure!(worker.check_once().await? == Verification::Waiting);
        ensure!(refund_status(pool, refund_uuid).await? == "pending");

        // A day after `mark_paid`, absence still cannot prove it will never pay.
        sql::execute_for(
            pool,
            "UPDATE refunds SET paid_at = now() - interval '25 hours' WHERE id = $1",
            refund_uuid,
        )
        .await?;
        let worker = test_worker(pool, missing(), missing());
        ensure!(worker.check_once().await? == Verification::Waiting);
        let refund = merchant.get(&id).await?.ok()?;
        ensure!(
            refund["status"] == "pending" && refund["failure_reason"].is_null(),
            "{refund}"
        );
        let evidence: Value = sql::value_for(
            pool,
            "SELECT confirmation_evidence FROM refunds WHERE id=$1",
            refund_uuid,
        )
        .await?;
        ensure!(evidence["result"] == "not_found_overdue", "{evidence}");
        ensure!(
            logs_contain("TopupRefundProgressAge"),
            "missing timeout alert"
        );
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM events WHERE type = 'refund.failed'"
            )
            .await?
                == 0,
            "absence emitted a failure event"
        );
        merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        merchant
            .cancel(&id)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        // The original payout can still arrive later and must resolve the same reservation.
        ensure!(verify(pool, payment(FIXTURE_TREASURY, 100, 0)).await? == Verification::Succeeded);
        ensure!(refund_status(pool, refund_uuid).await? == "succeeded");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn evm_reader_reads_every_transfer_only_at_finality_and_times_out() -> Result<()> {
    support::with_database(async |database| {
        seed::checkpoint(&database.app_pool, 1, 100, Utc::now()).await?;
        let node = Server::start(
            Router::new()
                .route("/", post(refund_rpc))
                .route("/hang", post(std::future::pending::<Json<Value>>)),
        )
        .await?;
        let reader =
            EvmRefundChainReader::new(BTreeMap::from([(1, Arc::new(EvmClient::new(&node.url)?))]));
        let token = routes::pha().asset.contract;
        // Scenario 1 transfers another token, 4 is above `finalized`, 5 reverted.
        for scenario in [1_u64, 2, 3, 5] {
            let receipt = reader
                .receipt(1, B256::from(U256::from(scenario)), 100)
                .await?;
            let RefundReceipt::Finalized {
                block_number,
                succeeded,
                transfers,
                ..
            } = receipt
            else {
                anyhow::bail!("scenario {scenario}: expected a finalized receipt");
            };
            ensure!(block_number == 90 && succeeded == (scenario != 5));
            let [transfer] = transfers.as_slice() else {
                anyhow::bail!("scenario {scenario}: expected one transfer");
            };
            // The log's position in its receipt, not its block-wide `logIndex` (7).
            ensure!(transfer.receipt_log_index == 0 && transfer.amount == U256::from(100_u64));
            ensure!((transfer.token == token) == (scenario != 1));
        }
        ensure!(
            reader
                .receipt(1, B256::from(U256::from(4_u64)), 100)
                .await?
                == RefundReceipt::Pending { block_number: 101 }
        );
        ensure!(
            reader
                .receipt(1, B256::from(U256::from(7_u64)), 100)
                .await?
                == RefundReceipt::Missing
        );
        ensure!(
            reader.origin(1, B256::from(U256::from(2_u64))).await?
                == Some((Address::from_str(REFUND_SENDER)?, 5))
        );
        ensure!(
            reader
                .origin(1, B256::from(U256::from(7_u64)))
                .await?
                .is_none()
        );
        ensure!(
            matches!(
                reader.origin(1, B256::from(U256::from(6_u64))).await,
                Err(RefundReadError::Rpc("transaction fetch"))
            ),
            "an origin from another transaction was accepted"
        );
        let hanging = EvmRefundChainReader::new(BTreeMap::from([(
            1,
            Arc::new(EvmClient::with_timeout(
                &format!("{}/hang", node.url),
                StdDuration::from_millis(50),
            )?),
        )]));
        ensure!(matches!(
            hanging.receipt(1, B256::from(U256::from(6_u64)), 100).await,
            Err(RefundReadError::Rpc("transaction receipt fetch"))
        ));
        ensure!(matches!(
            reader.receipt(2, B256::ZERO, 100).await,
            Err(RefundReadError::UnknownChain(2))
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn worker_shutdown_cancels_a_hung_read() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        let id = merchant.refund(deposit, "100").await?;
        merchant.mark_paid(&id, REFUND_TX).await?.ok()?;
        let started = Arc::new(Notify::new());
        let worker = RefundVerificationWorker::new(
            pool.clone(),
            Arc::default(),
            HangingReader {
                started: Arc::clone(&started),
            },
            HangingReader {
                started: Arc::new(Notify::new()),
            },
            RefundVerificationConfig {
                poll_interval: StdDuration::from_secs(60),
                observe_timeout: StdDuration::from_secs(60),
            },
            test_heads(100),
        );
        let cancellation = CancellationToken::new();
        let child = cancellation.clone();
        let task = tokio::spawn(async move { worker.run(child).await });
        started.notified().await;
        cancellation.cancel();
        tokio::time::timeout(StdDuration::from_millis(100), task).await??;
        Ok(())
    })
    .await
}

struct HangingReader {
    started: Arc<Notify>,
}

#[async_trait]
impl RefundChainReader for HangingReader {
    async fn receipt_block(&self, _: u64, _: B256) -> Result<Option<u64>, RefundReadError> {
        self.started.notify_one();
        std::future::pending().await
    }

    async fn receipt(
        &self,
        _chain_id: u64,
        _tx_hash: B256,
        _checkpoint: u64,
    ) -> Result<RefundReceipt, RefundReadError> {
        self.started.notify_one();
        std::future::pending().await
    }

    async fn origin(
        &self,
        _chain_id: u64,
        _tx_hash: B256,
    ) -> Result<Option<(Address, u64)>, RefundReadError> {
        std::future::pending().await
    }
}

/// Delivers every pending event of `account_id` to a local receiver and returns the bodies.
async fn deliver_events(pool: &PgPool, account_id: Uuid) -> Result<Vec<Value>> {
    let received = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    let receiver = Server::start(Router::new().route(
        "/",
        post(move |Json(body): Json<Value>| {
            let sink = Arc::clone(&sink);
            async move {
                sink.lock().expect("receiver lock").push(body);
                StatusCode::OK
            }
        }),
    ))
    .await?;
    sqlx::query("UPDATE webhook_endpoints SET url = $2 WHERE account_id = $1")
        .bind(account_id)
        .bind(&receiver.url)
        .execute(pool)
        .await?;
    let worker = DeliveryWorker::new(
        pool.clone(),
        Arc::new(WebhookSigner(SigningKey::from_bytes(&[11; 32]))),
        true,
        DeliveryConfig {
            request_timeout: StdDuration::from_secs(2),
            claim_lease: StdDuration::from_secs(30),
            poll_interval: StdDuration::from_millis(10),
            response_body_limit: 16,
            age_alert_threshold: StdDuration::from_secs(60),
            ..DeliveryConfig::default()
        },
    )?;
    for _ in 0..20 {
        if worker.run_once().await? == 0 {
            break;
        }
    }
    let bodies = received.lock().expect("receiver lock").clone();
    Ok(bodies)
}

struct WebhookSigner(SigningKey);

/// Signs with one key whatever the account; this receiver does not verify signatures.
impl topup_core::Signer for WebhookSigner {
    async fn sign_webhook(
        &self,
        _key: &topup_core::WebhookKeyId,
        content: &[u8],
    ) -> Result<topup_core::Ed25519Signature, topup_core::SignerError> {
        use ed25519_dalek::Signer as _;
        Ok(topup_core::Ed25519Signature(
            self.0.sign(content).to_bytes(),
        ))
    }

    async fn webhook_public_key(
        &self,
        _key: &topup_core::WebhookKeyId,
    ) -> Result<topup_core::Ed25519PublicKey, topup_core::SignerError> {
        Ok(topup_core::Ed25519PublicKey(
            self.0.verifying_key().to_bytes(),
        ))
    }
}
