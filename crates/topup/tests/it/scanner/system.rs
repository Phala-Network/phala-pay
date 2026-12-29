//! Replay system receipts alongside a signed payment through the real RPC readers and PostgreSQL.
use super::*;
use crate::support::{
    fakes::{FixedPrice, Sanctions},
    server::{Server, rpc_block, rpc_result},
};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use topup::{
    pump::{Pump, PumpConfig, StepSet},
    reconciler::{CheckName, Reconciler, ReconciliationChain, ReconciliationError},
    steps::{
        confirm::ConfirmStep,
        screen::{ScreenRoute, ScreenStep},
    },
};
use topup_adapters::{
    chain::evm::{EvmClient, FinalizedReader, TransferRules},
    pricing::{Observation, PriceSource},
};
use topup_core::{
    money::{PRICE_SCALE, ScaledPrice},
    screening::SanctionsVerdict,
    valuation::{SourceId, UnixSeconds},
};

#[tokio::test]
#[tracing_test::traced_test]
async fn arbitrum_retryable_and_signed_payment() -> Result<()> {
    let receipts: Value = serde_json::from_str(include_str!(
        "../../../../adapters/tests/fixtures/arbitrum-synthetic.json"
    ))?;
    mixed_block(42161, receipts[3].clone(), 0, false).await?;
    ensure!(logs_contain("TopupSystemTransfer"));
    Ok(())
}

#[tokio::test]
#[tracing_test::traced_test]
async fn polygon_state_sync_and_signed_payment() -> Result<()> {
    let receipt = serde_json::from_str(include_str!(
        "../../../../adapters/tests/fixtures/polygon-state-sync.json"
    ))?;
    mixed_block(137, receipt, 4, false).await?;
    ensure!(logs_contain("TopupSystemTransfer"));
    Ok(())
}

#[tokio::test]
async fn arbitrum_system_and_signed_payment_share_forwarder() -> Result<()> {
    let receipts: Value = serde_json::from_str(include_str!(
        "../../../../adapters/tests/fixtures/arbitrum-synthetic.json"
    ))?;
    // The recorded 0x6a has no logs. Attach the recorded retryable's Transfer to it.
    let mut system = receipts[5].clone();
    assert_eq!(system["type"], "0x6a");
    let mut transfer = receipts[3]["logs"][0].clone();
    transfer["transactionHash"] = system["transactionHash"].clone();
    transfer["transactionIndex"] = system["transactionIndex"].clone();
    system["logs"] = json!([transfer]);
    mixed_block(42161, system, 0, true).await
}

#[tokio::test]
async fn polygon_state_sync_and_signed_payment_share_forwarder() -> Result<()> {
    let receipt = serde_json::from_str(include_str!(
        "../../../../adapters/tests/fixtures/polygon-state-sync.json"
    ))?;
    mixed_block(137, receipt, 4, true).await
}

struct Balances {
    bridge: Address,
    amount: U256,
    payer: Address,
    checked: AtomicU64,
}

#[async_trait::async_trait]
impl ReconciliationChain for Balances {
    async fn token_balances_pinned(
        &self,
        _: Address,
        addresses: &[Address],
        pin: B256,
    ) -> Result<Vec<U256>, ReconciliationError> {
        assert_eq!(pin, hash(100));
        Ok(addresses
            .iter()
            .map(|address| {
                if self.bridge == self.payer {
                    assert_eq!(*address, self.bridge);
                    self.checked.fetch_or(3, Ordering::Relaxed);
                    self.amount + U256::from(1000)
                } else if *address == self.bridge {
                    self.checked.fetch_or(1, Ordering::Relaxed);
                    self.amount
                } else {
                    assert_eq!(*address, self.payer);
                    self.checked.fetch_or(2, Ordering::Relaxed);
                    U256::from(1000)
                }
            })
            .collect())
    }
}

