use std::time::Duration;

use alloy::primitives::{Bytes, U256, address, b256};
use alloy::sol_types::SolCall;
use serde_json::Value;
use tokio::time::timeout;

use super::client::COVERAGE_LOG_SPACING;
use super::*;

#[test]
fn block_times_are_keyed_by_hash_and_bounded() {
    let mut times = BlockTimes::default();
    let time = |seconds| DateTime::from_timestamp(seconds, 0).expect("timestamp");
    let hash = |index: usize| B256::from(alloy::primitives::U256::from(index));
    for index in 0..=BLOCK_TIME_CACHE_CAPACITY {
        times.insert(hash(index), time(i64::try_from(index).expect("index")));
    }
    assert_eq!(times.values.len(), BLOCK_TIME_CACHE_CAPACITY);
    assert_eq!(times.get(&hash(0)), None, "oldest entry is evicted");
    assert_eq!(times.get(&hash(1)), Some(time(1)));
    // A different block at the same height has a different hash and never shares a time.
    assert_eq!(times.get(&hash(BLOCK_TIME_CACHE_CAPACITY + 1)), None);
}

#[test]
fn windows_are_inclusive_and_never_exceed_two_thousand_blocks() {
    assert_eq!(block_windows(7, 7).expect("valid range"), vec![(7, 7)]);
    assert_eq!(
        block_windows(10, 4_010).expect("valid range"),
        vec![(10, 2_009), (2_010, 4_009), (4_010, 4_010)]
    );
}

/// Answers recorded from Base Sepolia's provider A (the Tenderly gateway) on 2026-09-29.
fn base_sepolia(name: &str) -> Value {
    let json = match name {
        "block-47297199" => {
            include_str!("../../../tests/fixtures/base-sepolia/block-47297199.json")
        }
        "block-47445875" => {
            include_str!("../../../tests/fixtures/base-sepolia/block-47445875.json")
        }
        "bridge-mint-logs" => {
            include_str!("../../../tests/fixtures/base-sepolia/bridge-mint-logs.json")
        }
        "bridge-mint-receipt" => {
            include_str!("../../../tests/fixtures/base-sepolia/bridge-mint-receipt.json")
        }
        "l1-attributes-receipt" => {
            include_str!("../../../tests/fixtures/base-sepolia/l1-attributes-receipt.json")
        }
        "finalized-47446540" => {
            include_str!("../../../tests/fixtures/base-sepolia/finalized-47446540.json")
        }
        "finalized-47446696" => {
            include_str!("../../../tests/fixtures/base-sepolia/finalized-47446696.json")
        }
        "receipt" => include_str!("../../../tests/fixtures/base-sepolia/receipt.json"),
        "transaction" => include_str!("../../../tests/fixtures/base-sepolia/transaction.json"),
        "transfer-logs" => {
            include_str!("../../../tests/fixtures/base-sepolia/transfer-logs.json")
        }
        other => panic!("no fixture {other}"),
    };
    serde_json::from_str(json).expect("fixture is JSON")
}

/// Serves each JSON-RPC method its recorded answer, and the `finalized` block reads the
/// recorded heads in turn.
async fn replay_node(
    answers: Vec<(&'static str, Value)>,
    finalized: Vec<Value>,
) -> (
    FinalizedReader,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let (reader, server, _) = replay_counted_node(answers, finalized).await;
    (reader, server)
}

async fn replay_counted_node(
    answers: Vec<(&'static str, Value)>,
    finalized: Vec<Value>,
) -> (
    FinalizedReader,
    tokio::task::JoinHandle<std::io::Result<()>>,
    Arc<Mutex<Vec<String>>>,
) {
    replay_chain(84_532, answers, finalized).await
}

async fn replay_chain(
    chain_id: u64,
    answers: Vec<(&'static str, Value)>,
    finalized: Vec<Value>,
) -> (
    FinalizedReader,
    tokio::task::JoinHandle<std::io::Result<()>>,
    Arc<Mutex<Vec<String>>>,
) {
    use axum::routing::post;
    use axum::{Json, Router};

    let mut answers = answers.into_iter().collect::<HashMap<_, _>>();
    if let Some(header) = answers.get("eth_getBlockByHash").cloned() {
        answers.entry("eth_getBlockByNumber").or_insert(header);
    }
    let answers = Arc::new(answers);
    let methods = Arc::new(Mutex::new(Vec::new()));
    let observed = methods.clone();
    let finalized = Arc::new(Mutex::new(VecDeque::from(finalized)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("local listener binds");
    let address = listener.local_addr().expect("listener address");
    let node = Router::new().route(
        "/rpc",
        post(move |Json(request): Json<Value>| async move {
            let method = request["method"].as_str().unwrap_or_default();
            observed.lock().unwrap().push(method.to_owned());
            let result = if method == "eth_getBlockByNumber" && request["params"][0] == "finalized"
            {
                finalized.lock().expect("finalized answers").pop_front()
            } else {
                answers.get(method).cloned()
            };
            Json(match result {
                Some(result) => {
                    serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
                }
                None => serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "error": {
                    "code": -32601, "message": format!("{method} not recorded")}}),
            })
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, node).await });
    let client = EvmClient::new(&format!("http://{address}/rpc"))
        .expect("production adapter accepts URL")
        .with_provider("base-sepolia-a")
        .with_chain_id(chain_id);
    (FinalizedReader::new(Arc::new(client)), server, methods)
}

// Recorded from arb1.arbitrum.io, Polygon PublicNode and forno.celo.org. Each
// receipt includes the transaction hash and canonical block for independent replay.
#[tokio::test]
async fn synthetic_receipts_never_fall_back_to_a_transaction_nonce() {
    let mut receipts: Vec<AnyTransactionReceipt> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/arbitrum-synthetic.json"
    ))
    .unwrap();
    assert_eq!(
        receipts
            .iter()
            .map(|r| r.inner.inner.r#type)
            .collect::<Vec<_>>(),
        [0x64, 0x65, 0x66, 0x68, 0x69, 0x6a]
    );
    receipts.push(serde_json::from_value(base_sepolia("bridge-mint-receipt")).unwrap());
    let (reader, server, calls) = replay_chain(42_161, vec![], vec![]).await;
    for receipt in receipts {
        assert!(matches!(
            reader.special_origin(&receipt).await,
            Err(ChainError::InvalidResponse(_))
        ));
    }
    assert!(calls.lock().unwrap().is_empty());
    server.abort();

    let receipt: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/polygon-state-sync.json"
    ))
    .unwrap();
    let (reader, server, calls) = replay_chain(
        137,
        vec![("eth_getTransactionReceipt", receipt.clone())],
        vec![],
    )
    .await;
    let receipt: AnyTransactionReceipt = serde_json::from_value(receipt).unwrap();
    assert!(reader.is_system(&receipt));
    assert!(matches!(
        reader.special_origin(&receipt).await,
        Err(ChainError::InvalidResponse(_))
    ));
    assert!(calls.lock().unwrap().is_empty());
    server.abort();
}

