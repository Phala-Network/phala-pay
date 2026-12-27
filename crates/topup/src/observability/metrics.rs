//! Standard Prometheus exposition, with bounded HTTP labels and in-process RPC snapshots.
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};

use prometheus::{
    HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, IntGaugeVec, Opts,
    TextEncoder, core::Collector,
};
use sqlx::PgPool;
use topup_adapters::chain::evm::metrics::{
    counting_since, endpoint_readiness, rpc_call_counts, rpc_error_counts,
};

/// Prometheus text media type.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

struct HttpMetrics {
    requests: IntCounterVec,
    latency: HistogramVec,
    deadlines: IntCounterVec,
    auth_shed: IntCounter,
}
impl HttpMetrics {
    fn new() -> Result<Self, prometheus::Error> {
        Ok(Self {
            auth_shed: IntCounter::new(
                "topup_merchant_auth_shed_total",
                "Merchant requests refused before authentication because its slots were full or closed.",
            )?,
            requests: IntCounterVec::new(
                Opts::new("topup_http_requests_total", "Completed HTTP requests."),
                &["route", "method", "status_class"],
            )?,
            deadlines: IntCounterVec::new(
                Opts::new(
                    "topup_api_request_deadline_exceeded_total",
                    "Requests that did not complete within their deadline.",
                ),
                &["method"],
            )?,
            latency: HistogramVec::new(
                HistogramOpts::new(
                    "topup_http_request_duration_seconds",
                    "HTTP response header latency in seconds.",
                )
                .buckets(vec![
                    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
                ]),
                &["route", "method", "status_class"],
            )?,
        })
    }
    fn observe(&self, route: &str, method: &str, status: u16, elapsed: Duration) {
        let method = match method {
            "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" => method,
            _ => "other",
        };
        let class = match status {
            100..=199 => "1xx",
            200..=299 => "2xx",
            300..=399 => "3xx",
            400..=499 => "4xx",
            _ => "5xx",
        };
        let labels = [route, method, class];
        self.requests.with_label_values(&labels).inc();
        self.latency
            .with_label_values(&labels)
            .observe(elapsed.as_secs_f64());
    }
}
static HTTP: OnceLock<Result<HttpMetrics, prometheus::Error>> = OnceLock::new();
fn http() -> Result<&'static HttpMetrics, &'static prometheus::Error> {
    HTTP.get_or_init(HttpMetrics::new).as_ref()
}
/// Observes a completed request. `route` must be an Axum matched template or `unmatched`.
pub(crate) fn observe_http(route: &str, method: &str, status: u16, elapsed: Duration) {
    match http() {
        Ok(metrics) => metrics.observe(route, method, status, elapsed),
        Err(_) => tracing::error!("HTTP metrics initialization failed"),
    }
}
#[cfg(test)]
pub(crate) fn http_observations(route: &str, method: &str, status_class: &str) -> u64 {
    http()
        .unwrap()
        .requests
        .with_label_values(&[route, method, status_class])
        .get()
}
#[cfg(test)]
pub(crate) fn request_deadline_observations(method: &str) -> u64 {
    http().unwrap().deadlines.with_label_values(&[method]).get()
}

/// Records a request that did not complete within its deadline, with a bounded method label.
pub(crate) fn request_deadline_exceeded(method: &str) {
    let method = match method {
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" => method,
        _ => "other",
    };
    match http() {
        Ok(metrics) => metrics.deadlines.with_label_values(&[method]).inc(),
        Err(_) => tracing::error!("HTTP metrics initialization failed"),
    }
}

/// Records authentication admission refusal without key, account, path or other labels.
pub(crate) fn merchant_auth_shed() {
    match http() {
        Ok(metrics) => metrics.auth_shed.inc(),
        Err(_) => tracing::error!("HTTP metrics initialization failed"),
    }
}

static POOL_TIMEOUTS: OnceLock<Result<IntCounter, prometheus::Error>> = OnceLock::new();
fn pool_timeouts() -> Result<&'static IntCounter, &'static prometheus::Error> {
    POOL_TIMEOUTS
        .get_or_init(|| {
            IntCounter::new(
                "topup_db_pool_acquire_timeouts_total",
                "Database pool connection acquisition timeouts.",
            )
        })
        .as_ref()
}

