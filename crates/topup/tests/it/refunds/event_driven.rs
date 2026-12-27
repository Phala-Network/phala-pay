//! The schedule on which the worker reads refund transactions, counted in RPC calls.

use super::*;
use axum::extract::State;
use topup::scanner::FinalizedHeads;

#[derive(Clone, Default)]
struct Rpc {
    receipts: Arc<Mutex<BTreeMap<String, Value>>>,
    origins: Arc<Mutex<BTreeMap<String, (String, u64)>>>,
    unknown_origins: Arc<Mutex<std::collections::BTreeSet<String>>>,
    calls: Arc<Mutex<BTreeMap<String, usize>>>,
    by_hash: Arc<Mutex<BTreeMap<String, usize>>>,
}
impl Rpc {
    fn receipt(&self, hash: &str, block: u64, amount: u64) {
        let mut receipt = refund_receipt(hash);
        receipt["blockNumber"] = json!(format!("{block:#x}"));
        receipt["logs"][0]["data"] = json!(format!("0x{amount:064x}"));
        self.receipts
            .lock()
            .expect("receipts")
            .insert(hash.to_owned(), receipt);
    }
    /// Returns `hash` as sent by `sender` with `nonce`, not by [`REFUND_SENDER`] with 5.
    fn origin(&self, hash: &str, sender: &str, nonce: u64) {
        let origin = (sender.to_owned(), nonce);
        self.origins
            .lock()
            .expect("origins")
            .insert(hash.to_owned(), origin);
    }
    /// Stops returning the transaction `hash`, as a node does that evicted it.
    fn forget_origin(&self, hash: &str) {
        self.unknown_origins
            .lock()
            .expect("unknown origins")
            .insert(hash.to_owned());
    }
    fn recall_origins(&self) {
        self.unknown_origins
            .lock()
            .expect("unknown origins")
            .clear();
    }
    fn tx_calls(&self, hash: &str) -> usize {
        self.by_hash
            .lock()
            .expect("hash calls")
            .get(hash)
            .copied()
            .unwrap_or_default()
    }
    fn count(&self, method: &str) -> usize {
        self.calls
            .lock()
            .expect("calls")
            .get(method)
            .copied()
            .unwrap_or_default()
    }
    fn total(&self) -> usize {
        self.calls.lock().expect("calls").values().sum()
    }
}
async fn rpc(State(state): State<Rpc>, Json(request): Json<Value>) -> Json<Value> {
    let method = request["method"].as_str().unwrap_or_default().to_owned();
    *state
        .calls
        .lock()
        .expect("calls")
        .entry(method.clone())
        .or_default() += 1;
    if matches!(
        method.as_str(),
        "eth_getTransactionReceipt" | "eth_getTransactionByHash"
    ) {
        let hash = request["params"][0].as_str().unwrap_or_default().to_owned();
        *state
            .by_hash
            .lock()
            .expect("hash calls")
            .entry(hash)
            .or_default() += 1;
    }
    if method == "eth_getTransactionReceipt" {
        let hash = request["params"][0].as_str().unwrap_or_default();
        let result = state
            .receipts
            .lock()
            .expect("receipts")
            .get(hash)
            .cloned()
            .unwrap_or(Value::Null);
        return Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}));
    }
    let mut response = refund_rpc(Json(request.clone())).await.0;
    if method == "eth_getBlockByNumber" {
        response["result"]["number"] = request["params"][0].clone();
        response["result"]["hash"] = json!(format!("{:#x}", B256::from(U256::from(900_u64))));
    }
    if method == "eth_getTransactionByHash" {
        let hash = request["params"][0].as_str().unwrap_or_default();
        if state
            .unknown_origins
            .lock()
            .expect("unknown origins")
            .contains(hash)
        {
            response["result"] = Value::Null;
            return Json(response);
        }
        if let Some((sender, nonce)) = state.origins.lock().expect("origins").get(hash) {
            response["result"]["from"] = json!(sender);
            response["result"]["nonce"] = json!(format!("{nonce:#x}"));
        }
    }
    Json(response)
}
struct Endpoint {
    state: Rpc,
    reader: EvmRefundChainReader,
    _node: Server,
}
impl Endpoint {
    async fn start() -> Result<Self> {
        let state = Rpc::default();
        let api = Router::new().route("/", post(rpc));
        let node = Server::start(api.with_state(state.clone())).await?;
        let client = EvmClient::new(&node.url)?;
        Ok(Self {
            state,
            reader: EvmRefundChainReader::new(BTreeMap::from([(1, Arc::new(client))])),
            _node: node,
        })
    }
}
struct BorrowedReader<'a>(&'a EvmRefundChainReader);
// Borrow endpoints so their server lifetime spans the worker and every assertion.
#[async_trait]
impl RefundChainReader for BorrowedReader<'_> {
    async fn receipt_block(&self, c: u64, t: B256) -> Result<Option<u64>, RefundReadError> {
        self.0.receipt_block(c, t).await
    }
    async fn receipt(&self, c: u64, t: B256, b: u64) -> Result<RefundReceipt, RefundReadError> {
        self.0.receipt(c, t, b).await
    }
    async fn origin(&self, c: u64, t: B256) -> Result<Option<(Address, u64)>, RefundReadError> {
        self.0.origin(c, t).await
    }
}
fn worker<'a>(
    pool: &PgPool,
    a: &'a Endpoint,
    b: &'a Endpoint,
    heads: &FinalizedHeads,
) -> RefundVerificationWorker<BorrowedReader<'a>, BorrowedReader<'a>> {
    RefundVerificationWorker::new(
        pool.clone(),
        Arc::new(topup::routes::RouteSet::new(vec![routes::pha()]).expect("routes")),
        BorrowedReader(&a.reader),
        BorrowedReader(&b.reader),
        RefundVerificationConfig::default(),
        heads.clone(),
    )
}
async fn attached(pool: &PgPool) -> Result<(Seller, String, Uuid, chrono::DateTime<Utc>)> {
    attached_transaction(pool, REFUND_TX).await
}
async fn attached_transaction(
    pool: &PgPool,
    hash: &str,
) -> Result<(Seller, String, Uuid, chrono::DateTime<Utc>)> {
    let merchant = Seller::open(pool).await?;
    let deposit = merchant.rejected_deposit(100).await?;
    let id = merchant.refund(deposit, "100").await?;
    merchant.mark_paid(&id, hash).await?.ok()?;
    let uuid = refund_id(&id)?;
    let time = chrono::DateTime::from_timestamp(Utc::now().timestamp(), 0).context("clock")?;
    sqlx::query("UPDATE refunds SET paid_at=$2,next_check_at=$2 WHERE id=$1")
        .bind(uuid)
        .bind(time)
        .execute(pool)
        .await?;
    Ok((merchant, id, uuid, time))
}
/// How many requests of `method` each endpoint got.
fn counts(a: &Endpoint, b: &Endpoint, method: &str) -> (usize, usize) {
    (a.state.count(method), b.state.count(method))
}
async fn due_at(pool: &PgPool, id: Uuid, time: chrono::DateTime<Utc>) -> Result<()> {
    sqlx::query("UPDATE refunds SET next_check_at=$2 WHERE id=$1")
        .bind(id)
        .bind(time)
        .execute(pool)
        .await?;
    Ok(())
}
/// The sender and nonce recorded for the refund's transaction.
async fn recorded_origin(pool: &PgPool, id: Uuid) -> Result<(Option<String>, Option<String>)> {
    let origin = sqlx::query_as("SELECT tx_from,tx_nonce::text FROM refunds WHERE id=$1");
    Ok(origin.bind(id).fetch_one(pool).await?)
}
/// Names [`OTHER_TX`] as the replacement of the refund's transaction.
#[track_caller]
fn replace(merchant: &Seller, id: &str) -> impl Future<Output = Result<Answer>> + use<> {
    mark_replaced(merchant, id, REFUND_TX, OTHER_TX)
}
/// `mark_paid` of the refund `id` with `original` and its `replacement`.
#[track_caller]
fn mark_replaced(
    merchant: &Seller,
    id: &str,
    original: &str,
    replacement: &str,
) -> impl Future<Output = Result<Answer>> + use<> {
    let body = json!({
        "transaction_hash": original, "replacement_transaction_hash": replacement,
    });
    merchant
        .api
        .post(&format!("/v1/refunds/{id}/mark_paid"), &body)
}
async fn next(pool: &PgPool, id: Uuid) -> Result<chrono::DateTime<Utc>> {
    sql::value_for(pool, "SELECT next_check_at FROM refunds WHERE id=$1", id).await
}

