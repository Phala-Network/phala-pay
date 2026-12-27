//! HTTP servers a test runs for the service to call: webhook receivers and JSON-RPC nodes.

use std::sync::Arc;

use alloy_primitives::{B256, U256};
use anyhow::Result;
use axum::Router;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use topup_adapters::chain::evm::{EvmClient, FinalizedReader};

/// Serves a router on a free local port until it is dropped.
pub struct Server {
    /// `http://127.0.0.1:<port>`, without a path.
    pub url: String,
    task: JoinHandle<std::io::Result<()>>,
}

impl Server {
    pub async fn start(router: Router) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let task = tokio::spawn(async move { axum::serve(listener, router).await });
        Ok(Self { url, task })
    }

    /// Reads the chain of the JSON-RPC node at `path`.
    pub fn reader(&self, path: &str) -> Result<FinalizedReader> {
        let client = EvmClient::new(&format!("{}{path}", self.url))?;
        Ok(FinalizedReader::new(Arc::new(client)))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The JSON-RPC answer `result` to `request`.
pub fn rpc_result(request: &Value, result: Value) -> axum::Json<Value> {
    axum::Json(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
}

/// The empty block `number`, whose hash is its number, as `eth_getBlockBy…` answers it.
pub fn rpc_block(number: u64, timestamp: u64) -> Value {
    let word = |number: u64| format!("{:#x}", B256::from(U256::from(number)));
    json!({
        "hash": word(number),
        "parentHash": word(number.saturating_sub(1)),
        "sha3Uncles": word(0),
        "miner": "0x0000000000000000000000000000000000000000",
        "stateRoot": word(0),
        "transactionsRoot": word(0),
        "receiptsRoot": word(0),
        "logsBloom": format!("0x{}", "00".repeat(256)),
        "difficulty": "0x0",
        "number": format!("0x{number:x}"),
        "gasLimit": "0x1c9c380",
        "gasUsed": "0x0",
        "timestamp": format!("0x{timestamp:x}"),
        "extraData": "0x",
        "mixHash": word(0),
        "nonce": "0x0000000000000000",
        "transactions": [],
        "uncles": [],
    })
}