/// Records a failed database pool acquisition that timed out.
pub(crate) fn pool_acquire_timed_out() {
    match pool_timeouts() {
        Ok(counter) => counter.inc(),
        Err(_) => tracing::error!("database pool metrics initialization failed"),
    }
}

static REPLACEMENT_AMBIGUOUS: OnceLock<Result<IntCounterVec, prometheus::Error>> = OnceLock::new();
fn replacement_ambiguities() -> Result<&'static IntCounterVec, prometheus::Error> {
    REPLACEMENT_AMBIGUOUS
        .get_or_init(|| {
            IntCounterVec::new(
                Opts::new(
                    "topup_finality_replacement_ambiguous_total",
                    "Finality checks with multiple service-known replacement candidates.",
                ),
                &["chain_id"],
            )
        })
        .as_ref()
        .map_err(|_| prometheus::Error::Msg("finality metrics unavailable".into()))
}

/// Records fail-closed replacement ambiguity with only a bounded chain label.
pub(crate) fn replacement_ambiguous(chain_id: u64) {
    let chain = chain_id.to_string();
    match replacement_ambiguities() {
        Ok(counter) => counter.with_label_values(&[&chain]).inc(),
        Err(_) => tracing::error!("finality metrics initialization failed"),
    }
    sentry::metrics::counter("topup_finality_replacement_ambiguous_total", 1)
        .attribute("chain_id", chain)
        .capture();
}

static CHECKPOINT_FAILURES: OnceLock<Result<IntCounterVec, prometheus::Error>> = OnceLock::new();
fn checkpoint_failures() -> &'static Result<IntCounterVec, prometheus::Error> {
    CHECKPOINT_FAILURES.get_or_init(|| {
        IntCounterVec::new(
            Opts::new(
                "topup_checkpoint_failures_total",
                "Checkpoint rounds that published no advance, by endpoint role and reason.",
            ),
            &["chain_id", "endpoint", "reason"],
        )
    })
}

/// Records a failed checkpoint round with bounded labels.
pub(crate) fn checkpoint_failure(chain_id: u64, endpoint: &'static str, reason: &'static str) {
    let chain = chain_id.to_string();
    match checkpoint_failures() {
        Ok(counter) => counter.with_label_values(&[&chain, endpoint, reason]).inc(),
        Err(_) => tracing::error!("checkpoint metrics initialization failed"),
    }
    sentry::metrics::counter("topup_checkpoint_failures_total", 1)
        .attribute("chain_id", chain)
        .attribute("endpoint", endpoint)
        .attribute("reason", reason)
        .capture();
}

static FRESH_ROUNDS: OnceLock<Result<IntCounterVec, prometheus::Error>> = OnceLock::new();
fn fresh_rounds() -> &'static Result<IntCounterVec, prometheus::Error> {
    FRESH_ROUNDS.get_or_init(|| {
        IntCounterVec::new(
            Opts::new(
                "topup_fresh_quote_rounds_total",
                "Fresh quote discovery tick outcomes.",
            ),
            &["chain_id", "result"],
        )
    })
}
/// Count skipped and attempted fresh-quote ticks with bounded outcome labels.
pub(crate) fn fresh_quote_round(chain: u64, result: &'static str) {
    if let Ok(counter) = fresh_rounds() {
        counter
            .with_label_values(&[&chain.to_string(), result])
            .inc();
    }
}

