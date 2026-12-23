//! Independent probes: retries are not evidence of business progress.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use super::chain_health::{self, Snapshot};
use crate::routes::RouteSet;
use tokio_util::sync::CancellationToken;

const STALL_SECONDS: i64 = 15 * 60;
const BACKLOG_COUNT: i64 = 1000;
const BACKLOG_AGE: i64 = 24 * 60 * 60;
const PROGRESS_SECONDS: i64 = 60 * 60;
const REMINDER_SECONDS: i64 = 60 * 60;

/// Emit a Sentry alert from an operator probe, including disk capacity checks.
/// Use stable names and low-cardinality component/severity values. Numeric measurements
/// are fields, not grouping tags. Never pass secrets or user input as dimensions.
pub fn emit_alert(alert: &str, component: &str, severity: &str, observed: i64, threshold: i64) {
    tracing::warn!(
        tags.alert = alert,
        tags.component = component,
        tags.severity = severity,
        observed,
        threshold,
        "business health threshold exceeded"
    );
}

/// One state entry per alert/component, independent of how often a probe runs.
/// The supplied clock makes transitions and reminders deterministic in tests.
#[derive(Default)]
pub(super) struct AlertState {
    active: BTreeMap<(&'static str, String), (&'static str, i64)>,
    pending: BTreeMap<(&'static str, String), i64>,
}

impl AlertState {
    /// Match the RPC rules' `for` durations using repeated observations, without extra timers.
    fn observe_sustained(
        &mut self,
        now: i64,
        alert: &'static str,
        component: &str,
        severity: Option<&'static str>,
        after: i64,
    ) {
        let key = (alert, component.to_owned());
        let elapsed = if severity.is_some() {
            now.saturating_sub(*self.pending.entry(key).or_insert(now))
        } else {
            self.pending.remove(&key);
            0
        };
        // A restart resets the duration timer, but an unhealthy pending observation is
        // not recovery evidence for a previously persisted active instance.
        if severity.is_some() && elapsed < after {
            return;
        }
        self.observe(now, alert, component, severity, elapsed, after);
    }

    fn observe(
        &mut self,
        now: i64,
        alert: &'static str,
        component: &str,
        severity: Option<&'static str>,
        observed: i64,
        threshold: i64,
    ) {
        if let Some(severity) = self.due(now, alert, component, severity) {
            emit_alert(alert, component, severity, observed, threshold);
        }
    }

    /// Records the condition and returns its severity when an event is due: on entry, on a
    /// severity change, or as an hourly reminder.
    pub(super) fn due(
        &mut self,
        now: i64,
        alert: &'static str,
        component: &str,
        severity: Option<&'static str>,
    ) -> Option<&'static str> {
        let key = (alert, component.to_owned());
        let Some(severity) = severity else {
            crate::alerts::condition(alert, component, None, now);
            if self.active.remove(&key).is_some() {
                // No alert tag, and INFO stays a breadcrumb rather than a Sentry event.
                tracing::info!(alert, component, "business health alert resolved");
            }
            return None;
        };
        crate::alerts::condition(alert, component, Some(severity), now);
        if self.active.get(&key).is_some_and(|(previous, sent)| {
            *previous == severity && now.saturating_sub(*sent) < REMINDER_SECONDS
        }) {
            return None;
        }
        self.active.insert(key, (severity, now));
        Some(severity)
    }
}

fn age(now: DateTime<Utc>, at: Option<DateTime<Utc>>) -> i64 {
    at.map_or(i64::MAX, |at| {
        now.signed_duration_since(at).num_seconds().max(0)
    })
}

fn report_age(
    state: &mut AlertState,
    now: DateTime<Utc>,
    alert: &'static str,
    component: &str,
    severity: &'static str,
    age: i64,
    threshold: i64,
) {
    state.observe(
        now.timestamp(),
        alert,
        component,
        (age >= threshold).then_some(severity),
        age,
        threshold,
    );
}

#[derive(sqlx::FromRow)]
struct OutboxHealth {
    pending_count: i64,
    pending_endpoints: i64,
    oldest_pending: Option<DateTime<Utc>>,
    oldest_due: Option<DateTime<Utc>>,
}

fn report_outbox(
    state: &mut AlertState,
    now: DateTime<Utc>,
    component: &str,
    health: &OutboxHealth,
) {
    let oldest_age = age(now, health.oldest_pending);
    let backlog = health.pending_endpoints >= 2
        && (health.pending_count >= BACKLOG_COUNT || oldest_age >= BACKLOG_AGE);
    let (observed, threshold) = if health.pending_count >= BACKLOG_COUNT {
        (health.pending_count, BACKLOG_COUNT)
    } else {
        (oldest_age, BACKLOG_AGE)
    };
    state.observe(
        now.timestamp(),
        "TopupOutboxBacklog",
        component,
        backlog.then_some("warning"),
        observed,
        threshold,
    );
    let overdue_age = health.oldest_due.map_or(0, |at| age(now, Some(at)));
    report_age(
        state,
        now,
        "TopupOutboxStalled",
        component,
        "critical",
        overdue_age,
        STALL_SECONDS,
    );
}

// last_attempt_at is written only for network attempts, never internal signer/proxy failures.
// A non-2xx or absent status with a recorded attempt is a known merchant delivery failure.
// Excluding those endpoints also excludes their unattempted siblings during endpoint cooldown.
const OUTBOX_HEALTH_SQL: &str = "SELECT count(*) AS pending_count, \
    count(DISTINCT e.id) AS pending_endpoints, min(ev.created) AS oldest_pending, \
    min(d.next_attempt_at) FILTER (WHERE d.next_attempt_at <= $2) AS oldest_due \
    FROM webhook_deliveries d JOIN webhook_endpoints e ON e.id = d.endpoint_id \
    JOIN events ev ON ev.id = d.event_id \
    WHERE e.livemode = $1 AND d.delivered_at IS NULL AND d.failed_at IS NULL \
    AND ((e.status = 'enabled' AND e.deleted_at IS NULL) OR d.url IS NOT NULL) \
    AND (e.last_attempt_at IS NULL OR e.last_attempt_status BETWEEN 200 AND 299)";