#[tokio::test]
async fn signed_transfers_use_rpc_height_and_exclude_celo_fee_legs() {
    for (id, fixture, position, nonce) in [
        (
            42_161,
            include_str!("../../../tests/fixtures/arbitrum-signed.json"),
            0,
            0x2bf5,
        ),
        (
            42_220,
            include_str!("../../../tests/fixtures/celo-fee-currency.json"),
            1,
            0xc7,
        ),
    ] {
        let [receipt, transaction, block]: [Value; 3] = serde_json::from_str(fixture).unwrap();
        let (reader, server, _) = replay_chain(
            id,
            vec![
                ("eth_getTransactionByHash", transaction),
                ("eth_getBlockByNumber", block),
            ],
            vec![],
        )
        .await;
        let receipt: AnyTransactionReceipt = serde_json::from_value(receipt).unwrap();
        let log = decode_transfer_log(&receipt.logs()[position])
            .unwrap()
            .unwrap();
        let rules = TransferRules {
            minimums: BTreeMap::from([(log.token, AtomicAmount::new(U256::ZERO))]),
            ignored_blocks: BTreeSet::new(),
        };
        let evidence = reader
            .complete_hint(&receipt, log.to, &rules)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(evidence.transfers.len(), 1);
        assert_eq!(
            evidence.transfers[0].receipt_log_index,
            u64::try_from(position).unwrap()
        );
        assert_eq!(evidence.origin, (receipt.from(), nonce));
        assert_eq!(Some(evidence.block_number), receipt.block_number);
        server.abort();
    }
}