/// Renders counters, histograms and current pool gauges without database or network I/O.
pub fn render(pool: &PgPool) -> Result<String, prometheus::Error> {
    let http = http().map_err(|_| prometheus::Error::Msg("HTTP metrics unavailable".into()))?;
    let calls = IntCounterVec::new(
        Opts::new(
            "topup_rpc_calls_total",
            "JSON-RPC calls sent since process start.",
        ),
        &["provider", "chain_id", "method", "workload"],
    )?;
    for count in rpc_call_counts() {
        let chain = count
            .chain_id
            .map_or_else(|| "unknown".to_owned(), |id| id.to_string());
        calls
            .with_label_values(&[&count.provider, &chain, count.method, count.workload])
            .inc_by(count.calls);
    }
    let connections = IntGaugeVec::new(
        Opts::new(
            "topup_db_pool_connections",
            "Current database pool connections.",
        ),
        &["state"],
    )?;
    let size = u64::from(pool.size());
    let idle = u64::try_from(pool.num_idle()).unwrap_or(u64::MAX);
    connections
        .with_label_values(&["idle"])
        .set(i64::try_from(idle).unwrap_or(i64::MAX));
    connections
        .with_label_values(&["in_use"])
        .set(i64::try_from(size.saturating_sub(idle)).unwrap_or(i64::MAX));
    let max_connections = IntGauge::new(
        "topup_db_pool_max_connections",
        "Maximum database pool connections.",
    )?;
    max_connections.set(i64::from(pool.options().get_max_connections()));
    let timeouts = pool_timeouts()
        .map_err(|_| prometheus::Error::Msg("database pool metrics unavailable".into()))?;
    let mut families = calls.collect();
    let accounting = prometheus::IntCounter::new(
        "topup_rpc_accounting_failures_total",
        "Failed background RPC usage flushes since process start.",
    )?;
    accounting.inc_by(topup_adapters::chain::evm::metrics::rpc_accounting_failures());
    families.extend(accounting.collect());
    let errors = IntCounterVec::new(
        Opts::new(
            "topup_rpc_errors_total",
            "Failed endpoint requests by bounded class.",
        ),
        &["provider", "chain_id", "method", "class"],
    )?;
    for (provider, chain, method, class, count) in rpc_error_counts() {
        let chain = chain.map_or_else(|| "unknown".to_owned(), |chain| chain.to_string());
        errors
            .with_label_values(&[&provider, &chain, method, class])
            .inc_by(count);
    }
    let ready = IntGaugeVec::new(
        Opts::new(
            "topup_rpc_endpoint_ready",
            "Endpoint is ready for its next operation.",
        ),
        &["provider", "chain_id"],
    )?;
    for (provider, chain, value) in endpoint_readiness() {
        ready
            .with_label_values(&[&provider, &chain.to_string()])
            .set(i64::from(value));
    }
    families.extend(errors.collect());
    families.extend(ready.collect());
    families.extend(connections.collect());
    families.extend(max_connections.collect());
    families.extend(timeouts.collect());
    if let Some(seconds) = counting_since().and_then(|time| time.duration_since(UNIX_EPOCH).ok()) {
        let since = IntGauge::new(
            "topup_rpc_calls_since_seconds",
            "Unix time of first counted call.",
        )?;
        since.set(i64::try_from(seconds.as_secs()).unwrap_or(i64::MAX));
        families.extend(since.collect());
    }

    families.extend(crate::hints::collect_metrics()?);
    families.extend(crate::alerts::collect_metrics()?);
    families.extend(super::capacity::collect()?);
    families.extend(super::price_metrics::collect()?);
    families.extend(super::sanctions_metrics::collect()?);
    if let Ok(counter) = fresh_rounds() {
        families.extend(counter.collect());
    }
    if let Ok(counter) = checkpoint_failures() {
        families.extend(counter.collect());
    }
    families.extend(replacement_ambiguities()?.collect());
    families.extend(http.requests.collect());
    families.extend(http.latency.collect());
    families.extend(http.deadlines.collect());
    families.extend(http.auth_shed.collect());
    // Like Registry::gather, omit families with no observed series rather than inventing zeros.
    families.retain(|family| !family.get_metric().is_empty());
    TextEncoder::new().encode_to_string(&families)
}

/// Attested daily limits with the same names as the durable usage gauges.
pub fn render_daily_budget_limits(
    routes: &crate::routes::RouteSet,
) -> Result<String, prometheus::Error> {
    let limits = IntGaugeVec::new(
        Opts::new(
            "topup_daily_budget_limit",
            "Configured units allowed per UTC day.",
        ),
        &["name"],
    )?;
    limits
        .with_label_values(&["hints"])
        .set(i64::from(routes.hints_per_day()));
    for chain in routes.chain_ids() {
        limits
            .with_label_values(&[&format!("fresh_quote:{chain}")])
            .set(i64::from(routes.discovery().fresh_quote_rounds_per_day));
        limits
            .with_label_values(&[&format!("quote_check:{chain}")])
            .set(i64::from(routes.discovery().quote_checks_per_day));
    }
    for chain in routes.rpc().keys() {
        limits
            .with_label_values(&[&format!("price:{chain}")])
            .set(i64::from(routes.quote_snapshots_per_day()));
    }
    TextEncoder::new().encode_to_string(&limits.collect())
}

/// Durable coverage and daily budget gauges are reloaded on authenticated scrapes, including
/// after restart; no RPC request or address-wide backfill is issued here.
pub async fn render_chain_reads(
    pool: &PgPool,
    routes: &crate::routes::RouteSet,
) -> Result<String, anyhow::Error> {
    render_chain_reads_with_clock(pool, routes, None).await
}

