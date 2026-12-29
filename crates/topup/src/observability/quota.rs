//! Configured operational stop lines, provider billing units and per-second limits from
//! deploy/RPC.md.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::num::NonZeroU32;
use topup_adapters::chain::evm::rate_limit::RateLimiter;

/// Optional monitoring and per-second limits. Omitted deployments have neither.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaAlerts {
    /// Environment-wide newly observed deposits per UTC day (D); monitoring, not admission.
    pub deposits_per_day: Option<NonZeroU32>,
    /// Account allocations, aggregating the listed endpoint ids within this deployment. Those
    /// endpoints also share the account's per-second limit; the daily stop line only alerts.
    #[serde(default)]
    pub rpc: Vec<RpcQuota>,
}

/// An account's daily operational allocation, in its provider's billing units.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RpcQuota {
    /// Stable, bounded alert component, for example `ankr`.
    pub name: String,
    /// Exact configured endpoint ids sharing this account allocation.
    pub providers: Vec<String>,
    /// Unit weights from the provider's published billing schedule.
    pub unit: RpcUnit,
    /// Positive daily stop line; warning is at ceil(80% × stop_line).
    pub stop_line: NonZeroU32,
}

/// Billing schedule; unknown methods conservatively use the listed fallback rate.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcUnit {
    /// Ankr: one call per JSON-RPC method.
    Calls,
    /// BlockPI base RU (excludes log response-size surcharges).
    BlockpiRu,
    /// Infura: 255 credits for logs, 80 for other methods.
    InfuraCredits,
}

impl RpcUnit {
    /// This process's share of the account's published free-tier limit, leaving room for every
    /// process that sends on the same key at once (deploy/RPC.md, "Per-second limits").
    pub fn rate_limiter(self) -> RateLimiter {
        match self {
            // Ankr, 30 requests/s: production, staging and a deploy preflight of each.
            Self::Calls => RateLimiter::new(7, |_| 1),
            // BlockPI, 400 RU/s and 20 requests/s: the service and its preflight. At least 20 RU a
            // request keeps 200 RU within 10 requests.
            Self::BlockpiRu => RateLimiter::new(200, |method| {
                Self::BlockpiRu.weight(method).unsigned_abs().max(20)
            }),
            // Infura, 500 credits/s: the least that fits a log request.
            Self::InfuraCredits => RateLimiter::new(255, |method| {
                Self::InfuraCredits.weight(method).unsigned_abs()
            }),
        }
    }

    pub(super) fn weight(self, method: &str) -> i64 {
        match self {
            Self::Calls => 1,
            Self::InfuraCredits if method == "eth_getLogs" => 255,
            Self::InfuraCredits => 80,
            Self::BlockpiRu => match method {
                "eth_chainId" => 5,
                "eth_blockNumber" => 10,
                "eth_getCode" | "eth_getTransactionReceipt" => 15,
                "eth_getBlockByNumber" | "eth_getBlockByHash" | "eth_call" => 20,
                "eth_getLogs" => 50,
                _ => 35,
            },
        }
    }
}

impl QuotaAlerts {
    /// Omit disabled monitoring from resolved files so older binaries can still read them.
    pub fn is_disabled(&self) -> bool {
        self.deposits_per_day.is_none() && self.rpc.is_empty()
    }