fn report_address_capacity(
    state: &mut AlertState,
    now: DateTime<Utc>,
    chain: i64,
    count: i64,
    cap: u32,
) {
    let cap = i64::from(cap);
    let warning = (cap * 70 + 99) / 100;
    let critical = (cap * 90 + 99) / 100;
    let (severity, threshold) = if count >= critical {
        (Some("critical"), critical)
    } else if count >= warning {
        (Some("warning"), warning)
    } else {
        (None, warning)
    };
    state.observe(
        now.timestamp(),
        "TopupAddressCapacity",
        &format!("chain:{chain}"),
        severity,
        count,
        threshold,
    );
}

fn report_pilot(state: &mut AlertState, now: DateTime<Utc>, routes: &RouteSet, health: &Snapshot) {
    for &(chain, count) in &health.ignored {
        state.observe(
            now.timestamp(),
            "TopupIgnoredTransferVolume",
            &format!("chain:{chain}"),
            (count >= 100).then_some("warning"),
            count,
            100,
        );
    }
    for &(chain, hot, issued) in &health.activity {
        for (alert, observed, limit) in [
            (
                "TopupRpcHotAddressBudget",
                hot,
                chain_health::HOT_ADDRESS_BUDGET,
            ),
            (
                "TopupRpcIssuanceBudget",
                issued,
                chain_health::issuance_budget(routes),
            ),
        ] {
            state.observe(
                now.timestamp(),
                alert,
                &format!("chain:{chain}"),
                (observed > limit).then_some("warning"),
                observed,
                limit,
            );
        }
    }
    for &(chain, lag, addresses) in &health.coverage {
        let component = format!("chain:{chain}");
        state.observe(
            now.timestamp(),
            "TopupRpcCoverageLag",
            &component,
            (lag > 7200).then_some("warning"),
            lag,
            7200,
        );
        state.observe_sustained(
            now.timestamp(),
            "TopupRpcAddressBackfillLag",
            &component,
            (addresses > 0).then_some("warning"),
            3600,
        );
    }
    for &(chain, count) in &health.issued {
        if let Ok(chain_id) = u64::try_from(chain) {
            report_address_capacity(
                state,
                now,
                chain,
                count,
                routes.max_issued_addresses(chain_id),
            );
        }
    }
    for (alert, observed) in [
        (
            "TopupRpcUnresolvedDepositStock",
            health.unresolved.iter().map(|row| row.1).sum(),
        ),
        (
            "TopupRpcUnresolvedDepositEntries",
            health.unresolved.iter().map(|row| row.2).sum(),
        ),
        (
            "TopupRpcConfirmationSlowStock",
            health.slow.iter().map(|row| row.1).sum(),
        ),
        (
            "TopupRpcConfirmationSlowEntries",
            health.slow.iter().map(|row| row.2).sum(),
        ),
    ] {
        state.observe(
            now.timestamp(),
            alert,
            "environment",
            (observed > 1).then_some("critical"),
            observed,
            1,
        );
    }
    let slow_stock: i64 = health.slow.iter().map(|row| row.1).sum();
    state.observe_sustained(
        now.timestamp(),
        "TopupRpcConfirmationProviderLag",
        "environment",
        (slow_stock > 0).then_some("warning"),
        600,
    );
    let used = |name: &str| {
        health
            .budgets
            .iter()
            .find(|(budget, _)| budget == name)
            .map_or(0, |(_, used)| i64::from(*used))
    };
    for chain in routes.chain_ids() {
        let limit = i64::from(routes.discovery().fresh_quote_rounds_per_day);
        let component = format!("fresh_quote:{chain}");
        let count = used(&component);
        state.observe(
            now.timestamp(),
            "TopupRpcFreshQuoteBudgetExhausted",
            &component,
            (limit > 0 && count >= limit).then_some("warning"),
            count,
            limit,
        );
    }
    for chain in routes.chain_ids() {
        let limit = i64::from(routes.discovery().quote_checks_per_day);
        let component = format!("quote_check:{chain}");
        let count = used(&component);
        state.observe(
            now.timestamp(),
            "TopupRpcQuoteCheckBudgetExhausted",
            &component,
            (limit > 0 && count >= limit).then_some("warning"),
            count,
            limit,
        );
    }
    let hints = used("hints");
    let hint_limit = i64::from(routes.hints_per_day());
    state.observe(
        now.timestamp(),
        "TopupRpcHintBudgetExhausted",
        "hints",
        (hints >= hint_limit).then_some("warning"),
        hints,
        hint_limit,
    );
    for chain in routes.rpc().keys() {
        let component = format!("price:{chain}");
        let used = used(&component);
        let limit = i64::from(routes.quote_snapshots_per_day());
        state.observe(
            now.timestamp(),
            "TopupRpcPriceSnapshotBudgetExhausted",
            &component,
            (used >= limit).then_some("warning"),
            used,
            limit,
        );
    }
}

fn report_rpc_endpoint(state: &mut AlertState, now: i64, chain: u64, provider: &str, ready: bool) {
    state.observe_sustained(
        now,
        "TopupRpcEndpointUnavailable",
        &format!("rpc:{chain}:{provider}"),
        (!ready).then_some("critical"),
        300,
    );
}