#[tokio::test]
async fn proven_logs_skip_completion_and_endpoint_fact_caches_are_shared_without_caching_canonical_headers()
 {
    let answers = vec![
        ("eth_getLogs", base_sepolia("transfer-logs")),
        ("eth_getTransactionReceipt", base_sepolia("receipt")),
        ("eth_getTransactionByHash", base_sepolia("transaction")),
        ("eth_getBlockByHash", base_sepolia("block-47445875")),
    ];
    let (fast, server, methods) = replay_counted_node(answers.clone(), Vec::new()).await;
    let recipient = address!("0xfa810b787da3f2ca13fc13082762e78c4104ab10");
    let transfer = fast
        .transfer_logs_to(&[recipient], 47_445_875, 47_445_875)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(methods.lock().unwrap().len(), 4);
    // Every consumer on the same endpoint shares immutable facts.
    for _ in 0..4 {
        let reader = FinalizedReader::new(fast.client().clone());
        let before = methods.lock().unwrap().len();
        assert_eq!(
            reader
                .transfer_logs_to(&[recipient], 47_445_875, 47_445_875)
                .await
                .unwrap(),
            vec![transfer.clone()]
        );
        assert_eq!(methods.lock().unwrap().len(), before + 1);
    }
    let pump = FinalizedReader::new(fast.client().clone());
    for _ in 0..2 {
        pump.receipt_transfer(transfer.tx_hash, transfer.receipt_log_index)
            .await
            .unwrap();
    }
    assert_eq!(
        methods
            .lock()
            .unwrap()
            .iter()
            .filter(|method| *method == "eth_getBlockByNumber")
            .count(),
        2
    );
    assert_eq!(
        methods
            .lock()
            .unwrap()
            .iter()
            .filter(|method| *method == "eth_getTransactionByHash")
            .count(),
        1
    );
    let verify = FinalizedReader::new(Arc::new(
        EvmClient::new(fast.client().endpoint.expose().as_str())
            .unwrap()
            .with_chain_id(84532),
    ));
    let before = methods.lock().unwrap().len();
    verify
        .transfer_logs_to(&[recipient], 47_445_875, 47_445_875)
        .await
        .unwrap();
    assert_eq!(
        methods.lock().unwrap().len(),
        before + 4,
        "a separate endpoint borrowed immutable facts"
    );
    for mismatch in [0, 1, 2] {
        let exact = mismatch == 0;
        let (reader, node, calls) = replay_counted_node(answers.clone(), Vec::new()).await;
        let proven = BTreeSet::from([(
            transfer.tx_hash,
            if mismatch == 1 {
                B256::ZERO
            } else {
                transfer.block_hash
            },
            transfer.log_index + u64::from(mismatch == 2),
        )]);
        let logs = reader
            .transfer_logs_to_excluding(&[recipient], 47_445_875, 47_445_875, &proven)
            .await
            .unwrap();
        assert_eq!(logs.is_empty(), exact);
        assert_eq!(calls.lock().unwrap().len(), if exact { 1 } else { 4 });
        node.abort();
        let _ = node.await;
    }
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn supported_discovery_retains_complete_receipt_identity() {
    let (reader, server, methods) = replay_counted_node(
        vec![
            ("eth_getLogs", base_sepolia("transfer-logs")),
            ("eth_getTransactionReceipt", base_sepolia("receipt")),
            ("eth_getTransactionByHash", base_sepolia("transaction")),
            ("eth_getBlockByHash", base_sepolia("block-47445875")),
        ],
        Vec::new(),
    )
    .await;
    let raw: Log = serde_json::from_value(base_sepolia("transfer-logs")[0].clone()).unwrap();
    let token = raw.address();
    let recipient = address!("0xfa810b787da3f2ca13fc13082762e78c4104ab10");
    let rules = TransferRules {
        minimums: BTreeMap::from([(token, AtomicAmount::new(U256::from(1)))]),
        ..Default::default()
    };
    let logs = reader
        .discovery_logs(
            &[recipient],
            47_445_875,
            47_445_875,
            &rules,
            &BTreeSet::new(),
        )
        .await
        .unwrap();
    assert_eq!(logs.len(), 1);
    let log = &logs[0];
    assert_eq!(log.token, token);
    assert_ne!(log.tx_from, Address::ZERO);
    assert!(log.block_time.timestamp() > 0);
    assert_eq!(
        methods.lock().unwrap().len(),
        4,
        "ordinary discovery keeps header/receipt/origin evidence"
    );
    let old = reader
        .transfer_logs_to(&[recipient], 47_445_875, 47_445_875)
        .await
        .unwrap();
    assert_eq!(logs, old);
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn ignored_hints_do_not_complete_receipts() {
    let original = base_sepolia("receipt");
    let raw: Log = serde_json::from_value(original["logs"][0].clone()).unwrap();
    let raw = decode_transfer_log(&raw).unwrap().unwrap();
    for case in ["dust", "unsupported", "zero", "historical"] {
        let mut receipt = original.clone();
        let mut rules = TransferRules {
            minimums: BTreeMap::from([(raw.token, raw.amount)]),
            ..Default::default()
        };
        match case {
            "dust" => rules.minimums.insert(
                raw.token,
                AtomicAmount::new(raw.amount.value() + U256::from(1)),
            ),
            "unsupported" => rules.minimums.remove(&raw.token),
            "zero" => {
                receipt["logs"][0]["data"] = serde_json::json!(format!("{:#066x}", U256::ZERO));
                None
            }
            "historical" => {
                rules
                    .ignored_blocks
                    .insert((raw.block_hash, raw.token, raw.to));
                None
            }
            _ => unreachable!(),
        };
        let (reader, server, methods) =
            replay_counted_node(vec![("eth_getTransactionReceipt", receipt)], Vec::new()).await;
        assert!(
            reader
                .hint_receipt(raw.tx_hash)
                .await
                .unwrap()
                .unwrap()
                .complete(raw.to, &rules)
                .await
                .unwrap()
                .is_none(),
            "{case}"
        );
        assert_eq!(
            *methods.lock().unwrap(),
            ["eth_getTransactionReceipt"],
            "{case}"
        );
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn spam_partition_only_reads_logs_and_discovery_filters_route_contracts() {
    use axum::{Json, Router, routing::post};
    use serde_json::json;
    let original = base_sepolia("transfer-logs")[0].clone();
    let token: Address = original["address"].as_str().unwrap().parse().unwrap();
    let recipient = address!("0xfa810b787da3f2ca13fc13082762e78c4104ab10");
    let filters = Arc::new(Mutex::new(Vec::new()));
    let captured = filters.clone();
    let node = Router::new().route(
        "/",
        post(move |Json(body): Json<Value>| {
            let captured = captured.clone();
            let original = original.clone();
            async move {
                assert_eq!(
                    body["method"], "eth_getLogs",
                    "spam triggered completion or price RPC"
                );
                let filter = body["params"][0].clone();
                captured.lock().unwrap().push(filter.clone());
                let logs = if filter["topics"][0].is_array() {
                    json!([])
                } else {
                    let mut dust = original.clone();
                    dust["data"] = json!(format!("{:#066x}", U256::from(1)));
                    let mut zero = dust.clone();
                    zero["data"] = json!(format!("{:#066x}", U256::ZERO));
                    zero["logIndex"] = json!("0x24");
                    let mut fake = dust.clone();
                    fake["address"] = json!(Address::repeat_byte(0x82));
                    fake["logIndex"] = json!("0x25");
                    json!([dust, zero, fake])
                };
                Json(json!({"jsonrpc":"2.0","id":body["id"],"result":logs}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, node).await.unwrap() });
    let reader = FinalizedReader::new(Arc::new(EvmClient::new(&url).unwrap()));
    let rules = TransferRules {
        minimums: BTreeMap::from([(token, AtomicAmount::new(U256::from(2)))]),
        ..Default::default()
    };
    assert!(
        reader
            .discovery_logs(
                &[recipient],
                47_445_875,
                47_445_875,
                &rules,
                &BTreeSet::new()
            )
            .await
            .unwrap()
            .is_empty()
    );
    let CoveragePartition {
        transfers: accepted,
        ignored,
        factory,
    } = reader
        .coverage_partition(
            Address::repeat_byte(0xab),
            &[recipient],
            47_445_875,
            47_445_875,
            &rules,
            &BTreeSet::new(),
        )
        .await
        .unwrap();
    assert!(accepted.is_empty() && factory.is_empty());
    assert_eq!(ignored.len(), 3);
    let filters = filters.lock().unwrap().clone();
    assert_eq!(filters.len(), 3);
    assert_eq!(filters[0]["address"], json!(token));
    assert!(
        filters[1].get("address").is_none(),
        "coverage must still find unsupported tokens"
    );
    server.abort();
    let _ = server.await;
}

#[tokio::test]
async fn warm_immutable_caches_never_hide_a_canonical_header_mismatch() {
    let mut canonical = base_sepolia("block-47445875");
    canonical["hash"] = serde_json::json!(B256::ZERO);
    let (reader, server, methods) = replay_counted_node(
        vec![
            ("eth_getLogs", base_sepolia("transfer-logs")),
            ("eth_getTransactionReceipt", base_sepolia("receipt")),
            ("eth_getTransactionByHash", base_sepolia("transaction")),
            ("eth_getBlockByHash", base_sepolia("block-47445875")),
            ("eth_getBlockByNumber", canonical),
        ],
        Vec::new(),
    )
    .await;
    let log = reader
        .transfer_logs_to(
            &[address!("0xfa810b787da3f2ca13fc13082762e78c4104ab10")],
            47_445_875,
            47_445_875,
        )
        .await
        .unwrap()
        .remove(0);
    let pump = FinalizedReader::new(reader.client().clone());
    assert!(matches!(
        pump.receipt_transfer(log.tx_hash, log.receipt_log_index)
            .await,
        Err(ChainError::Reorganized("receipt block header"))
    ));
    assert_eq!(
        methods
            .lock()
            .unwrap()
            .iter()
            .filter(|m| *m == "eth_getBlockByNumber")
            .count(),
        1
    );
    let before = methods.lock().unwrap().len();
    let mut changed = RawTransfer::from(&log);
    changed.block_hash = B256::ZERO;
    assert!(matches!(
        pump.complete(changed).await,
        Err(ChainError::Reorganized("receipt fetch"))
    ));
    assert_eq!(
        methods.lock().unwrap().len(),
        before + 2,
        "a changed inclusion hash reused old receipt facts"
    );
    server.abort();
    let _ = server.await;
}

/// Infura's free tier bills 255 credits a log request against 500 a second.
#[tokio::test]
async fn coverage_spaces_its_log_requests_and_discovery_does_not() {
    use axum::{Json, Router, routing::post};
    use serde_json::json;

    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let captured = arrivals.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let node = Router::new().route(
        "/",
        post(move |Json(body): Json<Value>| {
            let captured = captured.clone();
            async move {
                captured.lock().unwrap().push(tokio::time::Instant::now());
                Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": []}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, node).await.unwrap() });
    let client = EvmClient::new(&url).unwrap().with_max_log_blocks(100);
    let reader = FinalizedReader::new(Arc::new(client));
    let token = Address::repeat_byte(0xcd);
    let rules = TransferRules {
        minimums: [(token, AtomicAmount::default())].into(),
        ..TransferRules::default()
    };
    let recipients = [Address::repeat_byte(1)];
    let proven = BTreeSet::new();

    let started = tokio::time::Instant::now();
    reader
        .discovery_logs(&recipients, 1, 200, &rules, &proven)
        .await
        .unwrap();
    assert!(started.elapsed() < COVERAGE_LOG_SPACING);
    assert_eq!(std::mem::take(&mut *arrivals.lock().unwrap()).len(), 2);

    // A round covers its forward and lagging ranges as two partitions.
    for (from, to) in [(101, 200), (1, 100)] {
        reader
            .coverage_partition(token, &recipients, from, to, &rules, &proven)
            .await
            .unwrap();
    }
    server.abort();
    let arrivals = arrivals.lock().unwrap();
    assert_eq!(arrivals.len(), 4, "a transfer and a factory window each");
    for pair in arrivals.windows(2) {
        assert!(pair[1] - pair[0] >= Duration::from_secs(1));
    }
}

#[tokio::test]
async fn coverage_keeps_topic_alternatives_within_provider_limits() {
    use axum::{Json, Router, routing::post};
    use serde_json::json;

    let requests = Arc::new(Mutex::new(Vec::new()));
    let captured = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let node = Router::new().route(
        "/",
        post(move |Json(body): Json<Value>| {
            let captured = captured.clone();
            async move {
                assert_eq!(body["method"], "eth_getLogs");
                captured.lock().unwrap().push(body["params"][0].clone());
                Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": []}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, node).await.unwrap() });
    let client = EvmClient::new(&url).unwrap().with_max_log_blocks(100);
    let reader = FinalizedReader::new(Arc::new(client));
    let addresses: Vec<_> = (1..=1001_u64)
        .map(|i| Address::from_word(U256::from(i).into()))
        .collect();
    let factory = Address::repeat_byte(0xab);
    let result = reader.coverage_logs(factory, &addresses, 1, 101).await;
    server.abort();
    let _ = server.await;
    assert_eq!(result.unwrap(), (Vec::new(), Vec::new()));

    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        6,
        "two transfer chunks and one factory query per window"
    );
    let mut transfer_recipients = 0;
    let mut factory_requests = 0;
    for filter in requests.iter() {
        let topics = filter["topics"].as_array().unwrap();
        let alternatives = |position| match topics.get(position) {
            Some(Value::Array(values)) => values.len(),
            _ => 1,
        };
        assert!(
            topics
                .iter()
                .all(|topic| topic.as_array().is_none_or(|values| values.len() <= 1000))
        );
        assert!(alternatives(0) * alternatives(2) <= 1024);
        let from = u64::from_str_radix(
            filter["fromBlock"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x"),
            16,
        )
        .unwrap();
        let to = u64::from_str_radix(
            filter["toBlock"].as_str().unwrap().trim_start_matches("0x"),
            16,
        )
        .unwrap();
        assert!(to - from < 100);
        if filter.get("address").is_some() {
            assert_eq!(filter["address"], json!(factory));
            assert_eq!(alternatives(0), 3);
            assert!(topics.get(2).is_none_or(Value::is_null));
            factory_requests += 1;
        } else {
            assert_eq!(topics[0], json!(Transfer::SIGNATURE_HASH));
            transfer_recipients += alternatives(2);
        }
    }
    assert_eq!(factory_requests, 2);
    assert_eq!(
        transfer_recipients, 2002,
        "every recipient is queried in each window"
    );
}

#[tokio::test]
async fn receipt_log_self_test_ignores_only_optional_block_timestamp() {
    for (changed_data, omitted_receipt_logs, omitted_get_logs) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let mut block = base_sepolia("block-47297199");
        block["transactions"] = serde_json::json!([BRIDGE_MINT]);
        let mut receipt = base_sepolia("bridge-mint-receipt");
        assert!(receipt["logs"][0].get("blockTimestamp").is_some());
        let mut logs = receipt["logs"].clone();
        for log in logs.as_array_mut().unwrap() {
            log.as_object_mut().unwrap().remove("blockTimestamp");
        }
        if changed_data {
            logs[0]["data"] = serde_json::json!(B256::ZERO);
        }
        if omitted_receipt_logs {
            receipt["logs"] = serde_json::json!([]);
        }
        if omitted_get_logs {
            logs = serde_json::json!([]);
        }
        let (reader, server) = replay_node(
            vec![
                ("eth_getBlockByNumber", block.clone()),
                ("eth_getBlockByHash", block),
                ("eth_getTransactionReceipt", receipt),
                ("eth_getLogs", logs),
            ],
            Vec::new(),
        )
        .await;
        let result = reader.client.check_receipt_logs(47_297_199).await;
        server.abort();
        let _ = server.await;
        if changed_data || omitted_receipt_logs || omitted_get_logs {
            assert_eq!(
                result,
                Err(ChainError::MissingField("self-test receipt log"))
            );
        } else {
            assert_eq!(result, Ok(()));
        }
    }
}

#[tokio::test]
async fn receipt_log_self_test_allows_an_empty_finalized_genesis() {
    let mut block = base_sepolia("block-47297199");
    block["number"] = serde_json::json!("0x0");
    block["transactions"] = serde_json::json!([]);
    let (reader, server) = replay_node(
        vec![
            ("eth_getBlockByNumber", block),
            ("eth_getLogs", serde_json::json!([])),
        ],
        Vec::new(),
    )
    .await;
    let result = reader.client.check_receipt_logs(0).await;
    server.abort();
    let _ = server.await;
    assert_eq!(result, Ok(()));
}

#[tokio::test]
async fn receipt_log_self_test_searches_recent_blocks_with_a_finite_bound() {
    use axum::{Json, Router, routing::post};
    use serde_json::json;

    for has_sample in [true, false] {
        let mut block = base_sepolia("block-47297199");
        block["number"] = json!("0x7");
        block["transactions"] = json!([BRIDGE_MINT]);
        let mut receipt = base_sepolia("bridge-mint-receipt");
        receipt["blockNumber"] = json!("0x7");
        for log in receipt["logs"].as_array_mut().unwrap() {
            log["blockNumber"] = json!("0x7");
        }
        let requests = Arc::new(Mutex::new(Vec::new()));
        let captured = requests.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let node = Router::new().route(
            "/",
            post(move |Json(request): Json<Value>| {
                let block = block.clone();
                let receipt = receipt.clone();
                let captured = captured.clone();
                async move {
                    let result = match request["method"].as_str().unwrap() {
                        "eth_getBlockByNumber" => {
                            let number = u64::from_str_radix(
                                request["params"][0]
                                    .as_str()
                                    .unwrap()
                                    .trim_start_matches("0x"),
                                16,
                            )
                            .unwrap();
                            captured.lock().unwrap().push(number);
                            let mut answer = block;
                            answer["number"] = json!(format!("{number:#x}"));
                            if !has_sample || number != 7 {
                                answer["hash"] = json!(B256::ZERO);
                                answer["transactions"] = json!([]);
                            }
                            answer
                        }
                        "eth_getBlockByHash" => block,
                        "eth_getTransactionReceipt" => receipt,
                        "eth_getLogs"
                            if has_sample && request["params"][0]["blockHash"] == block["hash"] =>
                        {
                            receipt["logs"].clone()
                        }
                        "eth_getLogs" => json!([]),
                        method => panic!("unexpected self-test method {method}"),
                    };
                    Json(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, node).await.unwrap() });
        let client = EvmClient::new(&url).unwrap().with_chain_id(84532);
        let result = client.check_receipt_logs(8).await;
        server.abort();
        let _ = server.await;
        assert_eq!(result, Ok(()));
        let expected = if has_sample {
            vec![8, 7, 7] // Receipt completion independently rechecks its canonical header.
        } else {
            (1..=8).rev().collect()
        };
        assert_eq!(*requests.lock().unwrap(), expected);
    }
}

/// A real L1-to-L2 bridge mint on Base Sepolia: the deposit transaction (type `0x7e`)
/// `0x63fa…cb88`, from the aliased L1CrossDomainMessenger (`0xC34855F4De64F1840e5686e64278da901e261f20`
/// plus `0x1111000000000000000000000000000000001111`), mints 500 units to `0x3c0f…ed34`.
const BRIDGE_MINT: B256 =
    b256!("0x63fac1334834dc776a3fc9a524efa886fb365d170e2f50acb4524f08456ecb88");

fn bridge_mint_transfer() -> TransferLog {
    TransferLog {
        tx_hash: BRIDGE_MINT,
        receipt_log_index: 0,
        log_index: 1,
        block_number: 47_297_199,
        block_hash: b256!("0x92536ca815a609fb99feaab4d6339ce4fa0ea7174328e013ade3e2241f131125"),
        block_time: DateTime::parse_from_rfc3339("2026-09-25T18:58:06Z")
            .expect("time")
            .into(),
        tx_from: address!("0xd45955f4de64f1840e5686e64278da901e263031"),
        // The receipt's `depositNonce`: the sender's nonce before the deposit ran.
        tx_nonce: 724_602,
        token: address!("0x94b1febed36174422fdb48000c620fc8432b7121"),
        from: Address::ZERO,
        to: address!("0x3c0fe91b38c2f708d360f5724208fa7ecaa6ed34"),
        amount: AtomicAmount::new(U256::from(500)),
    }
}

#[tokio::test]
async fn deposit_type_requires_chain_specific_and_complete_receipt_evidence() {
    let receipt = base_sepolia("bridge-mint-receipt");
    let mut missing_nonce = receipt.clone();
    missing_nonce
        .as_object_mut()
        .unwrap()
        .remove("depositNonce");
    let mut changed = receipt.clone();
    changed["logs"][0]["data"] = serde_json::json!(B256::ZERO);
    let mut missing_index = receipt.clone();
    missing_index["logs"][0]["logIndex"] = Value::Null;
    for (chain, answer) in [
        (137, receipt.clone()),
        (42_220, receipt),
        (42_220, missing_nonce),
        (137, changed),
        (137, missing_index),
        (137, Value::Null),
    ] {
        let (reader, server, _) = replay_chain(
            chain,
            vec![
                ("eth_getTransactionReceipt", answer.clone()),
                ("eth_getBlockByHash", base_sepolia("block-47297199")),
            ],
            vec![],
        )
        .await;
        let expected = bridge_mint_transfer();
        let result = reader.complete(RawTransfer::from(&expected)).await;
        if answer == base_sepolia("bridge-mint-receipt") {
            match chain {
                137 => assert!(matches!(result, Ok(Completion::System(_)))),
                _ => assert!(matches!(result, Ok(Completion::Payment(log)) if log == expected)),
            }
        } else {
            assert!(result.is_err());
        }
        server.abort();
    }
}

// The node records no `eth_getTransactionByHash` answer: the Ethereum network's transaction
// types refuse a deposit, and its origin is read from the receipt alone.
#[tokio::test]
async fn an_op_stack_deposit_transfer_takes_its_origin_from_the_receipt() {
    let answers = vec![
        ("eth_getLogs", base_sepolia("bridge-mint-logs")),
        (
            "eth_getTransactionReceipt",
            base_sepolia("bridge-mint-receipt"),
        ),
        ("eth_getBlockByHash", base_sepolia("block-47297199")),
    ];
    let (scanner, scanner_node) = replay_node(answers.clone(), Vec::new()).await;
    let (confirm, confirm_node) = replay_node(answers, Vec::new()).await;
    let recipient = address!("0x3c0fe91b38c2f708d360f5724208fa7ecaa6ed34");
    let logs = scanner
        .transfer_logs_to(&[recipient], 47_297_199, 47_297_199)
        .await;
    let lookup = confirm.receipt_transfer(BRIDGE_MINT, 0).await;
    scanner_node.abort();
    confirm_node.abort();

    let transfer = bridge_mint_transfer();
    assert_eq!(logs.expect("transfer logs"), vec![transfer.clone()]);
    assert_eq!(
        lookup.expect("receipt lookup"),
        ReceiptLookup::Included {
            block_number: 47_297_199,
            block_hash: transfer.block_hash,
            status: true,
            block_time: transfer.block_time,
            tx_from: transfer.tx_from,
            tx_nonce: transfer.tx_nonce,
            transfer: Some(Box::new(transfer)),
        }
    );
}

// Base Sepolia's L1 attributes deposit, the first transaction of the incident's block: a
// system deposit without logs, which the confirm step may read at any receipt position.
#[tokio::test]
async fn an_op_stack_deposit_receipt_without_a_transfer_is_included() {
    let (reader, node) = replay_node(
        vec![
            (
                "eth_getTransactionReceipt",
                base_sepolia("l1-attributes-receipt"),
            ),
            ("eth_getBlockByHash", base_sepolia("block-47445875")),
        ],
        Vec::new(),
    )
    .await;
    let lookup = reader
        .receipt_transfer(
            b256!("0x492bed3f97b8258ada814f12d8d87d4df6f6668b112597f1b14c245e06643421"),
            0,
        )
        .await;
    node.abort();

    assert!(matches!(
        lookup.expect("receipt lookup"),
        ReceiptLookup::Included {
            block_number: 47_445_875,
            transfer: None,
            ..
        }
    ));
}

#[tokio::test]
async fn a_deposit_receipt_without_its_nonce_is_refused() {
    let mut receipt = base_sepolia("bridge-mint-receipt");
    receipt
        .as_object_mut()
        .expect("receipt object")
        .remove("depositNonce");
    let (reader, node) = replay_node(
        vec![
            ("eth_getLogs", base_sepolia("bridge-mint-logs")),
            ("eth_getTransactionReceipt", receipt),
            ("eth_getBlockByHash", base_sepolia("block-47297199")),
        ],
        Vec::new(),
    )
    .await;
    let recipient = address!("0x3c0fe91b38c2f708d360f5724208fa7ecaa6ed34");
    let logs = reader
        .transfer_logs_to(&[recipient], 47_297_199, 47_297_199)
        .await;
    node.abort();

    assert_eq!(logs, Err(ChainError::MissingField("receipt.depositNonce")));
}

/// Accepts every request and never answers, like a provider whose connection stalls.
async fn hanging_node(
    request_timeout: Duration,
) -> (
    FinalizedReader,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    use axum::Router;
    use axum::routing::post;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("local listener binds");
    let address = listener.local_addr().expect("listener address");
    let node = Router::new().route("/rpc", post(std::future::pending::<String>));
    let server = tokio::spawn(async move { axum::serve(listener, node).await });
    let client = EvmClient::with_timeout(&format!("http://{address}/rpc"), request_timeout)
        .expect("production adapter accepts URL")
        .with_provider("provider-a");
    (FinalizedReader::new(Arc::new(client)), server)
}

#[tokio::test]
async fn every_reader_request_times_out_instead_of_hanging() {
    let (reader, node) = hanging_node(Duration::from_millis(200)).await;
    let address = Address::repeat_byte(1);
    let reads = async {
        let tokens = BTreeSet::from([address]);
        vec![
            reader.latest_head().await.map(drop),
            reader.safe_head().await.map(drop),
            reader.finalized_head().await.map(drop),
            reader.transfer_logs_to(&[address], 1, 1).await.map(drop),
            reader
                .token_transfers(&[address], &tokens, 1, 1)
                .await
                .map(drop),
            reader
                .factory_logs(address, &[address], 1, 1)
                .await
                .map(drop),
            reader.receipt_transfer(B256::ZERO, 0).await.map(drop),
        ]
    };
    let results = timeout(Duration::from_secs(10), reads)
        .await
        .expect("every read is bounded");
    node.abort();

    for result in results {
        let error = result.expect_err("a provider that never answers fails the read");
        assert!(matches!(error, ChainError::Transport(_)), "{error:?}");
        assert!(error.to_string().contains("timeout"), "{error}");
        assert!(!error.is_rate_limited(), "{error}");
    }
}

// On 2026-09-29 the gateway answered `finalized` 47446696, then 47446540 for minutes, while
// provider B answered 47446696 with the same hash: a lagging node, not a finality violation.
// Marking the provider unusable for good stopped Base Sepolia's scanner.
#[tokio::test]
async fn a_gateway_flapping_between_finalized_heads_is_refused_then_used_again() {
    let (reader, server) = replay_node(
        Vec::new(),
        vec![
            base_sepolia("finalized-47446696"),
            base_sepolia("finalized-47446540"),
            base_sepolia("finalized-47446540"),
            base_sepolia("finalized-47446696"),
        ],
    )
    .await;
    let mut heads = Vec::new();
    for _ in 0..4 {
        heads.push(reader.finalized_head().await.map(|head| head.number));
    }
    server.abort();

    let stale = Err(ChainError::FinalizedHeadRegressed {
        previous: 47_446_696,
        current: 47_446_540,
    });
    assert_eq!(
        heads,
        vec![Ok(47_446_696), stale.clone(), stale, Ok(47_446_696)]
    );
}

// The incident's payment, read as the per-block scan and the confirm step read it: a type-2
// transaction whose OP-stack receipt carries the L1 fee fields, with `blockTimestamp` on the log.
#[tokio::test]
async fn base_sepolia_transfer_decodes_from_recorded_answers() {
    let answers = vec![
        ("eth_getLogs", base_sepolia("transfer-logs")),
        ("eth_getTransactionReceipt", base_sepolia("receipt")),
        ("eth_getTransactionByHash", base_sepolia("transaction")),
        ("eth_getBlockByHash", base_sepolia("block-47445875")),
    ];
    let (scanner, scanner_node) = replay_node(answers.clone(), Vec::new()).await;
    let (confirm, confirm_node) = replay_node(answers, Vec::new()).await;
    let recipient = address!("0xfa810b787da3f2ca13fc13082762e78c4104ab10");
    let tx_hash = b256!("0x4b6cf1a33019535930118d535e51966a0405d78874213f5e34e5df2eb223902f");
    let logs = scanner
        .transfer_logs_to(&[recipient], 47_445_875, 47_445_875)
        .await;
    let lookup = confirm.receipt_transfer(tx_hash, 0).await;
    scanner_node.abort();
    confirm_node.abort();

    let block_hash = b256!("0xcac908304ca374430510276e42beb9f0f28596b6d925097e9b192913c6d195a2");
    let payer = address!("0x1d49cc344c26be92c0f941064412dd258f026b96");
    let transfer = TransferLog {
        tx_hash,
        receipt_log_index: 0,
        log_index: 35,
        block_number: 47_445_875,
        block_hash,
        block_time: DateTime::parse_from_rfc3339("2026-09-29T05:33:58Z")
            .expect("time")
            .into(),
        tx_from: payer,
        tx_nonce: 4,
        token: address!("0x1a6f260377e42ead1418c7c1afdfd5de371a9284"),
        from: payer,
        to: recipient,
        amount: AtomicAmount::new(U256::from(81_209_600_000_000_000_000_u128)),
    };
    assert_eq!(logs.expect("transfer logs"), vec![transfer.clone()]);
    assert_eq!(
        lookup.expect("receipt lookup"),
        ReceiptLookup::Included {
            block_number: 47_445_875,
            block_hash,
            status: true,
            block_time: transfer.block_time,
            tx_from: transfer.tx_from,
            tx_nonce: transfer.tx_nonce,
            transfer: Some(Box::new(transfer)),
        }
    );
}

#[tokio::test]
async fn receipt_evidence_rejects_a_forged_transaction_chain_and_failed_status() {
    let tx = b256!("0x4b6cf1a33019535930118d535e51966a0405d78874213f5e34e5df2eb223902f");
    for wrong_chain in [true, false] {
        let mut transaction = base_sepolia("transaction");
        let mut receipt = base_sepolia("receipt");
        if wrong_chain {
            transaction["chainId"] = serde_json::json!("0x1");
        } else {
            receipt["status"] = serde_json::json!("0x0");
        }
        let (reader, task) = replay_node(
            vec![
                ("eth_getTransactionReceipt", receipt),
                ("eth_getTransactionByHash", transaction),
                ("eth_getBlockByHash", base_sepolia("block-47445875")),
            ],
            Vec::new(),
        )
        .await;
        let result = reader.receipt_transfer(tx, 0).await;
        task.abort();
        if wrong_chain {
            assert!(matches!(
                result,
                Err(ChainError::Reorganized("receipt transaction identity"))
            ));
        } else {
            assert!(matches!(
                result,
                Ok(ReceiptLookup::Included {
                    status: false,
                    transfer: None,
                    ..
                })
            ));
        }
    }
}

#[test]
fn address_chunks_never_exceed_one_thousand() {
    let addresses = vec![Address::ZERO; 2_001];
    let sizes = addresses
        .chunks(MAX_ADDRESSES_PER_REQUEST)
        .map(<[Address]>::len)
        .collect::<Vec<_>>();
    assert_eq!(sizes, vec![1_000, 1_000, 1]);
}

#[test]
fn configuration_never_echoes_an_invalid_url() {
    let secret = "not a url with api-key=secret";
    let error = EvmClient::new(secret).expect_err("invalid URL must fail");
    assert_eq!(error, ChainError::InvalidUrl);
    assert!(!error.to_string().contains(secret));
}

const SECRET: &str = "rpc-secret-token";

/// Serves every JSON-RPC request with `status` and the JSON-RPC `error` object, behind a
/// URL carrying `SECRET` in its credentials and query.
async fn mock_node(
    status: u16,
    error: &'static str,
) -> (EvmClient, tokio::task::JoinHandle<std::io::Result<()>>) {
    use axum::Router;
    use axum::http::{StatusCode, header};
    use axum::routing::post;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("local listener binds");
    let address = listener.local_addr().expect("listener address");
    let status = StatusCode::from_u16(status).expect("valid status");
    let body = format!(r#"{{"jsonrpc":"2.0","id":0,"error":{error}}}"#);
    let node = Router::new().route(
        "/rpc",
        post(move || async move { (status, [(header::CONTENT_TYPE, "application/json")], body) }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, node).await });
    let client = EvmClient::new(&format!(
        "http://user:{SECRET}@{address}/rpc?api_key={SECRET}"
    ))
    .expect("production adapter accepts URL")
    .with_provider("provider-a");
    (client, server)
}

/// One `eth_call` the mock node answered: the block tag and each aggregated call's
/// `allowFailure` flag.
type ObservedCall = (Value, Vec<bool>);

/// Answers like Tenderly's public Sepolia gateway (staging's provider A): a JSON-RPC batch
/// carrying more than five `eth_call`s is refused with `429` and one `-32005` object, while
/// single requests are served. A single `eth_call` must be Multicall3 `aggregate3`; every
/// aggregated call returns the word `1`, and the node records what it answered.
async fn batch_capped_node() -> (
    EvmClient,
    Arc<Mutex<Vec<ObservedCall>>>,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    use alloy::providers::bindings::IMulticall3::{Result as Call3Result, aggregate3Call};
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};

    fn answer(request: &Value, observed: &Mutex<Vec<ObservedCall>>) -> Value {
        let transaction = &request["params"][0];
        let input = transaction
            .get("input")
            .or_else(|| transaction.get("data"))
            .and_then(Value::as_str)
            .and_then(|input| input.parse::<Bytes>().ok());
        let aggregate = input.and_then(|input| aggregate3Call::abi_decode(&input).ok());
        let (true, Some(aggregate)) = (
            transaction["to"].as_str().and_then(|to| to.parse().ok()) == Some(MULTICALL3),
            aggregate,
        ) else {
            return serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "error": {
                "code": -32000, "message": "only Multicall3 aggregate3 is served"}});
        };
        observed.lock().expect("observed calls").push((
            request["params"][1].clone(),
            aggregate
                .calls
                .iter()
                .map(|call| call.allowFailure)
                .collect(),
        ));
        let word = Bytes::from(U256::from(1).to_be_bytes::<32>());
        let results = aggregate
            .calls
            .iter()
            .map(|_| Call3Result {
                success: true,
                returnData: word.clone(),
            })
            .collect::<Vec<_>>();
        let output = Bytes::from(aggregate3Call::abi_encode_returns(&results));
        serde_json::json!({"jsonrpc": "2.0", "id": request["id"], "result": output})
    }

    let observed = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("local listener binds");
    let address = listener.local_addr().expect("listener address");
    let node = Router::new().route(
        "/rpc",
        post({
            let observed = Arc::clone(&observed);
            move |Json(body): Json<Value>| async move {
                let Some(batch) = body.as_array() else {
                    return (StatusCode::OK, Json(answer(&body, &observed)));
                };
                let calls = batch
                    .iter()
                    .filter(|request| request["method"] == "eth_call")
                    .count();
                if calls > 5 {
                    let refusal = serde_json::json!({"jsonrpc": "2.0", "id": 0, "error": {
                        "code": -32005, "message": "rate limit exceeded"}});
                    return (StatusCode::TOO_MANY_REQUESTS, Json(refusal));
                }
                let answers = batch
                    .iter()
                    .map(|request| answer(request, &observed))
                    .collect();
                (StatusCode::OK, Json(answers))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, node).await });
    let client = EvmClient::new(&format!("http://{address}/rpc"))
        .expect("production adapter accepts URL")
        .with_provider("provider-a");
    (client, observed, server)
}

#[tokio::test]
async fn balance_reads_never_depend_on_provider_batch_limits() {
    let (client, observed, server) = batch_capped_node().await;
    let count = MULTICALL_CHUNK + 1;
    let addresses = (0..count)
        .map(|index| Address::with_last_byte(u8::try_from(index % 256).expect("byte")))
        .collect::<Vec<_>>();

    let tokens = client
        .token_balances(Address::ZERO, &addresses, BlockNumberOrTag::Number(7))
        .await;
    server.abort();

    assert_eq!(tokens.expect("token balances"), vec![U256::from(1); count]);
    // One aggregate3 `eth_call` per chunk, at the read's block, where no call may fail.
    let observed = observed.lock().expect("observed calls").clone();
    let shape = observed
        .iter()
        .map(|(block, calls)| (block.clone(), calls.len()))
        .collect::<Vec<_>>();
    assert_eq!(
        shape,
        vec![
            (Value::from("0x7"), MULTICALL_CHUNK),
            (Value::from("0x7"), 1),
        ]
    );
    assert!(
        observed
            .iter()
            .all(|(_, calls)| calls.iter().all(|allow| !allow))
    );
}

fn assert_redacted(error: &ChainError, client: &EvmClient) {
    for rendered in [error.to_string(), format!("{error:?} {client:?}")] {
        assert!(!rendered.contains(SECRET), "{rendered}");
        assert!(!rendered.contains("127.0.0.1"), "{rendered}");
    }
}

async fn receipt_error(status: u16, error: &'static str) -> ChainError {
    let (client, server) = mock_node(status, error).await;
    let result = client.receipt(B256::ZERO).await;
    server.abort();
    let error = result.expect_err("node rejects the request");
    assert_redacted(&error, &client);
    error
}

#[tokio::test]
async fn node_rejection_reason_reaches_the_operator_without_the_url() {
    let error = receipt_error(200, r#"{"code":-32000,"message":"header not found"}"#).await;
    let display = error.to_string();
    assert!(
        display.contains(
            "transaction receipt failed for provider `provider-a` \
             (JSON-RPC error -32000: header not found)"
        ),
        "{display}"
    );
}

// alloy 2 surfaces a JSON-RPC error body on a non-2xx response as that JSON-RPC error, not as
// an HTTP error, so the classification must rest on the payload alone.
#[tokio::test]
async fn http_errors_with_a_json_rpc_body_keep_their_rate_limit_class() {
    let error = receipt_error(502, r#"{"code":-32603,"message":"upstream failed"}"#).await;
    assert!(matches!(error, ChainError::Transport(_)), "{error:?}");
    assert!(!error.is_rate_limited(), "{error:?}");

    let error = receipt_error(429, r#"{"code":-32005,"message":"request rate exceeded"}"#).await;
    assert!(matches!(error, ChainError::Transport(_)), "{error:?}");
    // Alloy returns its bounded exhaustion error after the single retry layer stops.
    // Exact retries and HTTP classification are exercised by endpoint::tests.
}
