//! Shared fail-closed pricing for quotes and deposit credit.
use crate::{observability::price_metrics, routes::RouteSet};
use chrono::Utc;
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use topup_adapters::pricing::{
    Observation, PriceError, PriceQuote, PriceSource, binance::Binance, chainlink::Chainlink,
    kraken::Kraken, uniswap_v2::UniswapV2,
};
use topup_core::{
    money::ScaledPrice,
    price::{Source, feed},
    route::{PricingMode, RouteFile},
    valuation::{
        FxObservation, UnixSeconds, ValuationError, ValuationPolicy, stablecoin_price,
        validate_spot,
    },
};
/// A pricing refusal with sanitized evidence, converted to JSON at persistence boundaries.
#[derive(Debug)]
pub struct PricingFailure {
    /// Stable failure classification.
    pub code: &'static str,
    /// Sanitized quote audit, or null when no quote audit exists.
    pub evidence: Value,
}
impl PricingFailure {
    pub(crate) fn new(code: &'static str) -> Self {
        Self {
            code,
            evidence: Value::Null,
        }
    }
    fn with_audit(code: &'static str, audit: &Audit) -> Self {
        Self {
            code,
            evidence: json!(audit),
        }
    }
}
#[derive(Default, Serialize)]
struct Audit {
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<PricingMode>,
    observations: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sequencer: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<&'static str>,
}
fn fresh(bound: u64, observed_at: UnixSeconds, now: UnixSeconds) -> bool {
    now.value()
        .checked_sub(observed_at.value())
        .is_some_and(|age| age <= bound)
}
// One Ethereum slot; each cached use still checks the source freshness limits.
const BASE_CHAIN_ID: u64 = 8453;
const SOURCE_REUSE: Duration = Duration::from_secs(12);
// Bound an individual source on long-running confirm steps, capped by its caller deadline.
const SOURCE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
enum Reuse {
    Ttl,
    Fresh,
    Since(tokio::time::Instant),
}

