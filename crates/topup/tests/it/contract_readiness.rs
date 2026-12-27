//! A complete dual contract mismatch freezes only its chain; lifting requires a fresh check.
use crate::support;
use crate::support::api::{self, Api};
use crate::support::routes;
use crate::support::server::{Server, rpc_block, rpc_result};
use crate::support::sql;
use alloy_primitives::Address;
use anyhow::{Result, ensure};
use axum::{Json, Router, http::StatusCode, routing::post};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};
use topup::{chain_rpc::ChainRpc, contracts, db, routes::RouteSet};
use topup_adapters::chain::evm::{EvmClient, MULTICALL3};
use topup_core::route::RouteFile;

struct Node {
    client: Arc<EvmClient>,
    mode: Arc<AtomicU8>,
    _server: Server,
}
/// Checks the contracts of `route` with `read` and `verify` as chain 1's two providers.
async fn check(pool: &PgPool, read: &Node, verify: &Node, route: &RouteFile) -> Result<bool> {
    Ok(contracts::check_and_enforce(
        pool,
        &read.client,
        &verify.client,
        1,
        std::slice::from_ref(route),
    )
    .await?)
}

async fn node(route: &RouteFile) -> Result<Node> {
    let templates: Value =
        serde_json::from_str(include_str!("../fixtures/rpc-probe-contract-code.json"))?;
    let multicall: Value =
        serde_json::from_str(include_str!("../../../../deploy/contracts/multicall3.json"))?;
    let c = &route.chain.contracts;
    let mut codes = BTreeMap::new();
    for (address, name, immutable, offsets) in [
        (
            c.forwarder_factory,
            "ForwarderFactory",
            c.implementation,
            vec![105, 480, 606, 887],
        ),
        (
            c.implementation,
            "Forwarder",
            c.forwarder_factory,
            vec![208, 319],
        ),
    ] {
        let mut code = hex::decode(templates[name].as_str().unwrap().trim_start_matches("0x"))?;
        for offset in offsets {
            code[offset..offset + 32].copy_from_slice(immutable.into_word().as_slice());
        }
        codes.insert(address, format!("0x{}", hex::encode(code)));
    }
    codes.insert(
        MULTICALL3,
        multicall["runtime_code"].as_str().unwrap().to_owned(),
    );
    let factory = c.forwarder_factory;
    let mode = Arc::new(AtomicU8::new(0));
    let observed = mode.clone();
    let answer = move |Json(request): Json<Value>| {
        let mode = observed.load(Ordering::SeqCst);
        let hash = format!("0x{}", "11".repeat(32));
        let result = match request["method"].as_str().unwrap() {
            "eth_chainId" => json!("0x1"),
            "eth_getBlockByNumber" => {
                let mut block = rpc_block(100, 100);
                block["hash"] = json!(hash);
                block
            }
            "eth_getCode" => {
                assert_eq!(
                    request["params"][1],
                    json!({"blockHash": hash, "requireCanonical": true})
                );
                let address: Address =
                    serde_json::from_value(request["params"][0].clone()).unwrap();
                let missing =
                    (mode == 1 && address == factory) || (mode == 2 && address == MULTICALL3);
                if missing {
                    json!("0x00")
                } else {
                    json!(codes[&address])
                }
            }
            method => panic!("unexpected RPC {method}"),
        };
        let unavailable = json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "error": {"code": -32000, "message": "unavailable"},
        });
        let answer = match mode {
            3 => Json(unavailable),
            _ => rpc_result(&request, result),
        };
        async move { answer }
    };
    let api = Router::new().route("/", post(answer));
    let server = Server::start(api).await?;
    let client = Arc::new(EvmClient::new(&server.url)?.with_chain_id(1));
    client.contract_checked(false);
    Ok(Node {
        client,
        mode,
        _server: server,
    })
}
#[tokio::test]
async fn agreement_freezes_and_disagreement_or_unavailability_only_blocks_readiness() -> Result<()>
{
    support::with_database(async |d| {
        let pool = &d.app_pool;
        let route = routes::pha();
        let a = node(&route).await?;
        let b = node(&route).await?;
        a.mode.store(1, Ordering::SeqCst);
        ensure!(!check(pool, &a, &b, &route).await?);
        ensure!(!topup::reconciler::chain_is_blocked(pool, 1).await?);
        ensure!(!a.client.ready() && !b.client.ready());
        b.mode.store(3, Ordering::SeqCst);
        ensure!(!check(pool, &a, &b, &route).await?);
        ensure!(!topup::reconciler::chain_is_blocked(pool, 1).await?);
        b.mode.store(1, Ordering::SeqCst);
        ensure!(!check(pool, &a, &b, &route).await?);
        let row: (String, String) = sql::row(
            pool,
            "SELECT scope,check_name FROM reconciliation_blocks WHERE chain_id=1",
        )
        .await?;
        ensure!(row == ("chain".into(), "contract_code_mismatch".into()));
        ensure!(topup::reconciler::chain_is_blocked(pool, 1).await?);
        ensure!(!topup::reconciler::chain_is_blocked(pool, 8453).await?);
        let mut tx = pool.begin().await?;
        ensure!(
            db::chain_reads::admit_address(&mut tx, 1, 1000)
                .await
                .is_err()
        );
        tx.rollback().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn audited_lift_refuses_before_a_passing_fresh_dual_check() -> Result<()> {
    support::with_database(async |d| {
        let pool = &d.app_pool;
        let route = routes::pha();
        let a = node(&route).await?;
        let b = node(&route).await?;
        a.mode.store(2, Ordering::SeqCst);
        b.mode.store(2, Ordering::SeqCst);
        check(pool, &a, &b, &route).await?;
        let routes = Arc::new(
            RouteSet::with_rpc(
                vec![route],
                BTreeMap::from([(
                    1,
                    ChainRpc {
                        max_issued_addresses: 1000,
                        read: a.client.clone(),
                        verify: b.client.clone(),
                    },
                )]),
            )
            .map_err(anyhow::Error::msg)?,
        );
        let api = Api::new(api::state(pool, routes.clone()));
        let path = "/v1/admin/reconciliation_blocks/chain:1/lift";
        let lift = async |reason: &str| api.admin_post(path, &json!({"reason": reason})).await;
        lift("recheck still mismatched")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        ensure!(topup::reconciler::chain_is_blocked(pool, 1).await?);
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM audit WHERE action='reconciliation_block.lift'"
            )
            .await?
                == 0
        );
        a.mode.store(0, Ordering::SeqCst);
        b.mode.store(0, Ordering::SeqCst);
        lift("reviewed deployment repaired")
            .await?
            .expect(StatusCode::OK)?;
        ensure!(!topup::reconciler::chain_is_blocked(pool, 1).await?);
        ensure!(routes.chain_ready(1));
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM audit WHERE action='reconciliation_block.lift'"
            )
            .await?
                == 1
        );
        Ok(())
    })
    .await
}