#[tokio::test]
async fn typical_refund_waits_for_published_checkpoint_and_costs_seven_calls() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (_, _, id, time) = attached(pool).await?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        a.state.receipt(REFUND_TX, 90, 100);
        b.state.receipt(REFUND_TX, 90, 100);
        let heads = test_heads(89);
        let worker = worker(pool, &a, &b, &heads);
        ensure!(worker.check_once_at(time).await? == Verification::Waiting);
        ensure!(a.state.total() == 1 && b.state.total() == 0);
        for minute in [1, 2, 5, 10, 60] {
            ensure!(
                worker
                    .check_once_at(time + Duration::minutes(minute))
                    .await?
                    == Verification::Idle
            );
            ensure!(
                a.state.total() == 1 && b.state.total() == 0,
                "phase B performed RPC"
            );
        }
        heads.publish(
            1,
            topup_adapters::chain::evm::FinalizedHead { number: 90, time },
        );
        ensure!(
            worker.check_once_at(time + Duration::minutes(60)).await? == Verification::Succeeded
        );
        ensure!(a.state.total() == 4 && b.state.total() == 3);
        ensure!(
            counts(&a, &b, "eth_getBlockByNumber") == (1, 1),
            "checkpoint header was reread"
        );
        ensure!(refund_status(pool, id).await? == "succeeded");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn absent_receipts_use_sixty_calls_in_first_day_and_preserve_cadence_on_restart() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (_, _, id, time) = attached(pool).await?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        let heads = test_heads(100);
        let mut now = time;
        let mut ticks = Vec::new();
        while now < time + Duration::days(1) {
            // Reconstructing the worker simulates a restart: all cadence state is durable.
            let worker = worker(pool, &a, &b, &heads);
            ensure!(worker.check_once_at(now).await? == Verification::Waiting);
            ticks.push((now - time).num_minutes());
            now = next(pool, id).await?;
            ensure!(worker.check_once_at(now - Duration::seconds(1)).await? == Verification::Idle);
        }
        ensure!(ticks.starts_with(&[
            0, 1, 2, 5, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 180
        ]));
        ensure!(
            counts(&a, &b, "eth_getTransactionReceipt") == (37, 23),
            "read {}, verify {}",
            a.state.total(),
            b.state.total()
        );
        ensure!(
            counts(&a, &b, "eth_getTransactionByHash") == (1, 1)
                && a.state.count("eth_getBlockByNumber") == 0
        );
        let later = time + Duration::days(365);
        let worker = worker(pool, &a, &b, &heads);
        ensure!(worker.check_once_at(later).await? == Verification::Waiting);
        ensure!(worker.check_once_at(later + Duration::minutes(59)).await? == Verification::Idle);
        ensure!(worker.check_once_at(later + Duration::hours(6)).await? == Verification::Waiting);
        ensure!(refund_status(pool, id).await? == "pending");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn disagreeing_receipts_back_off_to_six_hours_and_cache_origin_once() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (_, _, id, time) = attached(pool).await?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        let heads = test_heads(100);
        a.state.receipt(REFUND_TX, 90, 100);
        b.state.receipt(REFUND_TX, 90, 101);
        let mut now = time;
        let mut checks = 0;
        while now < time + Duration::days(1) {
            let worker = worker(pool, &a, &b, &heads);
            ensure!(worker.check_once_at(now).await? == Verification::Waiting);
            checks += 1;
            let due = next(pool, id).await?;
            ensure!(
                due - now
                    == if checks == 1 {
                        Duration::minutes(10)
                    } else {
                        Duration::hours(1)
                    }
            );
            ensure!(worker.check_once_at(due - Duration::seconds(1)).await? == Verification::Idle);
            now = due;
        }
        ensure!(checks == 25 && a.state.total() == 52 && b.state.total() == 51);
        ensure!(a.state.total() <= 80 && b.state.total() <= 80);
        ensure!(counts(&a, &b, "eth_getTransactionByHash") == (1, 1));
        let worker = worker(pool, &a, &b, &heads);
        ensure!(worker.check_once_at(now).await? == Verification::Waiting);
        ensure!(next(pool, id).await? - now == Duration::hours(6));
        b.state.receipt(REFUND_TX, 90, 100);
        ensure!(worker.check_once_at(now + Duration::hours(6)).await? == Verification::Succeeded);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn late_inclusion_and_unknown_origin_stay_within_eighty_calls_per_endpoint() -> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (_, _, id, time) = attached(pool).await?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        let heads = test_heads(100);
        a.state.forget_origin(REFUND_TX);
        b.state.forget_origin(REFUND_TX);
        let worker = worker(pool, &a, &b, &heads);
        let mut now = time;
        while now < time + Duration::hours(2) {
            ensure!(worker.check_once_at(now).await? == Verification::Waiting);
            now = next(pool, id).await?;
        }
        a.state.receipt(REFUND_TX, 90, 100);
        b.state.receipt(REFUND_TX, 90, 101);
        while now < time + Duration::days(1) {
            ensure!(worker.check_once_at(now).await? == Verification::Waiting);
            now = next(pool, id).await?;
        }
        ensure!(
            a.state.total() <= 80 && b.state.total() <= 80,
            "read {}, verify {}",
            a.state.total(),
            b.state.total()
        );
        ensure!(counts(&a, &b, "eth_getTransactionByHash") == (4, 4));
        ensure!(refund_status(pool, id).await? == "pending");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hourly_verify_hint_survives_a_lagging_read_and_reorg_returns_to_checkpoint_wait()
-> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (_, _, id, time) = attached(pool).await?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        let heads = test_heads(89);
        b.state.receipt(REFUND_TX, 90, 100);
        let worker = worker(pool, &a, &b, &heads);
        let mut now = time;
        while now < time + Duration::hours(1) {
            ensure!(worker.check_once_at(now).await? == Verification::Waiting);
            now = next(pool, id).await?;
        }
        ensure!(b.state.count("eth_getTransactionReceipt") == 0);
        ensure!(worker.check_once_at(now).await? == Verification::Waiting);
        ensure!(
            b.state.count("eth_getTransactionReceipt") == 1,
            "verify did not discover the inclusion"
        );
        let count = (a.state.total(), b.state.total());
        ensure!(worker.check_once_at(now + Duration::minutes(10)).await? == Verification::Idle);
        ensure!(count == (a.state.total(), b.state.total()));
        // Both providers now have the receipt, moved by a reorg beyond the old checkpoint.
        a.state.receipt(REFUND_TX, 110, 100);
        b.state.receipt(REFUND_TX, 110, 100);
        heads.publish(
            1,
            topup_adapters::chain::evm::FinalizedHead { number: 100, time },
        );
        ensure!(worker.check_once_at(now + Duration::minutes(10)).await? == Verification::Waiting);
        let count = (a.state.total(), b.state.total());
        ensure!(worker.check_once_at(now + Duration::hours(2)).await? == Verification::Idle);
        ensure!(count == (a.state.total(), b.state.total()));
        heads.publish(
            1,
            topup_adapters::chain::evm::FinalizedHead { number: 110, time },
        );
        ensure!(worker.check_once_at(now + Duration::hours(2)).await? == Verification::Succeeded);
        ensure!(refund_status(pool, id).await? == "succeeded");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn captured_pending_origin_resolves_replacement_after_both_nodes_evict_original() -> Result<()>
{
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (merchant, id, uuid, time) = attached(pool).await?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        let heads = test_heads(100);
        let worker = worker(pool, &a, &b, &heads);
        ensure!(worker.check_once_at(time).await? == Verification::Waiting);
        let origin = recorded_origin(pool, uuid).await?;
        ensure!(origin == (Some(REFUND_SENDER.to_owned()), Some("5".to_owned())));
        for endpoint in [&a, &b] {
            endpoint.state.forget_origin(REFUND_TX);
            endpoint.state.receipt(OTHER_TX, 90, 0);
        }
        replace(&merchant, &id).await?.ok()?;
        ensure!(worker.check_once_at(time + Duration::minutes(1)).await? == Verification::Failed);
        ensure!(refund_status(pool, uuid).await? == "failed");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn signed_original_resolves_evicted_transaction_without_origin_rpc() -> Result<()> {
    use alloy_consensus::{SignableTransaction, TxEip7702, TxEnvelope};
    use alloy_eips::eip2718::Encodable2718;
    use alloy_signer::SignerSync;
    use alloy_signer_local::PrivateKeySigner;

    support::with_database(async |database| {
        let pool = &database.app_pool;
        let signer = PrivateKeySigner::from_bytes(&B256::repeat_byte(0x55))?;
        let transaction = TxEip7702 {
            chain_id: 1,
            nonce: 5,
            ..Default::default()
        };
        let signature = signer.sign_hash_sync(&transaction.signature_hash())?;
        let envelope: TxEnvelope = transaction.into_signed(signature).into();
        let hash = format!("{:#x}", envelope.tx_hash());
        let raw = format!("0x{}", hex::encode(envelope.encoded_2718()));
        let (merchant, id, uuid, time) = attached_transaction(pool, &hash).await?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        for endpoint in [&a, &b] {
            endpoint.state.forget_origin(&hash);
        }
        let heads = test_heads(100);
        let worker = worker(pool, &a, &b, &heads);
        for minute in [0, 10, 60, 120, 180] {
            ensure!(
                worker
                    .check_once_at(time + Duration::minutes(minute))
                    .await?
                    == Verification::Waiting
            );
        }
        ensure!(counts(&a, &b, "eth_getTransactionByHash") == (3, 3));
        let origin: Option<String> =
            sql::value_for(pool, "SELECT tx_from FROM refunds WHERE id=$1", uuid).await?;
        ensure!(origin.is_none());
        let path = format!("/v1/refunds/{id}/mark_paid");
        for bad in ["0xzz".to_owned(), format!("{raw}00")] {
            let body = merchant
                .api
                .post(
                    &path,
                    &json!({
                        "transaction_hash": hash, "replacement_transaction_hash": OTHER_TX,
                        "original_signed_transaction": bad,
                    }),
                )
                .await?
                .expect(StatusCode::BAD_REQUEST)?
                .body;
            ensure!(
                body["error"]["param"] == "original_signed_transaction",
                "{body}"
            );
        }
        // Raw proof alone cannot declare a drop, and cannot be supplied without a candidate.
        merchant
            .api
            .post(
                &path,
                &json!({
                    "transaction_hash": hash, "original_signed_transaction": raw,
                }),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let calls = (a.state.total(), b.state.total());
        let body = merchant
            .api
            .post(
                &path,
                &json!({
                    "transaction_hash": hash, "replacement_transaction_hash": OTHER_TX,
                    "original_signed_transaction": raw,
                }),
            )
            .await?
            .ok()?;
        ensure!(body["status"] == "pending", "{body}");
        ensure!(
            calls == (a.state.total(), b.state.total()),
            "signed proof made RPC calls"
        );
        let origin = recorded_origin(pool, uuid).await?;
        ensure!(
            origin
                == (
                    Some(format!("{:#x}", signer.address())),
                    Some("5".to_owned())
                )
        );
        for endpoint in [&a, &b] {
            endpoint.state.receipt(OTHER_TX, 90, 0);
            endpoint
                .state
                .origin(OTHER_TX, &format!("{:#x}", signer.address()), 5);
        }
        ensure!(worker.check_once_at(time + Duration::hours(4)).await? == Verification::Failed);
        // Only the replacement's origin was fetched: the original stays evicted on both.
        ensure!(counts(&a, &b, "eth_getTransactionByHash") == (4, 4));
        let body = merchant.get(&id).await?.ok()?;
        ensure!(
            body["failure_reason"] == "transaction_dropped" && body["transaction_hash"] == hash,
            "{body}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn exhausted_replacement_renews_only_on_explicit_post_after_twenty_four_hours() -> Result<()>
{
    for included in [false, true] {
        support::with_database(async |database| {
            let pool = &database.app_pool;
            let (merchant, id, uuid, time) = attached(pool).await?;
            // Model setup crossing a second boundary before the replacement POST.
            let time = time - Duration::seconds(2);
            sqlx::query("UPDATE refunds SET paid_at=$2,next_check_at=$2 WHERE id=$1")
                .bind(uuid)
                .bind(time)
                .execute(pool)
                .await?;
            replace(&merchant, &id).await?.ok()?;
            let a = Endpoint::start().await?;
            let b = Endpoint::start().await?;
            let heads = test_heads(100);
            if included {
                a.state.receipt(OTHER_TX, 90, 0);
                b.state.receipt(OTHER_TX, 90, 0);
                b.state.origin(OTHER_TX, REFUND_SENDER, 6);
            }
            let worker = worker(pool, &a, &b, &heads);
            // The POST schedules against database now(), after the original paid_at.
            let mut now = next(pool, uuid).await?;
            for pass in 0..topup::refunds::MAX_REPLACEMENT_ATTEMPTS {
                ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                let due = next(pool, uuid).await?;
                if included {
                    let delay = if pass == 0 {
                        Duration::minutes(10)
                    } else {
                        Duration::hours(1)
                    };
                    ensure!(due - now == delay);
                }
                now = due;
            }
            let calls = || (a.state.tx_calls(OTHER_TX), b.state.tx_calls(OTHER_TX));
            let exhausted = calls();
            ensure!(exhausted.0 <= 40 && exhausted.1 <= 40);
            // Newly available or repaired proof cannot refill an exhausted candidate.
            a.state.receipt(OTHER_TX, 90, 0);
            b.state.receipt(OTHER_TX, 90, 0);
            b.state.origins.lock().expect("origins").remove(OTHER_TX);
            replace(&merchant, &id).await?.ok()?;
            for _ in 0..3 {
                ensure!(worker.check_once_at(now).await? == Verification::Waiting);
                now = next(pool, uuid).await?;
            }
            ensure!(calls() == exhausted, "candidate retry refilled its budget");
            ensure!(refund_status(pool, uuid).await? == "pending");
            // Even after a day, the worker cannot renew the stored epoch itself.
            sql::execute_for(
                pool,
                "UPDATE refunds SET replacement_started_at=now()-interval '25 hours' WHERE \
                        id=$1",
                uuid,
            )
            .await?;
            ensure!(worker.check_once_at(now).await? == Verification::Waiting);
            ensure!(calls() == exhausted, "automatic epoch renewal");
            let (one, two) = tokio::try_join!(replace(&merchant, &id), replace(&merchant, &id))?;
            one.ok()?;
            two.ok()?;
            let (epoch, attempts, paid_at): (chrono::DateTime<Utc>, i16, chrono::DateTime<Utc>) =
                sql::row_for(
                    pool,
                    "SELECT replacement_started_at,replacement_attempts,paid_at FROM refunds WHERE \
                            id=$1",
                    uuid,
                )
                .await?;
            ensure!(attempts == 0 && paid_at == time);
            let epochs: i64 = sql::value(
                pool,
                "SELECT count(*) FROM audit WHERE action='refund.attach_replacement'",
            )
            .await?;
            ensure!(
                epochs == 2,
                "concurrent POSTs renewed the epoch more than once"
            );
            replace(&merchant, &id).await?.ok()?;
            ensure!(
                epoch
                    == sql::value_for::<chrono::DateTime<Utc>, _>(
                        pool,
                        "SELECT replacement_started_at FROM refunds WHERE id=$1",
                        uuid
                    )
                    .await?
            );
            ensure!(worker.check_once_at(now).await? == Verification::Failed);
            Ok(())
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn replacement_requires_dual_finalized_receipt_and_same_original_sender_and_nonce()
-> Result<()> {
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let (merchant, id, uuid, _) = attached(pool).await?;
        let original: (chrono::DateTime<Utc>, String) = sql::row_for(
            pool,
            "SELECT paid_at,tx_hash FROM refunds WHERE id=$1",
            uuid,
        )
        .await?;
        let attached = replace(&merchant, &id).await?.ok()?;
        ensure!(attached["status"] == "pending", "{attached}");
        replace(&merchant, &id).await?.ok()?;
        ensure!(
            original
                == sql::row_for::<(chrono::DateTime<Utc>, String), _>(
                    pool,
                    "SELECT paid_at,tx_hash FROM refunds WHERE id=$1",
                    uuid
                )
                .await?
        );
        // Attaching the candidate schedules it at database now(), after the original
        // fixture clock. Anchor subsequent checks to the persisted due time.
        let time = next(pool, uuid).await?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        let heads = test_heads(100);
        b.state.forget_origin(REFUND_TX);
        a.state.receipt(OTHER_TX, 90, 0);
        let worker = worker(pool, &a, &b, &heads);
        // Candidate known on only one source cannot release the reservation.
        ensure!(worker.check_once_at(time + Duration::seconds(1)).await? == Verification::Waiting);
        ensure!(refund_status(pool, uuid).await? == "pending");
        b.state.receipt(OTHER_TX, 90, 0);
        due_at(pool, uuid, time).await?;
        ensure!(worker.check_once_at(time + Duration::seconds(2)).await? == Verification::Waiting);
        ensure!(
            refund_status(pool, uuid).await? == "pending",
            "an unknown original origin released the reservation"
        );
        b.state.recall_origins();
        // A nonce change alone (including EIP-7702 authorization) is not replacement proof.
        b.state.origin(OTHER_TX, REFUND_SENDER, 6);
        due_at(pool, uuid, time).await?;
        ensure!(worker.check_once_at(time + Duration::minutes(1)).await? == Verification::Waiting);
        ensure!(refund_status(pool, uuid).await? == "pending");
        b.state.origin(OTHER_TX, REFUND_DESTINATION, 5);
        due_at(pool, uuid, time).await?;
        ensure!(worker.check_once_at(time + Duration::minutes(2)).await? == Verification::Waiting);
        ensure!(refund_status(pool, uuid).await? == "pending");
        b.state.origin(OTHER_TX, REFUND_SENDER, 5);
        due_at(pool, uuid, time).await?;
        ensure!(worker.check_once_at(time + Duration::minutes(3)).await? == Verification::Failed);
        let refund = merchant.get(&id).await?.ok()?;
        ensure!(
            refund["failure_reason"] == "transaction_dropped"
                && refund["transaction_hash"] == REFUND_TX,
            "{refund}"
        );
        let replayed = replace(&merchant, &id).await?.ok()?;
        ensure!(replayed["status"] == "failed", "{replayed}");
        let events: i64 = sql::value(
            pool,
            "SELECT count(*) FROM events WHERE type='refund.failed'",
        )
        .await?;
        ensure!(events == 1 && counts(&a, &b, "eth_getTransactionCount") == (0, 0));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_finalized_replacement_that_pays_the_refund_succeeds_with_its_transaction() -> Result<()>
{
    const THIRD_TX: &str = "0xcccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    support::with_database(async |database| {
        let pool = &database.app_pool;
        let merchant = Seller::open(pool).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        let id = merchant.refund(deposit, "100").await?;
        let uuid = refund_id(&id)?;
        // The merchant names a log of the original; the replacement pays in its log 0.
        let original = json!({"transaction_hash": REFUND_TX, "receipt_log_index": 3});
        let path = format!("/v1/refunds/{id}/mark_paid");
        merchant.api.post(&path, &original).await?.ok()?;
        replace(&merchant, &id).await?.ok()?;
        let a = Endpoint::start().await?;
        let b = Endpoint::start().await?;
        for endpoint in [&a, &b] {
            endpoint.state.receipt(OTHER_TX, 90, 100);
        }
        let heads = test_heads(100);
        let worker = worker(pool, &a, &b, &heads);
        let time = next(pool, uuid).await? + Duration::seconds(1);
        ensure!(worker.check_once_at(time).await? == Verification::Succeeded);

        let paid = merchant.get(&id).await?.ok()?;
        ensure!(
            paid["status"] == "succeeded"
                && paid["transaction_hash"] == OTHER_TX
                && paid["receipt_log_index"] == 0
                && paid["failure_reason"].is_null(),
            "{paid}"
        );
        let evidence: Value = sql::value_for(
            pool,
            "SELECT confirmation_evidence FROM refunds WHERE id = $1",
            uuid,
        )
        .await?;
        ensure!(
            evidence["original_transaction_hash"] == REFUND_TX,
            "{evidence}"
        );
        let updated: Value = sql::value(
            pool,
            "SELECT data -> 'previous_attributes' FROM events WHERE type = 'refund.updated' \
             AND data -> 'object' ->> 'status' = 'succeeded'",
        )
        .await?;
        ensure!(updated["transaction_hash"] == REFUND_TX, "{updated}");
        let outcomes: Vec<String> = sqlx::query_scalar(
            "SELECT type FROM events WHERE type IN ('refund.failed', 'deposit.refunded')",
        )
        .fetch_all(pool)
        .await?;
        ensure!(outcomes == ["deposit.refunded"], "{outcomes:?}");

        // Repeating any request that attached either transaction returns the refund.
        for repeat in [
            merchant.api.post(&path, &original).await?,
            replace(&merchant, &id).await?,
            merchant.mark_paid(&id, REFUND_TX).await?,
            merchant.mark_paid(&id, OTHER_TX).await?,
        ] {
            let repeat = repeat.ok()?;
            ensure!(repeat == paid, "{repeat}");
        }
        for other in [
            merchant.mark_paid(&id, THIRD_TX).await?,
            mark_replaced(&merchant, &id, REFUND_TX, THIRD_TX).await?,
        ] {
            other.refused(StatusCode::BAD_REQUEST, "refund_unexpected_state")?;
        }
        // The customer was paid, so nothing is left to refund.
        merchant
            .request_refund(deposit, REFUND_DESTINATION, "100")
            .await?
            .refused(StatusCode::BAD_REQUEST, "amount_too_large")?;

        // The transfer pays one refund: neither naming it nor replacing with it pays another.
        age_attachment(pool, &id).await?;
        let deposit = merchant.rejected_deposit(100).await?;
        let second = merchant.refund(deposit, "100").await?;
        merchant
            .api
            .post(
                &format!("/v1/refunds/{second}/mark_paid"),
                &json!({"transaction_hash": OTHER_TX, "receipt_log_index": 0}),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "transfer_already_used")?;
        merchant.mark_paid(&second, THIRD_TX).await?.ok()?;
        mark_replaced(&merchant, &second, THIRD_TX, OTHER_TX)
            .await?
            .ok()?;
        let time = next(pool, refund_id(&second)?).await? + Duration::seconds(1);
        ensure!(worker.check_once_at(time).await? == Verification::Failed);
        let second = merchant.get(&second).await?.ok()?;
        ensure!(
            second["failure_reason"] == "transaction_dropped"
                && second["transaction_hash"] == THIRD_TX,
            "{second}"
        );
        Ok(())
    })
    .await
}