    /// Validate bounded names and references to this deployment's exact endpoint ids.
    pub fn validate(&self, endpoints: &[crate::chain_rpc::ChainRpcSpec]) -> Result<(), String> {
        if self.rpc.len() > 8 {
            return Err("quota_alerts.rpc allows at most 8 allocations".into());
        }
        let ids: BTreeSet<_> = endpoints
            .iter()
            .flat_map(|chain| [&chain.read.id, &chain.verify.id])
            .collect();
        let mut names = BTreeSet::new();
        let mut assigned = BTreeSet::new();
        for quota in &self.rpc {
            if quota.name.is_empty()
                || quota.name.len() > 40
                || !quota
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || !names.insert(&quota.name)
            {
                return Err(
                    "quota_alerts.rpc names must be unique and match [a-z0-9-]{1,40}".into(),
                );
            }
            if quota.providers.is_empty()
                || quota
                    .providers
                    .iter()
                    .any(|id| !ids.contains(id) || !assigned.insert(id))
            {
                return Err(
                    "quota_alerts.rpc providers must name configured endpoints once".into(),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn endpoints_of_an_account_share_one_rate_limit() {
        for config in [
            include_str!(
                "../../../../deploy/environments/phala-network/production/topup-okms/topup.yaml"
            ),
            include_str!(
                "../../../../deploy/environments/phala-network/staging/topup-okms/topup.yaml"
            ),
        ] {
            let config = crate::config::Config::parse(config).unwrap();
            let clients = config
                .rpc
                .iter()
                .map(|rpc| {
                    // Different sealed names get distinct values even on the same account.
                    let pair = rpc.clients(|name| Some(format!("fixture-{name}"))).unwrap();
                    (rpc.chain_id, pair)
                })
                .collect();
            let routes = crate::routes::RouteSet::with_rpc(config.routes.clone(), clients)
                .unwrap()
                .with_quota_alerts(config.quota_alerts.clone());
            let first = routes.rpc().values().next().unwrap();
            for pair in routes.rpc().values() {
                assert!(pair.read.shares_rate_limit_with(&first.read));
                assert!(pair.verify.shares_rate_limit_with(&first.verify));
                assert!(!pair.read.shares_rate_limit_with(&pair.verify));
            }
        }
    }

    #[test]
    fn allocations_round_trip_and_reject_unknown_duplicate_or_unbounded_dimensions() {
        let configured = include_str!(
            "../../../../deploy/environments/phala-network/production/topup-okms/topup.yaml"
        );
        let config = crate::config::Config::parse(configured).unwrap();
        let again = crate::config::Config::parse(&config.resolved_json().unwrap()).unwrap();
        assert_eq!(again.quota_alerts.rpc[0].stop_line.get(), 34_950);
        let verify_keys: std::collections::BTreeMap<_, _> = again
            .rpc
            .iter()
            .map(|rpc| (rpc.chain_id, rpc.verify.sealed_key.as_str()))
            .collect();
        assert_eq!(verify_keys[&1], "TOPUP_RPC_BLOCKPI_ETHEREUM_KEY");
        assert_eq!(verify_keys[&8_453], "TOPUP_RPC_BLOCKPI_BASE_KEY");
        for chain in [56, 42_161, 137, 43_114, 10] {
            assert_eq!(verify_keys[&chain], "TOPUP_RPC_BLOCKPI_KEY");
        }
        assert!(
            crate::config::Config::parse(&configured.replace("stop_line: 34950", "stop_line: 0"))
                .is_err()
        );
        assert!(
            crate::config::Config::parse(&configured.replacen("ankr-base-mainnet", "unknown", 1))
                .is_err()
        );
        assert!(
            crate::config::Config::parse(&configured.replacen(
                "ankr-base-mainnet",
                "ankr-mainnet",
                1
            ))
            .is_err()
        );
        assert!(
            crate::config::Config::parse(&configured.replace("name: ankr", "name: ../secret"))
                .is_err()
        );
        assert!(
            crate::config::Config::parse(&configured.replace("unit: calls", "unit: invented"))
                .is_err()
        );
        let staging = crate::config::Config::parse(include_str!(
            "../../../../deploy/environments/phala-network/staging/topup-okms/topup.yaml"
        ))
        .unwrap();
        assert_eq!(
            staging.quota_alerts.rpc[0].stop_line.get()
                + config.quota_alerts.rpc[0].stop_line.get(),
            40_000
        );
        assert_eq!(staging.quota_alerts.rpc[0].providers.len(), 4);
        let mut disabled = config;
        disabled.quota_alerts = Default::default();
        let resolved = disabled.resolved_json().unwrap();
        assert!(
            !resolved.contains("\"quota_alerts\""),
            "N-1 denies unknown config fields"
        );
        assert!(
            crate::config::Config::parse(&resolved)
                .unwrap()
                .quota_alerts
                .is_disabled()
        );
    }
}
