//! One provider account's per-second limit, shared by every endpoint that bills it.
//!
//! It sits below the retry layer, as Alloy's `ThrottleLayer` does, so retries count too. That layer
//! counts requests; providers also bill by method, so this one sums each method's cost.

use std::collections::VecDeque;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::Instant;

/// One second, and 100 ms for requests that reach the provider closer together than they left.
const WINDOW: Duration = Duration::from_millis(1_100);

/// Admits requests in order while those sent in the last [`WINDOW`] cost at most `budget`.
#[derive(Debug)]
pub struct RateLimiter {
    budget: u64,
    cost: fn(&str) -> u64,
    sent: Mutex<VecDeque<(Instant, u64)>>,
}

impl RateLimiter {
    /// A limiter for `budget` units a second, at `cost` units a method. A packet that costs more
    /// than the whole budget is sent alone in its window.
    #[must_use]
    pub fn new(budget: u64, cost: fn(&str) -> u64) -> Self {
        Self {
            budget,
            cost,
            sent: Mutex::default(),
        }
    }

    /// Waits for room for one packet and takes it.
    pub(super) async fn acquire(&self, methods: &[&'static str]) {
        let cost = methods
            .iter()
            .fold(0_u64, |sum, method| sum.saturating_add((self.cost)(method)));
        // The lock is fair and held while waiting, so packets leave in the order they came.
        let mut sent = self.sent.lock().await;
        loop {
            while sent.front().is_some_and(|(at, _)| at.elapsed() >= WINDOW) {
                sent.pop_front();
            }
            let used = sent
                .iter()
                .fold(0_u64, |sum, (_, cost)| sum.saturating_add(*cost));
            match sent.front() {
                Some((oldest, _)) if used.saturating_add(cost) > self.budget => {
                    tokio::time::sleep(WINDOW.saturating_sub(oldest.elapsed())).await;
                }
                _ => break,
            }
        }
        sent.push_back((Instant::now(), cost));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::evm::EvmClient;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use serde_json::{Value, json};
    use std::sync::Arc;

    /// Two chains on one account, every first attempt refused: no second holds more than the budget.
    #[tokio::test]
    async fn endpoints_of_an_account_share_its_limit_retries_included() {
        let arrivals = Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = arrivals.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let node = Router::new().route(
            "/",
            post(move |Json(request): Json<Value>| {
                let captured = captured.clone();
                async move {
                    let mut arrivals = captured.lock().unwrap();
                    arrivals.push(Instant::now());
                    let status = if arrivals.len() <= 4 {
                        StatusCode::TOO_MANY_REQUESTS
                    } else {
                        StatusCode::OK
                    };
                    (
                        status,
                        Json(json!({"jsonrpc": "2.0", "id": request["id"], "result": "0x1"})),
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, node).await.unwrap() });
        // Six units at two a call: three calls a second.
        let limiter = Arc::new(RateLimiter::new(6, |_| 2));
        let clients = [1, 8453].map(|chain| {
            let client = EvmClient::new(&url).unwrap().with_chain_id(chain);
            client.limit_rate_with(&limiter);
            client
        });
        let mut calls = tokio::task::JoinSet::new();
        for client in clients.iter().cycle().take(6) {
            let client = client.clone();
            calls.spawn(async move { client.latest_head().await });
        }
        while let Some(result) = calls.join_next().await {
            assert_eq!(result.unwrap().unwrap(), 1);
        }
        server.abort();
        let arrivals = arrivals.lock().unwrap();
        assert_eq!(arrivals.len(), 10, "six calls and four retries");
        for burst in arrivals.windows(4) {
            assert!(burst[3] - burst[0] >= Duration::from_secs(1));
        }
    }
}