async fn mixed_block(chain_id: u64, mut system: Value, index: usize, shared: bool) -> Result<()> {
    let now = u64::try_from(Utc::now().timestamp())?;
    let block = rpc_block(100, now);
    let system_hash: B256 = serde_json::from_value(system["transactionHash"].clone())?;
    let transfer = &system["logs"][index];
    let topic: B256 = serde_json::from_value(transfer["topics"][2].clone())?;
    let bridge = Address::from_slice(&topic.as_slice()[12..]);
    let amount: U256 = serde_json::from_value(transfer["data"].clone())?;
    let token: Address = serde_json::from_value(transfer["address"].clone())?;
    let payer = if shared {
        bridge
    } else {
        Address::repeat_byte(0x23)
    };
    let recipients = BTreeSet::from([bridge, payer])
        .into_iter()
        .collect::<Vec<_>>();
    // Move both receipts to the test block. Only the signed transfer is retargeted.
    let [mut signed, mut tx, _]: [Value; 3] = serde_json::from_str(include_str!(
        "../../../../adapters/tests/fixtures/arbitrum-signed.json"
    ))?;
    tx["chainId"] = json!(format!("0x{chain_id:x}"));
    for receipt in [&mut signed, &mut system] {
        receipt["blockHash"] = block["hash"].clone();
        receipt["blockNumber"] = block["number"].clone();
        for log in receipt["logs"].as_array_mut().context("logs")? {
            log["blockHash"] = block["hash"].clone();
            log["blockNumber"] = block["number"].clone();
            log["blockTimestamp"] = block["timestamp"].clone();
        }
    }
    tx["blockHash"] = block["hash"].clone();
    tx["blockNumber"] = block["number"].clone();
    let payment = &mut signed["logs"][0];
    payment["logIndex"] = json!("0x300");
    payment["address"] = json!(token);
    payment["topics"][2] = json!(payer.into_word());
    payment["data"] = json!(hash(1000));
    let logs = json!([system["logs"][index], payment]);
    let node = Server::start(Router::new().route(
        "/{endpoint}",
        post(move |uri: axum::http::Uri, Json(request): Json<Value>| {
            let arg = &request["params"][0];
            let result = match request["method"].as_str().unwrap() {
                "eth_getBlockByNumber" | "eth_getBlockByHash" => block.clone(),
                "eth_blockNumber" => block["number"].clone(),
                "eth_getLogs" if arg["topics"][0] == logs[0]["topics"][0] => logs.clone(),
                "eth_getLogs" => json!([]),
                "eth_getTransactionReceipt" if arg == &system["transactionHash"] => {
                    let mut receipt = system.clone();
                    if uri.path() == "/disagree" {
                        receipt["from"] = json!(Address::repeat_byte(0x23));
                    }
                    receipt
                }
                "eth_getTransactionReceipt" if arg == &signed["transactionHash"] => signed.clone(),
                "eth_getTransactionByHash" if arg == &tx["hash"] => tx.clone(),
                _ => panic!("unexpected RPC {request}"),
            };
            async move { rpc_result(&request, result) }
        }),
    ))
    .await?;
    let reader = |endpoint: &str| -> Result<_> {
        Ok(FinalizedReader::new(Arc::new(
            EvmClient::new(&format!("{}/{endpoint}", node.url))?.with_chain_id(chain_id),
        )))
    };
    let read = reader("read")?;
    let verify = reader("verify")?;
    let rules = TransferRules {
        minimums: [(token, atomic(1))].into(),
        ignored_blocks: Default::default(),
    };
    ensure!(
        read.hint_receipt(system_hash)
            .await?
            .context("system receipt")?
            .complete(bridge, &rules)
            .await?
            .is_none()
    );
    let found = read
        .discovery_logs(&recipients, 100, 100, &rules, &BTreeSet::new())
        .await?;
    ensure!(found.len() == 1 && found[0].to == payer, "{found:?}");
    with_database(async |d| {
        let pool = &d.app_pool;
        let mut route = routes::in_cents(route());
        route.chain.chain_id = chain_id;
        route.asset.contract = token;
        let routes = Arc::new(RouteSet::new(vec![route.clone()]).map_err(anyhow::Error::msg)?);
        let chain = scanner::chain_routes(&routes).remove(0);
        let (account, _) = seed::merchant(pool, &NewAccount::named("mixed block"), &route).await?;
        for (address, byte) in recipients.iter().copied().zip(1_u8..) {
            let customer = seed::customer(pool, account.id, true, &byte.to_string()).await?;
            seed::insert_address(
                pool,
                &NewAddress {
                    chain_id,
                    address,
                    ..NewAddress::of(customer.id, byte)
                },
            )
            .await?;
        }
        seed::initialize_dual_chain(pool, chain_id).await?;
        db::chain_reads::advance_checkpoint(
            pool,
            chain_id,
            db::chain_reads::Boundary {
                number: 100,
                hash: hash(100),
                time: time(now),
            },
        )
        .await?;
        let price = |source: &str, value| -> Arc<dyn PriceSource> {
            Arc::new(FixedPrice(Observation {
                source: SourceId::new(source),
                price: ScaledPrice::new(value, PRICE_SCALE).unwrap(),
                observed_at: UnixSeconds::new(now),
            }))
        };
        let confirm = ConfirmStep::single(
            pool.clone(),
            route.clone(),
            reader("read")?,
            reader("verify")?,
            price("kraken", 10_000_000),
            Some(price("binance", 10_000_000)),
            Some(price("kraken", 100_000_000)),
        );
        let screen = ScreenStep::new(
            pool.clone(),
            [ScreenRoute::new(
                route,
                Arc::new(Sanctions(SanctionsVerdict::Clear)),
            )],
        )?;
        let pump = Pump::new(
            pool.clone(),
            routes.clone(),
            Arc::new(StepSet::new(Box::new(confirm), Box::new(screen))),
            PumpConfig::default(),
        )?;
        // Even agreement on the Transfer itself is insufficient if the receipt senders differ.
        let mismatch = reader("disagree")?;
        let failure = scanner::coverage_once(pool, &read, &mismatch, &chain).await;
        ensure!(
            matches!(failure, Err(scanner::ScannerError::Disagreement)),
            "{failure:?}"
        );
        ensure!(
            db::chain_reads::coverage(pool, chain_id)
                .await?
                .context("coverage")?
                .number
                == 0
        );
        for expected in [1, 0] {
            if expected == 0 {
                sql::execute(
                    pool,
                    "UPDATE addresses SET dual_covered_through=NULL, backfilled=false,
                     backfilled_through=NULL",
                )
                .await?;
            }
            let stats = scanner::coverage_once(pool, &read, &verify, &chain).await?;
            ensure!(stats.inserted == expected, "inserted {}", stats.inserted);
            ensure!(
                db::chain_reads::coverage(pool, chain_id)
                    .await?
                    .context("coverage")?
                    .number
                    == 100
            );
            pump.run_once().await?;
            pump.run_once().await?;
            let counts: (i64, i64, i64, String, i64) = sql::row(
                pool,
                "SELECT (SELECT count(*) FROM deposits),
                            (SELECT count(*) FROM events WHERE type='deposit.credited'),
                            (SELECT count(*) FROM ignored_transfer_samples),
                            sum(amount_atomic)::text,sum(event_count)::bigint
                     FROM ignored_transfer_totals",
            )
            .await?;
            ensure!(counts == (1, 1, 1, amount.to_string(), 1), "{counts:?}");
            let credited: String =
                sql::value(pool, "SELECT tx_hash FROM deposits WHERE state='credited'").await?;
            ensure!(credited == format!("{:#x}", found[0].tx_hash));
            let ignored: String =
                sql::value(pool, "SELECT tx_hash FROM ignored_transfer_samples").await?;
            ensure!(ignored == format!("{system_hash:#x}"));
        }
        let balances = Arc::new(Balances {
            bridge,
            amount,
            payer,
            checked: AtomicU64::new(0),
        });
        let reconciler = Reconciler::with_dependencies(
            pool.clone(),
            routes,
            [(chain_id, balances.clone() as Arc<dyn ReconciliationChain>)].into(),
        );
        let issues = reconciler.check(CheckName::CustodyBalance).await?;
        ensure!(issues.is_empty(), "{issues:?}");
        ensure!(balances.checked.load(Ordering::Relaxed) == 3);
        Ok(())
    })
    .await
}