struct Cached<T> {
    value: T,
    completed_at: tokio::time::Instant,
}
type Flight<T> = Shared<BoxFuture<'static, Result<Arc<Cached<T>>, Arc<PriceError>>>>;
struct State<T> {
    cached: Option<Arc<Cached<T>>>,
    in_flight: Option<Flight<T>>,
    waiters: usize,
}
impl<T> Default for State<T> {
    fn default() -> Self {
        Self {
            cached: None,
            in_flight: None,
            waiters: 0,
        }
    }
}
struct Waiter<'a, T> {
    state: &'a Mutex<State<T>>,
    flight: Flight<T>,
}
impl<T> Drop for Waiter<'_, T> {
    fn drop(&mut self) {
        // A poisoned bookkeeping lock is recovered so one failed task cannot strand pricing.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state
            .in_flight
            .as_ref()
            .is_some_and(|flight| flight.ptr_eq(&self.flight))
        {
            state.waiters = state.waiters.saturating_sub(1);
            if state.waiters == 0 {
                state.in_flight = None;
            }
        }
    }
}
struct Coalesced<T> {
    state: Arc<Mutex<State<T>>>,
    source_id: &'static str,
    company: &'static str,
}
impl<T: Clone + Send + Sync + 'static> Coalesced<T> {
    fn new(source_id: &'static str, company: &'static str) -> Self {
        Self {
            state: Arc::new(Mutex::new(State::default())),
            source_id,
            company,
        }
    }
    // A fetch coalesced between API and background callers sends at the priority of whichever caller is polling it, so the reserve is best-effort for coalesced price fetches.
    async fn get(
        &self,
        reuse: Duration,
        arrived: tokio::time::Instant,
        deadline: tokio::time::Instant,
        reusable: impl Fn(&T) -> bool,
        fetch: impl Fn() -> BoxFuture<'static, Result<T, PriceError>>,
    ) -> Result<(T, Option<u64>), PriceError> {
        loop {
            let (waiter, coalesced) = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(cached) = state.cached.as_ref() {
                    let coalesced = cached.completed_at >= arrived;
                    if (coalesced || cached.completed_at.elapsed() <= reuse)
                        && reusable(&cached.value)
                    {
                        price_metrics::cache(
                            self.source_id,
                            self.company,
                            if coalesced { "coalesced" } else { "hit" },
                        );
                        return Ok((cached.value.clone(), Some(cache_age(cached.completed_at))));
                    }
                }
                let (flight, coalesced) = if let Some(flight) = state.in_flight.clone() {
                    state.waiters += 1;
                    (flight, true)
                } else {
                    state.cached = None;
                    let weak_state = Arc::downgrade(&self.state);
                    let fetch = fetch();
                    // Shared is driven by its live awaiters, without a detached task. Dropping
                    // one awaiter leaves the others driving this generation; dropping all of
                    // them cancels it through Waiter, so the next caller starts fresh.
                    let flight = async move {
                        let result = fetch
                            .await
                            .map(|value| {
                                Arc::new(Cached {
                                    value,
                                    completed_at: tokio::time::Instant::now(),
                                })
                            })
                            .map_err(Arc::new);
                        if let Some(state) = weak_state.upgrade() {
                            let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
                            state.cached = result.as_ref().ok().cloned();
                            state.in_flight = None;
                            state.waiters = 0;
                        }
                        result
                    }
                    .boxed()
                    .shared();
                    state.in_flight = Some(flight.clone());
                    state.waiters = 1;
                    (flight, false)
                };
                (
                    Waiter {
                        state: &self.state,
                        flight,
                    },
                    coalesced,
                )
            };
            price_metrics::cache(
                self.source_id,
                self.company,
                if coalesced { "coalesced" } else { "miss" },
            );
            // Joined callers inherit the leader's fetch deadline; fail closed rather than
            // extending it.
            let cached = tokio::time::timeout_at(deadline, waiter.flight.clone())
                .await
                .map_err(|_| PriceError::Timeout)?
                .map_err(|error| (*error).clone())?;
            if coalesced && !reusable(&cached.value) {
                continue;
            }
            return Ok((
                cached.value.clone(),
                coalesced.then(|| cache_age(cached.completed_at)),
            ));
        }
    }
}
fn cache_age(completed_at: tokio::time::Instant) -> u64 {
    u64::try_from(completed_at.elapsed().as_millis()).unwrap_or(u64::MAX)
}
struct SharedSource {
    inner: Arc<dyn PriceSource>,
    reuse: Duration,
    coalesced: Coalesced<PriceQuote>,
    sampled: Coalesced<PriceQuote>,
}
impl SharedSource {
    fn new(
        inner: Arc<dyn PriceSource>,
        reuse: Duration,
        source_id: &'static str,
        company: &'static str,
    ) -> Self {
        Self {
            inner,
            reuse,
            coalesced: Coalesced::new(source_id, company),
            sampled: Coalesced::new(source_id, company),
        }
    }
    fn get_or_build(
        sources: &mut BTreeMap<SourceKey, Arc<Self>>,
        key: SourceKey,
        reuse: Duration,
        source_id: &'static str,
        company: &'static str,
        build: impl FnOnce() -> Result<Arc<dyn PriceSource>, String>,
    ) -> Result<Arc<Self>, String> {
        if let Some(source) = sources.get(&key) {
            return Ok(source.clone());
        }
        let source = Arc::new(Self::new(build()?, reuse, source_id, company));
        sources.insert(key, source.clone());
        Ok(source)
    }
    async fn sample_since(
        &self,
        arrived: tokio::time::Instant,
        deadline: tokio::time::Instant,
    ) -> Result<(), PriceError> {
        self.sampled
            .get(
                Duration::ZERO,
                arrived,
                deadline,
                |_| true,
                || {
                    let inner = self.inner.clone();
                    async move {
                        tokio::time::timeout_at(deadline, inner.sample_since(arrived))
                            .await
                            .map_err(|_| PriceError::Timeout)?
                    }
                    .boxed()
                },
            )
            .await
            .map(|_| ())
    }
    async fn quote_shared(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<(PriceQuote, Option<u64>), PriceError> {
        self.quote_with_reuse(self.reuse, tokio::time::Instant::now(), deadline)
            .await
    }
    async fn quote_shared_fresh(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<(PriceQuote, Option<u64>), PriceError> {
        self.quote_shared_since(tokio::time::Instant::now(), deadline)
            .await
    }
    async fn quote_shared_since(
        &self,
        arrived: tokio::time::Instant,
        deadline: tokio::time::Instant,
    ) -> Result<(PriceQuote, Option<u64>), PriceError> {
        self.quote_with_reuse(Duration::ZERO, arrived, deadline)
            .await
    }
    async fn quote_with_reuse(
        &self,
        reuse: Duration,
        arrived: tokio::time::Instant,
        deadline: tokio::time::Instant,
    ) -> Result<(PriceQuote, Option<u64>), PriceError> {
        self.coalesced
            .get(reuse, arrived, deadline, reusable, || {
                let inner = self.inner.clone();
                async move {
                    tokio::time::timeout_at(deadline, async {
                        if reuse.is_zero() {
                            inner.quote_since(arrived).await
                        } else {
                            inner.quote().await
                        }
                    })
                    .await
                    .map_err(|_| PriceError::Timeout)?
                }
                .boxed()
            })
            .await
    }
}
fn reusable(quote: &PriceQuote) -> bool {
    quote
        .reuse_until
        .is_none_or(|until| validation_time().is_ok_and(|now| now.value() <= until.value()))
}
struct SharedSequencer {
    inner: Arc<Chainlink>,
    grace_s: u64,
    coalesced: Coalesced<Value>,
}
impl SharedSequencer {
    async fn evidence_for(
        &self,
        reuse: Reuse,
        deadline: tokio::time::Instant,
    ) -> Result<Value, PriceError> {
        let (purpose, arrived) = match reuse {
            Reuse::Ttl => (
                topup_adapters::pricing::snapshot::SnapshotUse::Quote,
                tokio::time::Instant::now(),
            ),
            Reuse::Fresh => (
                topup_adapters::pricing::snapshot::SnapshotUse::Confirm,
                tokio::time::Instant::now(),
            ),
            Reuse::Since(arrived) => (
                topup_adapters::pricing::snapshot::SnapshotUse::Confirm,
                arrived,
            ),
        };
        self.coalesced
            .get(
                Duration::ZERO,
                tokio::time::Instant::now(),
                deadline,
                |_| true,
                || {
                    let inner = self.inner.clone();
                    let grace_s = self.grace_s;
                    async move {
                        tokio::time::timeout_at(
                            deadline,
                            inner.sequencer_since(grace_s, purpose, arrived),
                        )
                        .await
                        .map_err(|_| PriceError::Timeout)?
                    }
                    .boxed()
                },
            )
            .await
            .map(|(value, _)| value)
    }
}
#[derive(Clone, PartialEq, Eq, Hash, Ord, PartialOrd)]
enum SourceKey {
    Kraken {
        symbol: String,
    },
    Binance {
        symbol: String,
    },
    Chainlink {
        feed: String,
        chain_id: u64,
    },
    UniswapV2Twap {
        config: topup_core::price::TwapConfig,
    },
    Sequencer {
        feed: String,
        chain_id: u64,
        grace_s: u64,
    },
}
struct Entry {
    source: Arc<SharedSource>,
    company: &'static str,
    source_id: &'static str,
    asset: Option<String>,
    max_age_s: Option<u64>,
    usdt_quoted: bool,
    descriptor: Option<Value>,
}
/// Per-role ordered sources, shared by every valuation path.
pub struct PricingRuntime {
    sources: Vec<Entry>,
    primary: Vec<Entry>,
    check: Vec<Entry>,
    fx: Vec<Entry>,
    sequencer: Option<Arc<SharedSequencer>>,
    stuck_since: std::sync::Mutex<Option<Instant>>,
}
/// Shared pricing runtimes indexed by attested route name and version.
pub type PricingRuntimes = Arc<BTreeMap<(String, u64), Arc<PricingRuntime>>>;

impl PricingRuntime {
    /// Builds one shared pricing runtime for every attested route version.
    pub fn build_all(routes: &RouteSet, pool: sqlx::PgPool) -> Result<PricingRuntimes, String> {
        let mut calls =
            BTreeMap::<u64, Vec<(alloy_primitives::Address, alloy_primitives::Bytes)>>::new();
        let mut policies = std::collections::BTreeSet::new();
        for route in routes.routes() {
            for (_, list) in route.pricing.roles() {
                for source in list {
                    match source {
                        Source::Chainlink {
                            feed: name,
                            chain_id,
                            ..
                        } => calls.entry(*chain_id).or_default().extend(
                            topup_adapters::pricing::chainlink::calls(
                                feed(name, *chain_id).ok_or("unsupported feed")?,
                            )
                            .map_err(|e| e.to_string())?,
                        ),
                        Source::UniswapV2Twap { twap, .. } => {
                            calls
                                .entry(1)
                                .or_default()
                                .extend(topup_adapters::pricing::uniswap_v2::calls());
                            calls.entry(1).or_default().extend(
                                topup_adapters::pricing::chainlink::calls(
                                    feed("ETH_USD", 1).ok_or("unsupported feed")?,
                                )
                                .map_err(|e| e.to_string())?,
                            );
                            policies.insert(twap.clone());
                        }
                        _ => {}
                    }
                }
            }
            if let Some(sequencer) = &route.pricing.sequencer_uptime {
                calls.entry(BASE_CHAIN_ID).or_default().extend(
                    topup_adapters::pricing::chainlink::calls(
                        feed(&sequencer.feed, BASE_CHAIN_ID).ok_or("unsupported sequencer")?,
                    )
                    .map_err(|e| e.to_string())?,
                );
            }
        }
        let store: Arc<dyn topup_adapters::pricing::uniswap_v2::ObservationStore> =
            Arc::new(crate::db::pricing::TwapStore::with_interval(
                pool.clone(),
                routes.twap_sample_interval_s(),
            ));
        let budget: Arc<dyn topup_adapters::pricing::snapshot::SnapshotBudget> =
            Arc::new(crate::db::pricing::PriceBudget {
                pool,
                limit: routes.quote_snapshots_per_day(),
            });
        let mut snapshots = BTreeMap::new();
        for (chain, calls) in calls {
            let mut snapshot = topup_adapters::pricing::snapshot::Snapshots::new(
                chain,
                routes
                    .provider(chain, 0)
                    .map_err(|e| e.to_string())?
                    .clone(),
                routes
                    .provider(chain, 1)
                    .map_err(|e| e.to_string())?
                    .clone(),
                calls,
                Some(budget.clone()),
            );
            if chain == 1 {
                for policy in &policies {
                    snapshot = snapshot.with_twap_guard(policy.clone(), store.clone());
                }
            }
            snapshots.insert(chain, Arc::new(snapshot));
        }
        let mut runtimes = BTreeMap::new();
        let mut sources = BTreeMap::new();
        let mut sequencers = BTreeMap::new();
        for route in routes.routes() {
            let key = (route.route.clone(), route.version);
            let runtime = Self::configured(
                route,
                &snapshots,
                store.clone(),
                &mut sources,
                &mut sequencers,
            )?;
            if runtimes.insert(key.clone(), Arc::new(runtime)).is_some() {
                return Err(format!(
                    "duplicate pricing runtime for route `{}` version {}",
                    key.0, key.1
                ));
            }
        }
        Ok(Arc::new(runtimes))
    }
    /// Constructs only explicitly configured sources, never a restricted default.
    fn configured(
        route: &RouteFile,
        snapshots: &BTreeMap<u64, Arc<topup_adapters::pricing::snapshot::Snapshots>>,
        store: Arc<dyn topup_adapters::pricing::uniswap_v2::ObservationStore>,
        sources: &mut BTreeMap<SourceKey, Arc<SharedSource>>,
        sequencers: &mut BTreeMap<SourceKey, Arc<SharedSequencer>>,
    ) -> Result<Self, String> {
        route
            .pricing
            .validate(route.chain.chain_id, &route.asset.symbol, route.livemode)
            .map_err(|e| e.to_string())?;
        let mut entries = |list: &[Source]| -> Result<Vec<Entry>, String> {
            list.iter()
                .map(|s| {
                    let source_id = match s {
                        Source::UniswapV2Twap { .. } => "uniswap_v2_twap",
                        _ => s.company(),
                    };
                    let source = match s {
                        Source::Kraken { symbol, .. } => SharedSource::get_or_build(
                            sources,
                            SourceKey::Kraken {
                                symbol: symbol.clone(),
                            },
                            Duration::ZERO,
                            source_id,
                            s.company(),
                            || {
                                Ok(Arc::new(
                                    Kraken::new(symbol.clone()).map_err(|e| e.to_string())?,
                                ))
                            },
                        )?,
                        Source::Binance { symbol, .. } => SharedSource::get_or_build(
                            sources,
                            SourceKey::Binance {
                                symbol: symbol.clone(),
                            },
                            Duration::ZERO,
                            source_id,
                            s.company(),
                            || {
                                Ok(Arc::new(
                                    Binance::new(symbol.clone()).map_err(|e| e.to_string())?,
                                ))
                            },
                        )?,
                        Source::UniswapV2Twap { twap, .. } => SharedSource::get_or_build(
                            sources,
                            SourceKey::UniswapV2Twap {
                                config: twap.clone(),
                            },
                            SOURCE_REUSE,
                            source_id,
                            s.company(),
                            || {
                                Ok(Arc::new(
                                    UniswapV2::with_snapshots(
                                        snapshots
                                            .get(&1)
                                            .ok_or("missing Ethereum snapshots")?
                                            .clone(),
                                        twap.clone(),
                                        store.clone(),
                                    )
                                    .map_err(|e| e.to_string())?,
                                ))
                            },
                        )?,
                        Source::Chainlink {
                            feed: name,
                            chain_id: chain,
                            ..
                        } => SharedSource::get_or_build(
                            sources,
                            SourceKey::Chainlink {
                                feed: name.clone(),
                                chain_id: *chain,
                            },
                            SOURCE_REUSE,
                            source_id,
                            s.company(),
                            || {
                                Ok(Arc::new(Chainlink::with_snapshots(
                                    snapshots
                                        .get(chain)
                                        .ok_or("missing chain snapshots")?
                                        .clone(),
                                    feed(name, *chain).ok_or("unsupported feed")?,
                                )))
                            },
                        )?,
                    };
                    let max_age_s = match s {
                        Source::UniswapV2Twap { twap, .. } => Some(twap.max_sample_age_s),
                        Source::Chainlink {
                            feed: name,
                            chain_id,
                            ..
                        } => Some({
                            let metadata = feed(name, *chain_id).ok_or("unsupported feed")?;
                            metadata.heartbeat_s.saturating_add(metadata.margin_s)
                        }),
                        _ => None,
                    };
                    Ok(Entry {
                        source,
                        company: s.company(),
                        source_id,
                        asset: Some(s.asset().to_owned()),
                        max_age_s,
                        usdt_quoted: matches!(s, Source::Binance { .. }),
                        descriptor: Some(
                            serde_json::to_value(s).map_err(|_| "price source encoding failed")?,
                        ),
                    })
                })
                .collect()
        };
        let sequencer = route
            .pricing
            .sequencer_uptime
            .as_ref()
            .map(|s| -> Result<_, String> {
                let key = SourceKey::Sequencer {
                    feed: s.feed.clone(),
                    chain_id: BASE_CHAIN_ID,
                    grace_s: s.grace_s,
                };
                if let Some(sequencer) = sequencers.get(&key) {
                    return Ok(sequencer.clone());
                }
                let sequencer = Arc::new(SharedSequencer {
                    inner: Arc::new(Chainlink::with_snapshots(
                        snapshots
                            .get(&BASE_CHAIN_ID)
                            .ok_or("missing Base snapshots")?
                            .clone(),
                        feed(&s.feed, BASE_CHAIN_ID).ok_or("unsupported sequencer feed")?,
                    )),
                    grace_s: s.grace_s,
                    coalesced: Coalesced::new("sequencer", "chainlink"),
                });
                sequencers.insert(key, sequencer.clone());
                Ok(sequencer)
            })
            .transpose()?;
        Ok(Self {
            sources: entries(&route.pricing.sources)?,
            primary: entries(&route.pricing.primary)?,
            check: entries(&route.pricing.check)?,
            fx: entries(&route.pricing.fx)?,
            sequencer,
            stuck_since: std::sync::Mutex::new(None),
        })
    }
    /// Accumulate TWAP history even when no merchant requests a quote.
    pub async fn sample_twaps(&self, route: &RouteFile, arrived: tokio::time::Instant) {
        for (role, entry) in self
            .primary
            .iter()
            .map(|entry| ("primary", entry))
            .chain(self.check.iter().map(|entry| ("check", entry)))
            .filter(|(_, entry)| entry.company == "uniswap-v2-onchain")
        {
            let deadline = tokio::time::Instant::now() + SOURCE_TIMEOUT;
            let code = match tokio::time::timeout_at(
                deadline,
                entry.source.sample_since(arrived, deadline),
            )
            .await
            {
                Ok(Ok(())) => continue,
                Ok(Err(error)) => error_code(&error),
                Err(_) => error_code(&PriceError::Timeout),
            };
            price_metrics::refusal(route, role, entry.source_id, entry.company, code);
        }
    }

    /// Injects independent adapters for deterministic tests.
    pub fn injected(
        primary: Arc<dyn PriceSource>,
        check: Option<Arc<dyn PriceSource>>,
        fx: Option<Arc<dyn PriceSource>>,
    ) -> Self {
        let entry = |source| Entry {
            source: Arc::new(SharedSource::new(
                source,
                Duration::ZERO,
                "injected",
                "injected",
            )),
            company: "injected",
            source_id: "injected",
            asset: None,
            max_age_s: None,
            usdt_quoted: true,
            descriptor: None,
        };
        Self {
            sources: vec![],
            primary: vec![entry(primary)],
            check: check.into_iter().map(entry).collect(),
            fx: fx.into_iter().map(entry).collect(),
            sequencer: None,
            stuck_since: std::sync::Mutex::new(None),
        }
    }
    #[cfg(test)]
    pub(crate) fn injected_onchain(
        primary: Arc<dyn PriceSource>,
        check: Option<Arc<dyn PriceSource>>,
        fx: Option<Arc<dyn PriceSource>>,
    ) -> Self {
        let mut runtime = Self::injected(primary, check, fx);
        for entry in runtime
            .primary
            .iter_mut()
            .chain(&mut runtime.check)
            .chain(&mut runtime.fx)
        {
            entry.source = Arc::new(SharedSource::new(
                entry.source.inner.clone(),
                SOURCE_REUSE,
                entry.source_id,
                entry.company,
            ));
        }
        runtime
    }
    /// Fetches every stablecoin source or the first healthy source in each volatile role.
    pub async fn fetch(
        &self,
        route: &RouteFile,
        deadline: tokio::time::Instant,
    ) -> Result<ValidatedQuote, PricingFailure> {
        self.fetch_with_reuse(route, Reuse::Ttl, deadline).await
    }
    /// Crediting fetches fresh evidence, sharing only fetches completed after arrival.
    pub async fn fetch_fresh(
        &self,
        route: &RouteFile,
        deadline: tokio::time::Instant,
    ) -> Result<ValidatedQuote, PricingFailure> {
        self.fetch_with_reuse(route, Reuse::Fresh, deadline).await
    }
    async fn fetch_with_reuse(
        &self,
        route: &RouteFile,
        reuse: Reuse,
        deadline: tokio::time::Instant,
    ) -> Result<ValidatedQuote, PricingFailure> {
        let reuse = if matches!(reuse, Reuse::Fresh) {
            Reuse::Since(tokio::time::Instant::now())
        } else {
            reuse
        };
        let result = self.fetch_inner(route, reuse, deadline).await;
        if let Err(evidence) = &result {
            price_metrics::failure(route, evidence);
        }
        match self.stuck_since.lock() {
            Ok(mut since) => {
                let age = if result.is_ok() {
                    *since = None;
                    0
                } else {
                    since.get_or_insert_with(Instant::now).elapsed().as_secs()
                };
                price_metrics::stuck(route, age);
            }
            Err(_) => tracing::error!("price stuck metric lock failed"),
        }
        result
    }
    async fn fetch_inner(
        &self,
        route: &RouteFile,
        reuse: Reuse,
        deadline: tokio::time::Instant,
    ) -> Result<ValidatedQuote, PricingFailure> {
        let mut audit = Audit {
            mode: Some(route.pricing.mode),
            ..Audit::default()
        };
        if let Some(sequencer) = &self.sequencer {
            match sequencer
                .evidence_for(
                    reuse,
                    deadline.min(tokio::time::Instant::now() + SOURCE_TIMEOUT),
                )
                .await
            {
                Ok(evidence) => audit.sequencer = Some(evidence),
                Err(error) => {
                    let code = error_code(&error);
                    if let PriceError::Feed { evidence, .. } = error {
                        audit.sequencer = Some(evidence);
                    }
                    if code == "divergent" {
                        price_metrics::source_event(
                            route,
                            "sequencer",
                            "chainlink",
                            "chainlink",
                            code,
                        );
                    }
                    audit.decision = Some(code);
                    let failure = PricingFailure::with_audit(code, &audit);
                    price_metrics::decision(route, code, &failure.evidence);
                    return Err(failure);
                }
            }
        }
        let result = if route.pricing.mode == PricingMode::Stablecoin {
            let sources = if self.sources.is_empty() {
                &self.primary
            } else {
                &self.sources
            };
            let mut healthy = false;
            let mut depeg = false;
            let mut observed = Vec::new();
            for entry in sources.iter().filter(|e| {
                e.asset
                    .as_ref()
                    .is_none_or(|asset| asset == &route.asset.symbol)
            }) {
                let quote = observe(entry, route, "sources", &mut audit, reuse, deadline).await?;
                if let Some(quote) = quote {
                    observed.push((
                        quote.valuation,
                        entry.max_age_s.unwrap_or(route.pricing.max_age_s),
                    ));
                }
            }
            let now = validation_time()?;
            for (o, bound) in observed {
                if !fresh(bound, o.observed_at, now) {
                    continue;
                }
                healthy = true;
                let mut policy = ValuationPolicy::from(&route.pricing);
                policy.max_age_s = bound;
                policy.max_deviation_bps = route.pricing.peg_band_bps;
                if stablecoin_price(&o, now, policy).is_err() {
                    price_metrics::source_event(
                        route,
                        "sources",
                        o.source.as_str(),
                        o.source.as_str(),
                        "depeg",
                    );
                    depeg = true;
                }
            }

            if depeg {
                Err("depeg")
            } else if !healthy {
                Err("source_failure")
            } else {
                ScaledPrice::new(100_000_000, 8).map_err(|_| "out_of_range")
            }
        } else {
            let mut pa = Audit::default();
            let mut ca = Audit::default();
            let mut fa = Audit::default();
            let (primary, check, fx) = tokio::join!(
                first(&self.primary, route, "primary", &mut pa, reuse, deadline),
                first(&self.check, route, "check", &mut ca, reuse, deadline),
                first(&self.fx, route, "fx", &mut fa, reuse, deadline)
            );
            audit.observations.extend(
                pa.observations
                    .into_iter()
                    .chain(ca.observations)
                    .chain(fa.observations),
            );
            if let Some(error) = [&primary, &check, &fx]
                .iter()
                .find_map(|r| r.as_ref().err())
            {
                audit.decision = Some(error.code);
                return Err(PricingFailure::with_audit(error.code, &audit));
            }
            let primary = primary?;
            let check = check?;
            let fx = fx?;
            match (primary, check, fx) {
                (Some((pe, p)), Some((ce, c)), Some((fe, f)))
                    if p.valuation.source != c.valuation.source
                        && f.valuation.source != c.valuation.source =>
                {
                    // Compare current markets, then retain the primary's conservative valuation.
                    let p_agreement = Observation {
                        price: p.agreement_price,
                        ..p.valuation.clone()
                    };
                    let c_agreement = Observation {
                        price: c.agreement_price,
                        ..c.valuation.clone()
                    };
                    let (p, c, f) = (p.valuation, c.valuation, f.valuation);
                    let now = validation_time()?;
                    for (o, entry) in [(&p, pe), (&c, ce), (&f, fe)] {
                        let bound = entry.max_age_s.unwrap_or(route.pricing.max_age_s);
                        if !fresh(bound, o.observed_at, now) {
                            return Err(PricingFailure::with_audit("stale", &audit));
                        }
                    }
                    let mut policy = ValuationPolicy::from(&route.pricing);
                    policy.max_age_s = u64::MAX;
                    let usdt_quoted = ce.usdt_quoted;
                    let mut fx_policy = policy;
                    fx_policy.max_deviation_bps = policy.max_fx_deviation_bps;
                    stablecoin_price(&f, now, fx_policy)
                        .map_err(|_| "fx_depeg")
                        .and_then(|dollar| {
                            validate_spot(
                                &p_agreement,
                                &c_agreement,
                                Some(&FxObservation {
                                    source: f.source,
                                    rate: if usdt_quoted { f.price } else { dollar },
                                    observed_at: f.observed_at,
                                }),
                                now,
                                policy,
                            )
                            .map(|_| p.price)
                            .map_err(|e| valuation_error_code(&e))
                        })
                }
                (Some(_), Some(_), Some(_)) => Err("company_overlap"),
                _ => Err(
                    if audit.observations.iter().any(|o| o["error"] == "stale") {
                        "stale"
                    } else {
                        "source_failure"
                    },
                ),
            }
        };
        match result {
            Ok(price) => {
                audit.decision = Some("accepted");
                Ok(ValidatedQuote {
                    price,
                    evidence: json!(audit),
                })
            }
            Err(code) => {
                audit.decision = Some(code);
                let failure = PricingFailure::with_audit(code, &audit);
                price_metrics::decision(route, code, &failure.evidence);
                Err(failure)
            }
        }
    }
}
async fn first<'a>(
    entries: &'a [Entry],
    route: &RouteFile,
    role: &str,
    audit: &mut Audit,
    reuse: Reuse,
    deadline: tokio::time::Instant,
) -> Result<Option<(&'a Entry, PriceQuote)>, PricingFailure> {
    for (index, entry) in entries.iter().enumerate() {
        if let Some(observation) = observe(entry, route, role, audit, reuse, deadline).await? {
            if index > 0 {
                price_metrics::failover(route, role, entry.source_id, entry.company);
            }
            return Ok(Some((entry, observation)));
        }
    }
    Ok(None)
}
async fn observe(
    entry: &Entry,
    route: &RouteFile,
    role: &str,
    audit: &mut Audit,
    reuse: Reuse,
    deadline: tokio::time::Instant,
) -> Result<Option<PriceQuote>, PricingFailure> {
    let deadline = deadline.min(tokio::time::Instant::now() + SOURCE_TIMEOUT);
    let result = match reuse {
        Reuse::Ttl => entry.source.quote_shared(deadline).await,
        Reuse::Fresh => entry.source.quote_shared_fresh(deadline).await,
        Reuse::Since(arrived) => entry.source.quote_shared_since(arrived, deadline).await,
    };
    let cached_age_ms = result.as_ref().ok().and_then(|(_, age_ms)| *age_ms);
    let now = validation_time()?;
    let result = result.and_then(|(quote, age_ms)| {
        let o = &quote.valuation;
        if !fresh(
            entry.max_age_s.unwrap_or(route.pricing.max_age_s),
            o.observed_at,
            now,
        ) {
            Err(PriceError::Stale)
        } else if role == "check"
            && quote
                .spread_bps
                .is_some_and(|spread| spread > u64::from(route.pricing.max_deviation_bps.value()))
        {
            Err(PriceError::Feed {
                class: "wide_spread",
                evidence: quote.evidence,
            })
        } else {
            Ok((quote, age_ms))
        }
    });
    let (evidence, observation) = match result {
        Ok((quote, age_ms)) => {
            let o = &quote.valuation;
            let mut evidence = json!({"role":role, "company":entry.company, "source":o.source.as_str(), "descriptor":entry.descriptor, "price_scaled":o.price.value().to_string(), "agreement_price_scaled":quote.agreement_price.value().to_string(), "observed_at":o.observed_at.value(), "age_s":now.value().saturating_sub(o.observed_at.value()), "data":quote.evidence});
            if let Some(age_ms) = age_ms {
                evidence["cached"] = json!({"age_ms": age_ms});
            }
            (evidence, Some(quote))
        }
        Err(error) => {
            if error == PriceError::SnapshotBudgetExhausted {
                audit.decision = Some("price_unavailable");
                return Err(PricingFailure::with_audit("price_unavailable", audit));
            }
            let code = error_code(&error);
            let mut evidence = json!({"role":role,"company":entry.company,"source":entry.source_id,"descriptor":entry.descriptor,"error":code,"data": match &error {PriceError::Feed {evidence,..} => evidence.clone(), _ => Value::Null}});
            if let Some(age_ms) = cached_age_ms {
                evidence["cached"] = json!({"age_ms": age_ms});
            }
            audit.observations.push(evidence);
            price_metrics::health(route, role, entry.source_id, entry.company, false);
            if code.starts_with("twap_") {
                price_metrics::refusal(route, role, entry.source_id, entry.company, code);
                audit.decision = Some(code);
                return Err(PricingFailure::with_audit(code, audit));
            }
            if code == "divergent" {
                audit.decision = Some("divergent");
                price_metrics::source_event(
                    route,
                    role,
                    entry.source_id,
                    entry.company,
                    "divergent",
                );
                return Err(PricingFailure::with_audit("divergent", audit));
            }
            return Ok(None);
        }
    };
    audit.observations.push(evidence);
    price_metrics::health(route, role, entry.source_id, entry.company, true);
    Ok(observation)
}
fn error_code(error: &PriceError) -> &'static str {
    match error {
        PriceError::Feed { class, .. } => class,
        PriceError::Timeout => "timeout",
        PriceError::RpcUnavailable => "outage",
        PriceError::Stale => "stale",
        PriceError::Disagreement => "divergent",
        PriceError::SequencerUnavailable => "sequencer_down",
        PriceError::HttpStatus(_) | PriceError::Request(_) => "outage",
        _ => "malformed",
    }
}

/// A validated current price plus provider evidence safe to persist.
pub struct ValidatedQuote {
    /// Validated eight-decimal USD price.
    pub price: ScaledPrice,
    /// Sanitized source observations and validation mode.
    pub evidence: Value,
}

fn validation_time() -> Result<UnixSeconds, PricingFailure> {
    #[cfg(test)]
    if let Ok(now) = tests::GOLDEN_NOW.try_with(|now| *now) {
        return Ok(UnixSeconds::new(now));
    }
    u64::try_from(Utc::now().timestamp())
        .map(UnixSeconds::new)
        .map_err(|_| PricingFailure::new("invalid_clock"))
}

/// Stable validation error code shared with transition evidence.
pub(crate) const fn valuation_error_code(error: &ValuationError) -> &'static str {
    match error {
        ValuationError::Stale { .. } => "stale",
        ValuationError::Divergent { .. } => "divergent",
        ValuationError::FxDepeg => "fx_depeg",
        ValuationError::FxMissing => "fx_missing",
        ValuationError::Depeg => "depeg",
        ValuationError::BelowMinimum => "below_minimum",
        ValuationError::ArithmeticOutOfRange | ValuationError::Credit(_) => "out_of_range",
    }
}

#[cfg(test)]
mod tests;
