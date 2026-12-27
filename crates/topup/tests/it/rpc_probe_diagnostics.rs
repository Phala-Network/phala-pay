//! The CLI preserves sanitized endpoint failures on stderr, leaving stdout for JSON.
use crate::support;
use crate::support::server::{Server, rpc_result};
use anyhow::{Context, Result, ensure};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn rpc_check_reports_every_wrong_chain_endpoint_without_retry_or_secrets() -> Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let answer = move |Json(request): Json<Value>| {
        count.fetch_add(1, Ordering::SeqCst);
        async move { rpc_result(&request, json!("0x7a69")) }
    };
    let node = Server::start(Router::new().route("/secret-key", post(answer))).await?;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/environments/phala-network/staging/topup-okms/topup.yaml");
    let mut config: Value = serde_json::from_str(
        &topup::config::Config::load(&path)
            .map_err(anyhow::Error::msg)?
            .resolved_json()
            .map_err(anyhow::Error::msg)?,
    )?;
    let tls = support::tls::RpcTlsProxy::start(&node.url)?;
    let mut expected_endpoint_ids = Vec::new();
    for chain in config["rpc"].as_array_mut().context("RPC chains")? {
        for (role, url) in [("read", &tls.read_url), ("verify", &tls.verify_url)] {
            chain[role]["url"] = json!(format!("{url}/{{key}}"));
            expected_endpoint_ids.push(
                chain[role]["id"]
                    .as_str()
                    .context("endpoint id")?
                    .to_owned(),
            );
        }
    }
    let certificate = tls.certificate.clone();
    let encoded = serde_json::to_vec(&config)?;
    let output = tokio::task::spawn_blocking(move || -> Result<_> {
        use std::io::Write;
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_topup"))
            .args(["rpc", "check", "--config", "/dev/stdin"])
            .env("TOPUP_RPC_ANKR_KEY", "secret-key")
            .env("TOPUP_RPC_INFURA_KEY", "secret-key")
            .env("SSL_CERT_FILE", certificate)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        child.stdin.take().context("stdin")?.write_all(&encoded)?;
        Ok(child.wait_with_output()?)
    })
    .await??;
    ensure!(!output.status.success());
    ensure!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr)?;
    for endpoint in &expected_endpoint_ids {
        ensure!(
            stderr.contains(&format!("{endpoint}: chain id: endpoint identity mismatch")),
            "{stderr}"
        );
    }
    ensure!(
        !stderr.contains("secret-key") && !stderr.contains("http://"),
        "{stderr}"
    );
    ensure!(
        calls.load(Ordering::SeqCst) == expected_endpoint_ids.len(),
        "wrong chain must never retry"
    );
    Ok(())
}