fn report_quotas(
    state: &mut AlertState,
    now: DateTime<Utc>,
    quotas: &super::quota::QuotaAlerts,
    usage: &[crate::db::rpc_usage::Usage],
    deposits: i64,
) {
    for quota in &quotas.rpc {
        let used = usage
            .iter()
            .filter(|row| quota.providers.contains(&row.provider))
            .fold(0_i64, |total, row| {
                total.saturating_add(row.calls.saturating_mul(quota.unit.weight(&row.method)))
            });
        let stop = i64::from(quota.stop_line.get());
        let warning = stop.saturating_mul(80).saturating_add(99) / 100;
        let (severity, threshold) = if used >= stop {
            (Some("critical"), stop)
        } else {
            ((used >= warning).then_some("warning"), warning)
        };
        state.observe(
            now.timestamp(),
            "TopupRpcQuotaPressure",
            &quota.name,
            severity,
            used,
            threshold,
        );
    }
    if let Some(limit) = quotas.deposits_per_day {
        let limit = i64::from(limit.get());
        state.observe(
            now.timestamp(),
            "TopupDepositDailyLimit",
            "environment",
            (deposits >= limit).then_some("warning"),
            deposits,
            limit,
        );
    }
}

async fn probe_database(
    pool: &PgPool,
    routes: &RouteSet,
    state: &mut AlertState,
) -> Result<(), sqlx::Error> {
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(pool).await?;
    let usage = crate::db::rpc_usage::snapshot(pool, now.date_naive()).await?;
    let deposits = crate::db::rpc_usage::deposits_on(pool, now.date_naive()).await?;
    report_quotas(state, now, routes.quota_alerts(), &usage, deposits);
    let health = chain_health::snapshot(pool, routes, now).await?;
    report_pilot(state, now, routes, &health);
    let heartbeat = sqlx::query_scalar("SELECT max(recorded_at) FROM heartbeat")
        .fetch_one(pool)
        .await?;
    report_age(
        state,
        now,
        "TopupHeartbeatStale",
        "heartbeat",
        "critical",
        age(now, heartbeat),
        180,
    );
    for mode in [false, true] {
        let component = if mode { "live" } else { "test" };
        let health: OutboxHealth = sqlx::query_as(OUTBOX_HEALTH_SQL)
            .bind(mode)
            .bind(now)
            .fetch_one(pool)
            .await?;
        report_outbox(state, now, component, &health);
    }
    let treasury: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT min(effective_at) FROM treasuries WHERE applied_at IS NULL AND canceled_at IS NULL AND effective_at <= now()")
        .fetch_one(pool).await?;
    // An empty queue is recovery, not a missing progress timestamp.
    report_age(
        state,
        now,
        "TopupTreasuryProgressAge",
        "treasury",
        "warning",
        treasury.map_or(0, |at| age(now, Some(at))),
        PROGRESS_SECONDS,
    );
    let refund: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT min(r.paid_at) FROM refunds r JOIN deposits d ON d.id = r.deposit_id \
         WHERE r.status = 'pending' AND r.tx_hash IS NOT NULL AND d.sanctions_hit_at IS NULL",
    )
    .fetch_one(pool)
    .await?;
    report_age(
        state,
        now,
        "TopupRefundProgressAge",
        "refund",
        "warning",
        refund.map_or(0, |at| age(now, Some(at))),
        PROGRESS_SECONDS,
    );
    Ok(())
}

fn certificate_expiry(der: &[u8]) -> Result<i64, &'static str> {
    let (_, cert) = x509_parser::parse_x509_certificate(der).map_err(|_| "invalid certificate")?;
    Ok(cert.validity().not_after.timestamp())
}

fn report_certificate(state: &mut AlertState, expires: i64, now: i64) {
    let remaining = expires.saturating_sub(now);
    let (severity, threshold) = if remaining <= 3 * 86400 {
        (Some("critical"), 3 * 86400)
    } else if remaining <= 14 * 86400 {
        (Some("warning"), 14 * 86400)
    } else {
        (None, 14 * 86400)
    };
    state.observe(
        now,
        "TopupCertificateExpiry",
        "ingress",
        severity,
        remaining,
        threshold,
    );
}

async fn probe_certificate(client: &reqwest::Client, origin: &str) -> Result<i64, &'static str> {
    let response = client
        .get(format!("{origin}/healthz"))
        .send()
        .await
        .map_err(|_| "TLS request failed")?;
    let der = response
        .extensions()
        .get::<reqwest::tls::TlsInfo>()
        .and_then(|info| info.peer_certificate())
        .ok_or("missing peer certificate")?;
    certificate_expiry(der)
}