/// Reloads durable gauges with a supplied clock for the rolling unresolved-entry window.
pub async fn render_chain_reads_at(
    pool: &PgPool,
    routes: &crate::routes::RouteSet,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<String, anyhow::Error> {
    render_chain_reads_with_clock(pool, routes, Some(now)).await
}

async fn render_chain_reads_with_clock(
    pool: &PgPool,
    routes: &crate::routes::RouteSet,
    now: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<String, anyhow::Error> {
    if let Some(snapshot) = crate::sanctions::active(pool)
        .await
        .map_err(|_| prometheus::Error::Msg("sanctions snapshot unavailable".into()))?
    {
        let age = chrono::Utc::now()
            .signed_duration_since(snapshot.verified_at)
            .num_seconds()
            .max(0);
        super::sanctions_metrics::snapshot(&snapshot, age, pool).await;
    }
    let health =
        super::chain_health::snapshot(pool, routes, now.unwrap_or_else(chrono::Utc::now)).await?;
    let lag = IntGaugeVec::new(
        Opts::new(
            "topup_coverage_lag_seconds",
            "Time since the dual covered boundary.",
        ),
        &["chain_id"],
    )?;
    let addresses = IntGaugeVec::new(
        Opts::new(
            "topup_addresses_lagging",
            "Issued addresses awaiting dual backfill.",
        ),
        &["chain_id"],
    )?;
    let used = IntGaugeVec::new(
        Opts::new(
            "topup_daily_budget_used",
            "Units claimed during the current UTC day.",
        ),
        &["name"],
    )?;
    for (chain, seconds, count) in health.coverage {
        let chain = chain.to_string();
        lag.with_label_values(&[&chain]).set(seconds);
        addresses.with_label_values(&[&chain]).set(count);
    }
    for (name, count) in health.budgets {
        used.with_label_values(&[&name]).set(i64::from(count));
    }
    let issued_gauge = IntGaugeVec::new(
        Opts::new(
            "topup_issued_addresses",
            "All historical issued addresses; retirement and expiry do not free capacity.",
        ),
        &["chain_id"],
    )?;
    let cap_gauge = IntGaugeVec::new(
        Opts::new(
            "topup_issued_address_cap",
            "Configured per-chain historical issued-address cap.",
        ),
        &["chain_id"],
    )?;
    for (chain, count) in health.issued {
        let cap = u64::try_from(chain)
            .ok()
            .map(|chain| routes.max_issued_addresses(chain));
        let chain = chain.to_string();
        issued_gauge.with_label_values(&[&chain]).set(count);
        if let Some(cap) = cap {
            cap_gauge.with_label_values(&[&chain]).set(i64::from(cap));
        }
    }
    let unresolved_gauge = IntGaugeVec::new(
        Opts::new(
            "topup_finality_unresolved",
            "Deposits currently unresolved after their first due finality check.",
        ),
        &["chain_id"],
    )?;
    let entries_gauge = IntGaugeVec::new(
        Opts::new(
            "topup_finality_unresolved_entries_24h",
            "Deposits first left unresolved in the last 24 hours, including resolved entries.",
        ),
        &["chain_id"],
    )?;
    for (chain, stock, entries) in health.unresolved {
        let chain = chain.to_string();
        unresolved_gauge.with_label_values(&[&chain]).set(stock);
        entries_gauge.with_label_values(&[&chain]).set(entries);
    }
    let slow_gauge = IntGaugeVec::new(
        Opts::new(
            "topup_confirmation_slow",
            "Deposits waiting only for confirmation height after the normal window.",
        ),
        &["chain_id"],
    )?;
    let slow_entries = IntGaugeVec::new(
        Opts::new(
            "topup_confirmation_slow_entries_24h",
            "Deposits first entering the slow lane in the last 24 hours, including resolved entries.",
        ),
        &["chain_id"],
    )?;
    for (chain, stock, entries) in health.slow {
        let chain = chain.to_string();
        slow_gauge.with_label_values(&[&chain]).set(stock);
        slow_entries.with_label_values(&[&chain]).set(entries);
    }
    let mut families = lag.collect();
    families.extend(slow_gauge.collect());
    families.extend(slow_entries.collect());
    families.extend(unresolved_gauge.collect());
    families.extend(entries_gauge.collect());
    families.extend(issued_gauge.collect());
    families.extend(cap_gauge.collect());
    families.extend(addresses.collect());
    families.extend(used.collect());
    for (name, help, column, limit) in [
        (
            "topup_hot_addresses",
            "Distinct recipients in the configured discovery windows.",
            1,
            super::chain_health::HOT_ADDRESS_BUDGET,
        ),
        (
            "topup_address_issuances_24h",
            "Issued addresses in the last rolling 24 hours.",
            2,
            super::chain_health::issuance_budget(routes),
        ),
    ] {
        let gauge = IntGaugeVec::new(Opts::new(name, help), &["chain_id"])?;
        let budget = IntGaugeVec::new(
            Opts::new(format!("{name}_budget"), "Budgeted per-chain RPC workload."),
            &["chain_id"],
        )?;
        for &(chain, hot, issued) in &health.activity {
            let chain = chain.to_string();
            gauge
                .with_label_values(&[&chain])
                .set(if column == 1 { hot } else { issued });
            budget.with_label_values(&[&chain]).set(limit);
        }
        families.extend(gauge.collect());
        families.extend(budget.collect());
    }
    families.retain(|family| !family.get_metric().is_empty());
    Ok(TextEncoder::new().encode_to_string(&families)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_limit_metrics_follow_attested_production_and_staging_configs() {
        for yaml in [
            include_str!(
                "../../../../deploy/environments/phala-network/production/topup-okms/topup.yaml"
            ),
            include_str!(
                "../../../../deploy/environments/phala-network/staging/topup-okms/topup.yaml"
            ),
        ] {
            let config = crate::config::Config::parse(yaml).expect("shipped configuration");
            let clients = config
                .rpc
                .iter()
                .map(|rpc| {
                    (
                        rpc.chain_id,
                        rpc.clients(|_| Some("fixture-key".to_owned()))
                            .expect("valid endpoints"),
                    )
                })
                .collect();
            let routes = crate::routes::RouteSet::with_rpc(config.routes, clients)
                .expect("valid routes")
                .with_daily_budgets(config.hints_per_day, config.quote_snapshots_per_day)
                .expect("validated limits")
                .with_discovery(config.discovery);
            let metrics = render_daily_budget_limits(&routes).expect("metrics");
            for chain in routes.chain_ids() {
                assert!(metrics.lines().any(|line| line
                    == format!(
                        "topup_daily_budget_limit{{name=\"fresh_quote:{chain}\"}} {}",
                        config.discovery.fresh_quote_rounds_per_day
                    )));
            }
            assert!(metrics.lines().any(|line| line
                == format!(
                    "topup_daily_budget_limit{{name=\"hints\"}} {}",
                    config.hints_per_day
                )));
            for chain in routes.rpc().keys() {
                assert!(metrics.lines().any(|line| line
                    == format!(
                        "topup_daily_budget_limit{{name=\"price:{chain}\"}} {}",
                        config.quote_snapshots_per_day
                    )));
            }
        }
    }
    #[test]
    fn latency_buckets_and_labels_are_bounded() {
        let metrics = HttpMetrics::new().unwrap();
        for _ in 0..1000 {
            metrics.observe("/v1/quotes/{id}", "GET", 200, Duration::from_millis(80));
            metrics.observe("unmatched", "ATTACKER", 404, Duration::from_millis(300));
        }
        let requests = metrics.requests.collect();
        assert_eq!(requests[0].get_metric().len(), 2);
        let latency = metrics.latency.collect();
        assert_eq!(latency[0].get_metric().len(), 2);
        let sample = latency[0]
            .get_metric()
            .iter()
            .find(|sample| {
                sample
                    .get_label()
                    .iter()
                    .any(|label| label.value() == "/v1/quotes/{id}")
            })
            .unwrap();
        let histogram = sample.get_histogram();
        assert_eq!(histogram.get_sample_count(), 1000);
        assert!((histogram.get_sample_sum() - 80.0).abs() < 0.001);
        assert_eq!(
            histogram
                .get_bucket()
                .iter()
                .find(|b| b.upper_bound() == 0.1)
                .unwrap()
                .cumulative_count(),
            1000
        );
        let text = TextEncoder::new().encode_to_string(&latency).unwrap();
        assert!(text.contains("_bucket{"));
        assert!(!text.contains("ATTACKER"));
    }
}