/// Probe persisted business state and the public ingress certificate once per minute.
/// Requests are bounded and cancellation stops probes. Local HTTP origins skip TLS.
/// Alert on entry/severity change, then at most hourly; recovery is an INFO log only.
pub async fn monitor_business(
    pool: PgPool,
    routes: Arc<RouteSet>,
    origin: String,
    cancellation: CancellationToken,
) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .tls_info(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build();
    let mut state = AlertState::default();
    let mut accounting_failures = 0;
    let mut accounting_failed_day = None;
    loop {
        let probes = async {
            let today = Utc::now();
            let now = today.timestamp();
            let failures = topup_adapters::chain::evm::metrics::rpc_accounting_failures();
            let missed = failures.saturating_sub(accounting_failures);
            accounting_failures = failures;
            if missed > 0 {
                accounting_failed_day = Some(today.date_naive());
            }
            state.observe(
                now,
                "TopupRpcAccountingFailed",
                "rpc-accounting",
                (accounting_failed_day == Some(today.date_naive())).then_some("warning"),
                i64::try_from(missed).unwrap_or(i64::MAX),
                0,
            );
            for (chain, pair) in routes.rpc() {
                for client in [&pair.read, &pair.verify] {
                    report_rpc_endpoint(
                        &mut state,
                        now,
                        *chain,
                        client.endpoint().provider().unwrap_or_default(),
                        client.ready(),
                    );
                }
            }
            let database_ok = matches!(
                tokio::time::timeout(
                    Duration::from_secs(20),
                    probe_database(&pool, &routes, &mut state)
                )
                .await,
                Ok(Ok(()))
            );
            state.observe(
                Utc::now().timestamp(),
                "TopupBusinessProbeFailed",
                "database",
                (!database_ok).then_some("critical"),
                1,
                0,
            );
            if origin.starts_with("https://") {
                let result = match &client {
                    Ok(client) => probe_certificate(client, &origin).await,
                    Err(_) => Err("client initialization failed"),
                };
                let now = Utc::now().timestamp();
                state.observe(
                    now,
                    "TopupCertificateProbeFailed",
                    "ingress",
                    result.is_err().then_some("critical"),
                    1,
                    0,
                );
                if let Ok(expires) = result {
                    report_certificate(&mut state, expires, now);
                }
                // Failed probes leave previous certificate/business conditions unknown, not resolved.
            }
        };
        tokio::select! { () = cancellation.cancelled() => return, () = probes => {} }
        tokio::select! { () = cancellation.cancelled() => return, () = tokio::time::sleep(Duration::from_secs(60)) => {} }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_thresholds_weights_and_utc_rollover() {
        use super::super::quota::{QuotaAlerts, RpcQuota, RpcUnit};
        use crate::db::rpc_usage::Usage;
        let quotas = QuotaAlerts {
            deposits_per_day: std::num::NonZeroU32::new(280),
            rpc: vec![RpcQuota {
                name: "ankr".into(),
                providers: vec!["ankr-mainnet".into(), "ankr-base".into()],
                unit: RpcUnit::Calls,
                stop_line: std::num::NonZeroU32::new(101).unwrap(),
            }],
        };
        let mut usage = vec![
            Usage {
                provider: "ankr-mainnet".into(),
                method: "eth_call".into(),
                calls: 40,
            },
            Usage {
                provider: "ankr-base".into(),
                method: "eth_getLogs".into(),
                calls: 40,
            },
            Usage {
                provider: "other".into(),
                method: "eth_call".into(),
                calls: 999,
            },
        ];
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let mut state = AlertState::default();
        report_quotas(&mut state, now, &quotas, &usage, 279);
        assert!(state.active.is_empty());
        usage[0].calls += 1; // ceil(101 * 0.8) == 81
        report_quotas(&mut state, now, &quotas, &usage, 280);
        assert_eq!(state.active.len(), 2);
        assert_eq!(
            state.active[&("TopupRpcQuotaPressure", "ankr".into())].0,
            "warning"
        );
        usage[0].calls += 20;
        report_quotas(&mut state, now, &quotas, &usage, 281);
        assert_eq!(
            state.active[&("TopupRpcQuotaPressure", "ankr".into())].0,
            "critical"
        );
        report_quotas(&mut state, now + chrono::Duration::days(1), &quotas, &[], 0);
        assert!(state.active.is_empty());
        assert_eq!(RpcUnit::InfuraCredits.weight("eth_getLogs"), 255);
        assert_eq!(RpcUnit::InfuraCredits.weight("other"), 80);
        for (method, ru) in [
            ("eth_chainId", 5),
            ("eth_blockNumber", 10),
            ("eth_getCode", 15),
            ("eth_getTransactionReceipt", 15),
            ("eth_getBlockByHash", 20),
            ("eth_call", 20),
            ("eth_getLogs", 50),
            ("eth_getTransactionByHash", 35),
            ("other", 35),
        ] {
            assert_eq!(RpcUnit::BlockpiRu.weight(method), ru);
        }
    }

    fn pilot_routes(hints: i32, quotes: i32) -> RouteSet {
        use topup_adapters::chain::evm::EvmClient;
        let client = Arc::new(EvmClient::new("http://127.0.0.1:1").unwrap());
        RouteSet::with_rpc(
            Vec::new(),
            BTreeMap::from([(
                1,
                crate::chain_rpc::ChainRpc {
                    max_issued_addresses: 1000,
                    read: client.clone(),
                    verify: client,
                },
            )]),
        )
        .unwrap()
        .with_daily_budgets(hints, quotes)
        .unwrap()
    }

    fn healthy_pilot() -> Snapshot {
        Snapshot {
            coverage: vec![(1, 7200, 0)],
            budgets: Vec::new(),
            issued: vec![(1, 699)],
            unresolved: vec![(1, 0, 0), (2, 0, 0)],
            slow: vec![(1, 0, 0), (2, 0, 0)],
            ignored: Vec::new(),
            activity: vec![(1, 2_000, 50)],
        }
    }

    #[test]
    fn ignored_volume_is_per_chain_and_resolves_without_address_tags() {
        let routes = pilot_routes(200, 150);
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let events = sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(super::super::log_subscriber(std::io::sink), || {
                let mut state = AlertState::default();
                let mut health = healthy_pilot();
                health.ignored = vec![(1, 99), (2, 0)];
                report_pilot(&mut state, now, &routes, &health);
                health.ignored = vec![(1, 100), (2, 100)];
                report_pilot(&mut state, now, &routes, &health);
                report_pilot(&mut state, now, &routes, &health);
                health.ignored = vec![(1, 0), (2, 0)];
                report_pilot(&mut state, now, &routes, &health);
                assert!(state.active.is_empty());
            });
        });
        assert_eq!(events.len(), 2);
        for event in events {
            assert_eq!(event.tags["alert"], "TopupIgnoredTransferVolume");
            assert!(event.tags["component"].starts_with("chain:"));
            assert!(!event.tags.contains_key("address"));
        }
    }

    #[test]
    fn pilot_stock_entries_and_coverage_alert_at_the_rule_boundaries_and_dedupe() {
        let routes = pilot_routes(200, 150);
        for (alert, kind) in [
            ("TopupRpcUnresolvedDepositStock", 0),
            ("TopupRpcUnresolvedDepositEntries", 1),
            ("TopupRpcConfirmationSlowStock", 2),
            ("TopupRpcConfirmationSlowEntries", 3),
            ("TopupRpcCoverageLag", 4),
        ] {
            let events = sentry::test::with_captured_events(|| {
                tracing::subscriber::with_default(
                    super::super::log_subscriber(std::io::sink),
                    || {
                        let mut state = AlertState::default();
                        let mut health = healthy_pilot();
                        match kind {
                            0 => health.unresolved[0].1 = 1,
                            1 => health.unresolved[0].2 = 1,
                            2 => health.slow[0].1 = 1,
                            3 => health.slow[0].2 = 1,
                            _ => {}
                        }
                        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
                        report_pilot(&mut state, now, &routes, &health);
                        assert!(
                            state.active.is_empty(),
                            "{alert} must not fire below its threshold"
                        );
                        // Two different chains still consume one environment-wide S/L allowance.
                        match kind {
                            0 => health.unresolved[1].1 = 1,
                            1 => health.unresolved[1].2 = 1,
                            2 => health.slow[1].1 = 1,
                            3 => health.slow[1].2 = 1,
                            _ => health.coverage[0].1 = 7201,
                        }
                        report_pilot(&mut state, now, &routes, &health);
                        report_pilot(
                            &mut state,
                            now + chrono::Duration::seconds(1),
                            &routes,
                            &health,
                        );
                        assert_eq!(state.active.len(), 1);
                        report_pilot(
                            &mut state,
                            now + chrono::Duration::seconds(2),
                            &routes,
                            &healthy_pilot(),
                        );
                        assert!(state.active.is_empty());
                    },
                );
            });
            assert_eq!(events.len(), 1, "{alert} must be deduplicated");
            assert_eq!(events[0].tags["alert"], alert);
        }
    }

    #[test]
    fn activity_budget_alerts_are_per_chain_and_use_staging_issuance_allowance() {
        for (environment, issuance_limit) in [("production", 50), ("staging", 10)] {
            let routes = pilot_routes(300, 600).with_environment(environment.into());
            let mut health = healthy_pilot();
            health.activity = vec![(1, 2_000, issuance_limit), (2, 2_000, issuance_limit)];
            let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
            let mut state = AlertState::default();
            report_pilot(&mut state, now, &routes, &health);
            assert!(state.active.is_empty());
            health.activity[0].1 += 1;
            health.activity[1].2 += 1;
            report_pilot(&mut state, now, &routes, &health);
            assert_eq!(state.active.len(), 2);
            assert!(
                state
                    .active
                    .contains_key(&("TopupRpcHotAddressBudget", "chain:1".into()))
            );
            assert!(
                state
                    .active
                    .contains_key(&("TopupRpcIssuanceBudget", "chain:2".into()))
            );
            health.activity = vec![(1, 2_000, issuance_limit), (2, 2_000, issuance_limit)];
            report_pilot(&mut state, now, &routes, &health);
            assert!(state.active.is_empty());
        }
    }

    #[test]
    fn fresh_quote_exhaustion_uses_durable_per_chain_tallies_and_resolves_on_rollover() {
        let mut routes = pilot_routes(80, 60).with_discovery(crate::scanner::ScanConfig {
            fresh_quote_rounds_per_day: 240,
            ..Default::default()
        });
        let route: topup_core::route::RouteFile =
            serde_saphyr::from_str(include_str!("../../tests/fixtures/phala-cloud-pha.yaml"))
                .unwrap();
        let rpc = routes.rpc().clone();
        routes = RouteSet::with_rpc(vec![route], rpc)
            .unwrap()
            .with_discovery(routes.discovery());
        let mut state = AlertState::default();
        let mut health = healthy_pilot();
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        health.budgets = vec![("fresh_quote:1".into(), 239)];
        report_pilot(&mut state, now, &routes, &health);
        assert!(state.active.is_empty());
        health.budgets[0].1 = 240;
        report_pilot(&mut state, now, &routes, &health);
        assert!(
            state
                .active
                .contains_key(&("TopupRpcFreshQuoteBudgetExhausted", "fresh_quote:1".into()))
        );
        health.budgets.clear();
        report_pilot(
            &mut state,
            now + chrono::Duration::days(1),
            &routes,
            &health,
        );
        assert!(state.active.is_empty());
    }

    #[test]
    fn pilot_daily_budgets_use_the_configured_limits_and_resolve_after_utc_rollover() {
        for (hints, quotes) in [(80, 60), (200, 150)] {
            let routes = pilot_routes(hints, quotes);
            let events = sentry::test::with_captured_events(|| {
                tracing::subscriber::with_default(
                    super::super::log_subscriber(std::io::sink),
                    || {
                        let mut state = AlertState::default();
                        let mut health = healthy_pilot();
                        health.budgets = vec![
                            ("hints".to_owned(), hints - 1),
                            ("price:1".to_owned(), quotes - 1),
                        ];
                        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
                        report_pilot(&mut state, now, &routes, &health);
                        assert!(state.active.is_empty());
                        health.budgets[0].1 = hints;
                        health.budgets[1].1 = quotes;
                        report_pilot(&mut state, now, &routes, &health);
                        report_pilot(
                            &mut state,
                            now + chrono::Duration::seconds(1),
                            &routes,
                            &health,
                        );
                        assert_eq!(state.active.len(), 2);
                        // The persisted snapshot has no rows before the new day's first claims.
                        health.budgets.clear();
                        report_pilot(
                            &mut state,
                            now + chrono::Duration::days(1),
                            &routes,
                            &health,
                        );
                        assert!(state.active.is_empty());
                    },
                );
            });
            assert_eq!(events.len(), 2);
            assert_eq!(events[0].tags["alert"], "TopupRpcHintBudgetExhausted");
            assert_eq!(
                events[1].tags["alert"],
                "TopupRpcPriceSnapshotBudgetExhausted"
            );
        }
    }

    #[test]
    fn pilot_sustained_alerts_wait_for_the_rule_duration_and_recovery_resets_the_clock() {
        let routes = pilot_routes(200, 150);
        for (alert, seconds) in [
            ("TopupRpcEndpointUnavailable", 300),
            ("TopupRpcAddressBackfillLag", 3600),
            ("TopupRpcConfirmationProviderLag", 600),
        ] {
            let events = sentry::test::with_captured_events(|| {
                tracing::subscriber::with_default(
                    super::super::log_subscriber(std::io::sink),
                    || {
                        let mut state = AlertState::default();
                        let mut observe = |now: i64, unhealthy: bool| {
                            if alert == "TopupRpcEndpointUnavailable" {
                                report_rpc_endpoint(&mut state, now, 1, "ankr-mainnet", !unhealthy);
                            } else {
                                let mut health = healthy_pilot();
                                if alert == "TopupRpcAddressBackfillLag" {
                                    health.coverage[0].2 = i64::from(unhealthy);
                                } else {
                                    health.slow[0].1 = i64::from(unhealthy);
                                }
                                report_pilot(
                                    &mut state,
                                    DateTime::from_timestamp(now, 0).unwrap(),
                                    &routes,
                                    &health,
                                );
                            }
                        };
                        observe(0, false);
                        observe(1, true);
                        observe(seconds, true); // one second short
                        observe(seconds, false); // recovery before maturity clears pending state
                        observe(seconds + 1, true);
                        observe(2 * seconds, true);
                        observe(2 * seconds + 1, true); // exact duration
                        observe(2 * seconds + 2, true); // dedupe
                        assert_eq!(state.active.len(), 1);
                    },
                );
            });
            assert_eq!(events.len(), 1, "{alert} must wait and deduplicate");
            assert_eq!(events[0].tags["alert"], alert);
        }
    }

    #[test]
    fn hourly_reminders_recovery_and_reentry_use_the_supplied_clock() {
        let events = sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(super::super::log_subscriber(std::io::sink), || {
                let mut state = AlertState::default();
                for minute in 0..1440 {
                    state.observe(
                        minute * 60,
                        "TopupHeartbeatStale",
                        "heartbeat",
                        Some("critical"),
                        180,
                        180,
                    );
                }
                assert_eq!(state.active.len(), 1);
                state.observe(86400, "TopupHeartbeatStale", "heartbeat", None, 0, 180);
                assert!(state.active.is_empty());
                state.observe(
                    86401,
                    "TopupHeartbeatStale",
                    "heartbeat",
                    Some("critical"),
                    180,
                    180,
                );
            });
        });
        assert_eq!(
            events.len(),
            25,
            "24 hourly events and one new incident, no recovery event"
        );
    }

    #[test]
    fn capacity_thresholds_follow_each_configured_cap_and_round_up() {
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let mut state = AlertState::default();
        for (chain, cap, below, warning, critical) in
            [(1, 50_000, 34_999, 35_000, 45_000), (2, 3, 2, 3, 3)]
        {
            report_address_capacity(&mut state, now, chain, below, cap);
            assert!(
                !state
                    .active
                    .contains_key(&("TopupAddressCapacity", format!("chain:{chain}")))
            );
            report_address_capacity(&mut state, now, chain, warning, cap);
            let expected = if warning == critical {
                "critical"
            } else {
                "warning"
            };
            assert_eq!(
                state.active[&("TopupAddressCapacity", format!("chain:{chain}"))].0,
                expected
            );
            report_address_capacity(&mut state, now, chain, critical, cap);
            assert_eq!(
                state.active[&("TopupAddressCapacity", format!("chain:{chain}"))].0,
                "critical"
            );
        }
    }

    #[tokio::test]
    async fn capacity_counts_all_history_and_alerts_at_seventy_and_ninety_percent()
    -> Result<(), sqlx::Error> {
        use sqlx::Connection as _;
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert_ne!(
                std::env::var("CI").as_deref(),
                Ok("true"),
                "CI requires DATABASE_URL"
            );
            return Ok(());
        };
        let mut conn = sqlx::PgConnection::connect(&url).await?;
        sqlx::raw_sql("CREATE TEMP TABLE chain_coverage (chain_id bigint); CREATE TEMP TABLE addresses (chain_id bigint, status text); INSERT INTO addresses SELECT 1,'closed' FROM generate_series(1,699)").execute(&mut conn).await?;
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let events = sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(super::super::log_subscriber(std::io::sink), || {
                let mut state = AlertState::default();
                report_address_capacity(&mut state, now, 1, 699, 1000);
                report_address_capacity(&mut state, now, 1, 700, 1000);
                report_address_capacity(&mut state, now, 1, 899, 1000);
                report_address_capacity(&mut state, now, 1, 900, 1000);
                report_address_capacity(&mut state, now, 2, 700, 1000);
            });
        });
        assert_eq!(events.len(), 3, "70%, 90%, and a separate chain must alert");
        assert!(
            events
                .iter()
                .all(|e| e.tags.get("alert").map(String::as_str) == Some("TopupAddressCapacity"))
        );
        assert_eq!(
            events[0].tags.get("severity").map(String::as_str),
            Some("warning")
        );
        assert_eq!(
            events[1].tags.get("severity").map(String::as_str),
            Some("critical")
        );
        sqlx::query("INSERT INTO addresses SELECT 1,'retired' FROM generate_series(1,301)")
            .execute(&mut conn)
            .await?;
        let counts: Vec<(i64, i64)> = sqlx::query_as(chain_health::ADDRESS_COUNTS_SQL)
            .fetch_all(&mut conn)
            .await?;
        assert_eq!(counts, vec![(1, 1000)]);
        // Only the fixed JSON fixtures below replace psql's quoted parameter; no user input.
        let capacity_sql = include_str!("../../../../deploy/check-address-capacity.sql");
        let preupgrade = capacity_sql.replace(
            ":'config'",
            r#"'{"rpc":[{"chain_id":1,"max_issued_addresses":1000}]}'"#,
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(preupgrade.as_str()))
            .execute(&mut conn)
            .await?;
        sqlx::query("INSERT INTO addresses VALUES (1,'active')")
            .execute(&mut conn)
            .await?;
        let larger_target = capacity_sql.replace(
            ":'config'",
            r#"'{"rpc":[{"chain_id":1,"max_issued_addresses":2000}]}'"#,
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(larger_target.as_str()))
            .execute(&mut conn)
            .await?;
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(preupgrade.as_str()))
            .execute(&mut conn)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("address capacity exceeded"));
        sqlx::raw_sql("ROLLBACK").execute(&mut conn).await?;
        sqlx::query("INSERT INTO addresses VALUES (2,'retired')")
            .execute(&mut conn)
            .await?;
        let error = sqlx::raw_sql(sqlx::AssertSqlSafe(larger_target.as_str()))
            .execute(&mut conn)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("missing target chain cap"));
        sqlx::raw_sql("ROLLBACK").execute(&mut conn).await?;
        let two_chains = capacity_sql.replace(":'config'", r#"'{"rpc":[{"chain_id":1,"max_issued_addresses":2000},{"chain_id":2,"max_issued_addresses":1}]}'"#);
        sqlx::raw_sql(sqlx::AssertSqlSafe(two_chains.as_str()))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    #[test]
    #[tracing_test::traced_test]
    fn recovery_is_logged_once_without_an_alert_tag() {
        let mut state = AlertState::default();
        state.observe(
            0,
            "TopupHeartbeatStale",
            "heartbeat",
            Some("critical"),
            180,
            180,
        );
        state.observe(1, "TopupHeartbeatStale", "heartbeat", None, 0, 180);
        state.observe(2, "TopupHeartbeatStale", "heartbeat", None, 0, 180);
        logs_assert(|lines: &[&str]| {
            let resolved: Vec<_> = lines
                .iter()
                .filter(|line| line.contains("business health alert resolved"))
                .collect();
            if resolved.len() == 1 && !resolved[0].contains("tags.alert") {
                Ok(())
            } else {
                Err(format!("expected one untagged recovery log: {resolved:?}"))
            }
        });
    }

    #[tokio::test]
    async fn merchant_http_failures_timeouts_and_cooldown_siblings_are_excluded()
    -> Result<(), sqlx::Error> {
        use sqlx::Connection as _;
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert_ne!(
                std::env::var("CI").as_deref(),
                Ok("true"),
                "CI requires DATABASE_URL"
            );
            return Ok(());
        };
        let mut connection = sqlx::PgConnection::connect(&url).await?;
        // Session-local fixtures execute the actual production query without touching business rows.
        sqlx::raw_sql("CREATE TEMP TABLE webhook_endpoints (id uuid, livemode boolean, status text,             deleted_at timestamptz, last_attempt_at timestamptz, last_attempt_status integer);             CREATE TEMP TABLE events (id uuid, created timestamptz);             CREATE TEMP TABLE webhook_deliveries (event_id uuid, endpoint_id uuid,             next_attempt_at timestamptz, delivered_at timestamptz, failed_at timestamptz, url text)")
            .execute(&mut connection).await?;
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        for number in [1, 2] {
            let id = uuid::Uuid::from_u128(number);
            sqlx::query(
                "INSERT INTO webhook_endpoints VALUES ($1, true, 'enabled', NULL, NULL, NULL)",
            )
            .bind(id)
            .execute(&mut connection)
            .await?;
            sqlx::query("INSERT INTO events VALUES ($1, $2)")
                .bind(id)
                .bind(now - chrono::Duration::days(1))
                .execute(&mut connection)
                .await?;
            sqlx::query("INSERT INTO webhook_deliveries VALUES ($1, $1, $2, NULL, NULL, NULL)")
                .bind(id)
                .bind(now - chrono::Duration::seconds(STALL_SECONDS))
                .execute(&mut connection)
                .await?;
        }
        // An untouched sibling waits behind endpoint 1's cooldown after its other delivery fails.
        sqlx::query("INSERT INTO events VALUES ($1, $2)")
            .bind(uuid::Uuid::from_u128(3))
            .bind(now - chrono::Duration::days(1))
            .execute(&mut connection)
            .await?;
        sqlx::query("INSERT INTO webhook_deliveries VALUES ($1, $2, $3, NULL, NULL, NULL)")
            .bind(uuid::Uuid::from_u128(3))
            .bind(uuid::Uuid::from_u128(1))
            .bind(now - chrono::Duration::seconds(STALL_SECONDS))
            .execute(&mut connection)
            .await?;
        let health: OutboxHealth = sqlx::query_as(OUTBOX_HEALTH_SQL)
            .bind(true)
            .bind(now)
            .fetch_one(&mut connection)
            .await?;
        assert_eq!(health.pending_count, 3);
        assert_eq!(health.pending_endpoints, 2);
        assert_eq!(age(now, health.oldest_due), STALL_SECONDS);
        // A failed last network attempt excludes the entire endpoint, including untouched queued siblings.
        for status in [Some(400_i32), Some(500), None] {
            sqlx::query("UPDATE webhook_endpoints SET last_attempt_at = $1, last_attempt_status = $2 WHERE id = $3")
                .bind(now).bind(status).bind(uuid::Uuid::from_u128(1)).execute(&mut connection).await?;
            let health: OutboxHealth = sqlx::query_as(OUTBOX_HEALTH_SQL)
                .bind(true)
                .bind(now)
                .fetch_one(&mut connection)
                .await?;
            assert_eq!(health.pending_endpoints, 1);
            assert_eq!(health.pending_count, 1);
        }
        sqlx::query(
            "UPDATE webhook_endpoints SET last_attempt_at = $1, last_attempt_status = NULL",
        )
        .bind(now)
        .execute(&mut connection)
        .await?;
        let health: OutboxHealth = sqlx::query_as(OUTBOX_HEALTH_SQL)
            .bind(true)
            .bind(now)
            .fetch_one(&mut connection)
            .await?;
        assert_eq!(
            health.pending_count, 0,
            "all receivers timing out cannot page for pipeline stalls"
        );
        assert!(health.oldest_due.is_none());
        sqlx::query("UPDATE webhook_endpoints SET last_attempt_status = 200 WHERE id = $1")
            .bind(uuid::Uuid::from_u128(1))
            .execute(&mut connection)
            .await?;
        let health: OutboxHealth = sqlx::query_as(OUTBOX_HEALTH_SQL)
            .bind(true)
            .bind(now)
            .fetch_one(&mut connection)
            .await?;
        assert_eq!(
            health.pending_count, 2,
            "a recovered receiver and its sibling re-enter pipeline monitoring"
        );
        assert_eq!(
            age(now, health.oldest_due),
            STALL_SECONDS,
            "recent successful delivery cannot mask overdue work"
        );
        sqlx::query("UPDATE webhook_deliveries SET next_attempt_at = $1")
            .bind(now + chrono::Duration::minutes(5))
            .execute(&mut connection)
            .await?;
        let health: OutboxHealth = sqlx::query_as(OUTBOX_HEALTH_SQL)
            .bind(true)
            .bind(now)
            .fetch_one(&mut connection)
            .await?;
        assert!(
            health.oldest_due.is_none(),
            "unexpired claim leases and future retries are not stalls"
        );
        connection.close().await?;
        Ok(())
    }

    #[test]
    fn components_and_severity_transitions_are_independent() {
        let events = sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(super::super::log_subscriber(std::io::sink), || {
                let mut state = AlertState::default();
                state.observe(0, "TopupOutboxBacklog", "live", Some("warning"), 1000, 1000);
                state.observe(1, "TopupOutboxBacklog", "test", Some("warning"), 1000, 1000);
                state.observe(2, "TopupOutboxBacklog", "live", Some("warning"), 1000, 1000);
                state.observe(
                    3,
                    "TopupOutboxBacklog",
                    "live",
                    Some("critical"),
                    1000,
                    1000,
                );
            });
        });
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn stalled_means_overdue_work_and_backlog_requires_multiple_endpoints() {
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let events = sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(super::super::log_subscriber(std::io::sink), || {
                let mut state = AlertState::default();
                let mut health = OutboxHealth {
                    pending_count: 1000,
                    pending_endpoints: 1,
                    oldest_pending: Some(now),
                    oldest_due: None,
                };
                // A single endpoint's old backlog does not alert. A future lease/backoff is not a stall.
                report_outbox(&mut state, now, "live", &health);
                health.pending_endpoints = 2;
                report_outbox(&mut state, now, "live", &health);
                let age_backlog = OutboxHealth {
                    pending_count: 2,
                    pending_endpoints: 2,
                    oldest_pending: Some(now - chrono::Duration::seconds(BACKLOG_AGE)),
                    oldest_due: None,
                };
                report_outbox(&mut state, now, "test", &age_backlog);
                health.oldest_due = Some(now - chrono::Duration::seconds(899));
                report_outbox(&mut state, now, "live", &health);
                report_outbox(
                    &mut state,
                    now + chrono::Duration::seconds(1),
                    "live",
                    &health,
                );
                health.pending_count = 0;
                health.pending_endpoints = 0;
                health.oldest_due = None;
                report_outbox(
                    &mut state,
                    now + chrono::Duration::seconds(2),
                    "live",
                    &health,
                );
                report_outbox(
                    &mut state,
                    now + chrono::Duration::seconds(2),
                    "test",
                    &health,
                );
                assert!(state.active.is_empty());
            });
        });
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].tags["alert"], "TopupOutboxBacklog");
        assert_eq!(events[1].tags["alert"], "TopupOutboxBacklog");
        assert_eq!(events[2].tags["alert"], "TopupOutboxStalled");
    }

    #[test]
    fn business_thresholds_emit_sentry_events_at_boundaries() {
        let now = DateTime::from_timestamp(1_000_000, 0).unwrap();
        let events = sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(super::super::log_subscriber(std::io::sink), || {
                let mut state = AlertState::default();
                for (alert, threshold) in [
                    ("TopupHeartbeatStale", 180),
                    ("TopupTreasuryProgressAge", PROGRESS_SECONDS),
                    ("TopupRefundProgressAge", PROGRESS_SECONDS),
                ] {
                    report_age(
                        &mut state,
                        now,
                        alert,
                        "test",
                        "warning",
                        threshold - 1,
                        threshold,
                    );
                    report_age(
                        &mut state, now, alert, "test", "warning", threshold, threshold,
                    );
                    report_age(&mut state, now, alert, "test", "warning", 0, threshold);
                }
                assert!(state.active.is_empty());
            });
        });
        assert_eq!(events.len(), 3);
    }

    #[test]
    fn certificate_expiry_probe_emits_warning_and_critical_events() {
        let expires = certificate_expiry(include_bytes!("test-certificate.der")).unwrap();
        assert!(certificate_expiry(b"invalid").is_err());
        let events = sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(super::super::log_subscriber(std::io::sink), || {
                let mut state = AlertState::default();
                report_certificate(&mut state, expires, expires - 15 * 86400);
                report_certificate(&mut state, expires, expires - 14 * 86400);
                // Escalation is immediate even before the next hourly reminder.
                report_certificate(&mut state, expires, expires - 3 * 86400);
                report_certificate(&mut state, expires + 30 * 86400, expires);
                assert!(state.active.is_empty());
            });
        });
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].tags["severity"], "warning");
        assert_eq!(events[1].tags["severity"], "critical");
    }
}
