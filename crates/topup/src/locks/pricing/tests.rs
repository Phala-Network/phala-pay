use super::*;
use async_trait::async_trait;
use topup_core::valuation::SourceId;

fn test_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(60)
}
tokio::task_local! {
    pub(super) static GOLDEN_NOW: u64;
}

// Literal serialized snapshots pin persisted field names, nulls, ordering, and types.
fn golden_observation(role: &str, company: &str, price: &str) -> String {
    format!(
        r#"{{"age_s":0,"agreement_price_scaled":"{price}","company":"{company}","data":null,"descriptor":null,"observed_at":1700000000,"price_scaled":"{price}","role":"{role}","source":"{company}"}}"#
    )
}

fn golden_audit(mode: &str, decision: &str, observations: &[String]) -> String {
    format!(
        r#"{{"decision":"{decision}","mode":"{mode}","observations":[{}]}}"#,
        observations.join(",")
    )
}

fn golden_failure(code: &str, audit: &str) -> String {
    format!(r#"{{"error":"{code}","quote":{audit},"stage":"pricing"}}"#)
}

#[tokio::test]
async fn golden_persisted_pricing_json() {
    GOLDEN_NOW.scope(1_700_000_000, golden_cases()).await;
}

async fn golden_cases() {
    let route = route();
    let volatile = [
        golden_observation("primary", "kraken", "10000000"),
        golden_observation("check", "binance", "10000000"),
        golden_observation("fx", "chainlink", "100000000"),
    ];
    let quote = runtime().fetch(&route, test_deadline()).await.ok().unwrap();
    assert_eq!(
        serde_json::to_vec(&quote.evidence).unwrap(),
        golden_audit("volatile", "accepted", &volatile).as_bytes()
    );

    let mut r = runtime();
    r.primary[0] = entry("kraken", 20_000_000, 0, None);
    let mut divergent = volatile.clone();
    divergent[0] = golden_observation("primary", "kraken", "20000000");
    assert_eq!(
        serde_json::to_vec(&Value::from(
            r.fetch(&route, test_deadline()).await.err().unwrap()
        ))
        .unwrap(),
        golden_failure(
            "divergent",
            &golden_audit("volatile", "divergent", &divergent)
        )
        .as_bytes()
    );

    r.primary[0] = entry("kraken", 10_000_000, 1000, None);
    let mut stale = volatile.clone();
    stale[0] = r#"{"company":"kraken","data":null,"descriptor":null,"error":"stale","role":"primary","source":"kraken"}"#.into();
    assert_eq!(
        serde_json::to_vec(&Value::from(
            r.fetch(&route, test_deadline()).await.err().unwrap()
        ))
        .unwrap(),
        golden_failure("stale", &golden_audit("volatile", "stale", &stale)).as_bytes()
    );

    for code in [
        "twap_history",
        "twap_liquidity",
        "twap_stale_sample",
        "twap_spot_divergence",
        "twap_sample_jump",
        "twap_storage",
        "twap_reorg",
        "twap_sample_order",
        "twap_token_order",
    ] {
        r.primary = vec![
            entry(
                "uniswap-v2-onchain",
                10_000_000,
                0,
                Some(PriceError::Feed {
                    class: code,
                    evidence: json!({"window_s":1800}),
                }),
            ),
            entry("fallback", 10_000_000, 0, None),
        ];
        let mut refused = volatile.clone();
        refused[0] = format!(
            r#"{{"company":"uniswap-v2-onchain","data":{{"window_s":1800}},"descriptor":null,"error":"{code}","role":"primary","source":"uniswap_v2_twap"}}"#
        );
        assert_eq!(
            serde_json::to_vec(&Value::from(
                r.fetch(&route, test_deadline()).await.err().unwrap()
            ))
            .unwrap(),
            golden_failure(code, &golden_audit("volatile", code, &refused)).as_bytes(),
            "{code}"
        );
    }

    let mut route = route;
    route.pricing.mode = PricingMode::Stablecoin;
    r.sources = vec![
        entry("healthy", 100_000_000, 0, None),
        entry("chainlink", 100_000_000, 0, None),
    ];
    let mut stable = [
        golden_observation("sources", "healthy", "100000000"),
        golden_observation("sources", "chainlink", "100000000"),
    ];
    let quote = r.fetch(&route, test_deadline()).await.ok().unwrap();
    assert_eq!(
        serde_json::to_vec(&quote.evidence).unwrap(),
        golden_audit("stablecoin", "accepted", &stable).as_bytes()
    );
    r.sources[1] = entry("chainlink", 98_000_000, 0, None);
    stable[1] = golden_observation("sources", "chainlink", "98000000");
    assert_eq!(
        serde_json::to_vec(&Value::from(
            r.fetch(&route, test_deadline()).await.err().unwrap()
        ))
        .unwrap(),
        golden_failure("depeg", &golden_audit("stablecoin", "depeg", &stable)).as_bytes()
    );
}

struct Fixture {
    id: &'static str,
    price: u64,
    age: u64,
    error: Option<PriceError>,
    spread_bps: Option<u64>,
    evidence: Value,
}
#[async_trait]
impl PriceSource for Fixture {
    async fn observe(&self) -> Result<Observation, PriceError> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        Ok(Observation {
            source: SourceId::new(self.id),
            price: ScaledPrice::new(self.price, 8).unwrap(),
            observed_at: UnixSeconds::new(
                validation_time().unwrap().value().saturating_sub(self.age),
            ),
        })
    }
    async fn quote(&self) -> Result<PriceQuote, PriceError> {
        let valuation = self.observe().await?;
        Ok(PriceQuote {
            agreement_price: valuation.price,
            valuation,
            spread_bps: self.spread_bps,
            evidence: self.evidence.clone(),
            reuse_until: None,
        })
    }
}
fn entry(id: &'static str, price: u64, age: u64, error: Option<PriceError>) -> Entry {
    Entry {
        source: Arc::new(SharedSource::new(
            Arc::new(Fixture {
                id,
                price,
                age,
                error,
                spread_bps: None,
                evidence: Value::Null,
            }),
            Duration::ZERO,
            id,
            id,
        )),
        company: id,
        source_id: if id == "uniswap-v2-onchain" {
            "uniswap_v2_twap"
        } else {
            id
        },
        asset: None,
        max_age_s: None,
        usdt_quoted: true,
        descriptor: None,
    }
}
fn runtime() -> PricingRuntime {
    PricingRuntime {
        sources: vec![],
        primary: vec![entry("kraken", 10_000_000, 0, None)],
        check: vec![entry("binance", 10_000_000, 0, None)],
        fx: vec![entry("chainlink", 100_000_000, 0, None)],
        sequencer: None,
        stuck_since: std::sync::Mutex::new(None),
    }
}
fn route() -> RouteFile {
    serde_saphyr::from_str(include_str!("../../../tests/fixtures/phala-cloud-pha.yaml")).unwrap()
}

fn kraken_book(price: u64, spread_bps: u64, bid: &str, ask: &str) -> Entry {
    let mut entry = entry("kraken", price, 0, None);
    entry.usdt_quoted = false;
    entry.source = Arc::new(SharedSource::new(
        Arc::new(Fixture {
            id: "kraken",
            price,
            age: 0,
            error: None,
            spread_bps: Some(spread_bps),
            evidence: json!({"bid":bid,"ask":ask,"last":"0.07183","spread_bps":spread_bps}),
        }),
        Duration::ZERO,
        "kraken",
        "kraken",
    ));
    entry
}

#[tokio::test]
async fn kraken_mid_accepts_incident_market_and_rejects_two_percent_deviation() {
    GOLDEN_NOW
        .scope(1_700_000_000, async {
            let mut r = runtime();
            r.primary = vec![entry("uniswap_v2_twap", 7_279_000, 0, None)];
            r.check = vec![kraken_book(7_289_000, 22, "0.07281", "0.07297")];
            let quote = r.fetch(&route(), test_deadline()).await.unwrap();
            assert_eq!(quote.price.value(), 7_279_000);
            let observations = [
                golden_observation("primary", "uniswap_v2_twap", "7279000"),
                r#"{"age_s":0,"agreement_price_scaled":"7289000","company":"kraken","data":{"ask":"0.07297","bid":"0.07281","last":"0.07183","spread_bps":22},"descriptor":null,"observed_at":1700000000,"price_scaled":"7289000","role":"check","source":"kraken"}"#.into(),
                golden_observation("fx", "chainlink", "100000000"),
            ];
            assert_eq!(
                serde_json::to_vec(&quote.evidence).unwrap(),
                golden_audit("volatile", "accepted", &observations).as_bytes()
            );

            r.check = vec![kraken_book(7_424_580, 0, "0.07424580", "0.07424580")];
            assert_eq!(
                r.fetch(&route(), test_deadline()).await.err().unwrap().code,
                "divergent"
            );
        })
        .await;
}

#[tokio::test]
async fn wide_kraken_spread_is_unavailable_and_can_fail_over_without_disagreement() {
    let mut route = route();
    route.route = "kraken-wide-spread-fixture".into();
    route.pricing.max_deviation_bps = topup_core::money::Bps::new(100).unwrap();
    let mut r = runtime();
    r.primary = vec![entry("uniswap_v2_twap", 10_000_000, 0, None)];
    r.check = vec![kraken_book(10_200_000, 101, "0.1014849", "0.1025151")];
    let failure = r.fetch(&route, test_deadline()).await.err().unwrap();
    assert_eq!(failure.code, "source_failure");
    assert_eq!(failure.evidence["observations"][1]["error"], "wide_spread");
    assert_eq!(
        failure.evidence["observations"][1]["data"]["spread_bps"],
        101
    );

    r.check.push(entry("fallback", 10_000_000, 0, None));
    let quote = r.fetch(&route, test_deadline()).await.unwrap();
    assert_eq!(quote.evidence["decision"], "accepted");
    assert_eq!(quote.evidence["observations"][1]["error"], "wide_spread");
    assert_eq!(quote.evidence["observations"][2]["source"], "fallback");

    let metrics = price_metrics::collect().unwrap();
    let disagreements = metrics
        .iter()
        .find(|family| family.name() == "price_disagreement_total")
        .unwrap();
    assert!(disagreements.get_metric().iter().all(|metric| {
        !metric
            .get_label()
            .iter()
            .any(|label| label.name() == "route" && label.value() == route.route)
            || metric.get_counter().get_value() == 0.0
    }));

    r.check = vec![kraken_book(10_000_000, 100, "0.0995", "0.1005")];
    assert!(r.fetch(&route, test_deadline()).await.is_ok());
}

struct TwapFixture {
    spot_units: u64,
}
#[async_trait]
impl PriceSource for TwapFixture {
    async fn observe(&self) -> Result<Observation, PriceError> {
        self.quote().await.map(|q| q.valuation)
    }
    async fn quote(&self) -> Result<PriceQuote, PriceError> {
        use alloy_primitives::{B256, U256};
        use topup_adapters::pricing::uniswap_v2::{Sample, average, usd_price, valuation_price};
        let now = validation_time().unwrap().value();
        let twap = U256::from(10_000) << 112_usize;
        let spot = U256::from(self.spot_units) << 112_usize;
        let mut history: Vec<_> = (0..=30_u64)
            .map(|i| Sample {
                block: i,
                hash: B256::ZERO,
                timestamp: now - 1800 + i * 60,
                cumulative: twap * U256::from(i * 60),
                spot: twap,
            })
            .collect();
        history.last_mut().unwrap().spot = spot;
        let current = history.last().unwrap();
        let ratio = average(
            &history,
            current,
            now,
            &topup_core::price::TwapConfig::default(),
        )?
        .0;
        let eth = ScaledPrice::new(100_000_000, 8).unwrap();
        Ok(PriceQuote {
            valuation: Observation {
                source: SourceId::new("uniswap_v2_twap"),
                price: valuation_price(ratio, spot, eth)?,
                observed_at: UnixSeconds::new(now),
            },
            agreement_price: usd_price(spot, eth)?,
            spread_bps: None,
            evidence: json!({"twap_usd_scaled":usd_price(ratio, eth)?.value().to_string()}),
            reuse_until: None,
        })
    }
}
#[tokio::test]
async fn conservative_twap_valuation_checks_current_markets_and_pauses_fast_moves() {
    let mut route = route();
    route.pricing.max_deviation_bps = topup_core::money::Bps::new(100).unwrap();
    // Units are hundredths of the baseline: TWAP=10000, spot=9800 means a 2% drop.
    for (scenario, spot, kraken, expected, refusal) in [
        ("drop", 9800, 9800, 9800, None),
        ("pump", 10200, 10000, 10000, Some("divergent")),
        ("normal_rise", 10200, 10200, 10000, None),
        ("normal_drop", 9800, 9850, 9800, None),
        ("drop_boundary", 9700, 9700, 9700, None),
        ("rise_boundary", 10300, 10300, 10000, None),
        ("fast_drop", 9699, 9699, 9699, Some("twap_spot_divergence")),
        (
            "fast_rise",
            10301,
            10301,
            10000,
            Some("twap_spot_divergence"),
        ),
    ] {
        let source = Arc::new(TwapFixture { spot_units: spot });
        if scenario == "pump" {
            assert_eq!(
                source.quote().await.unwrap().valuation.price.value(),
                expected * 100_000_000
            );
        }
        let mut r = runtime();
        r.primary[0] = Entry {
            source: Arc::new(SharedSource::new(
                source,
                Duration::ZERO,
                "uniswap_v2_twap",
                "uniswap-v2-onchain",
            )),
            company: "uniswap-v2-onchain",
            ..entry("uniswap_v2_twap", 0, 0, None)
        };
        r.check = vec![entry("kraken", kraken * 100_000_000, 0, None)];
        r.check[0].usdt_quoted = false;
        let result = r.fetch(&route, test_deadline()).await;
        if let Some(code) = refusal {
            assert_eq!(result.err().unwrap().code, code, "{scenario}");
        } else {
            let quote = result.ok().unwrap();
            assert_eq!(quote.price.value(), expected * 100_000_000, "{scenario}");
            let primary = quote.evidence["observations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["role"] == "primary")
                .unwrap();
            assert_eq!(
                primary["agreement_price_scaled"],
                (spot * 100_000_000).to_string()
            );
        }
    }
}
#[tokio::test]
async fn twap_uses_sample_age_and_safety_refusals_cannot_fail_over() {
    let mut r = runtime();
    let mut twap = entry("uniswap_v2_twap", 10_000_000, 120, None);
    twap.company = "uniswap-v2-onchain";
    twap.max_age_s = Some(180);
    r.primary = vec![twap];
    r.check = vec![entry("kraken", 10_000_000, 0, None)];
    r.check[0].usdt_quoted = false;
    assert!(
        r.fetch(&route(), test_deadline()).await.is_ok(),
        "TWAP sample age is distinct from the 90-second ticker age"
    );
    for code in [
        "twap_history",
        "twap_liquidity",
        "twap_stale_sample",
        "twap_spot_divergence",
        "twap_sample_jump",
        "twap_storage",
        "twap_reorg",
    ] {
        r.primary[0] = entry(
            "uniswap-v2-onchain",
            10_000_000,
            0,
            Some(PriceError::Feed {
                class: code,
                evidence: json!({"window_s":1800}),
            }),
        );
        r.primary.push(entry("fallback", 10_000_000, 0, None));
        let failure = r.fetch(&route(), test_deadline()).await.err().unwrap();
        assert_eq!(failure.code, code);
        assert!(
            failure.evidence["observations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["source"] == "uniswap_v2_twap" && o["company"] == "uniswap-v2-onchain")
        );
        r.primary.pop();
    }
}
#[tokio::test]
async fn each_source_outage_stale_and_malformed_halts_volatile() {
    for role in ["primary", "check", "fx"] {
        for fault in [
            Some(PriceError::HttpStatus(503)),
            Some(PriceError::MalformedResponse("body")),
            Some(PriceError::Stale),
            None,
        ] {
            let mut r = runtime();
            let broken = entry(role, 10_000_000, 1000, fault);
            match role {
                "primary" => r.primary = vec![broken],
                "check" => r.check = vec![broken],
                _ => r.fx = vec![broken],
            }
            assert!(r.fetch(&route(), test_deadline()).await.is_err(), "{role}");
        }
    }
    assert!(runtime().fetch(&route(), test_deadline()).await.is_ok());
}
#[tokio::test]
async fn failover_only_on_unavailability_not_disagreement_or_depeg() {
    let mut r = runtime();
    r.primary.insert(
        0,
        entry("offline", 10_000_000, 0, Some(PriceError::HttpStatus(503))),
    );
    assert!(r.fetch(&route(), test_deadline()).await.is_ok());
    r.primary[0] = entry("offline", 10_000_000, 0, Some(PriceError::Disagreement));
    assert_eq!(
        r.fetch(&route(), test_deadline()).await.err().unwrap().code,
        "divergent"
    );
    r.primary[0] = entry("offline", 20_000_000, 0, None);
    assert_eq!(
        r.fetch(&route(), test_deadline()).await.err().unwrap().code,
        "divergent"
    );
    r.fx.insert(0, entry("depeg", 90_000_000, 0, None));
    assert_eq!(
        r.fetch(&route(), test_deadline()).await.err().unwrap().code,
        "fx_depeg"
    );
}
#[tokio::test]
async fn usd_check_is_not_multiplied_by_usdt_fx() {
    let mut r = runtime();
    r.check[0].usdt_quoted = false;
    r.fx[0] = entry("chainlink", 100_500_000, 0, None);
    let mut route = route();
    route.pricing.max_deviation_bps = topup_core::money::Bps::new(0).unwrap();
    assert!(r.fetch(&route, test_deadline()).await.is_ok());
    r.check[0].usdt_quoted = true;
    assert_eq!(
        r.fetch(&route, test_deadline()).await.err().unwrap().code,
        "divergent"
    );
    r.check[0].usdt_quoted = false;
    r.fx[0] = entry("chainlink", 90_000_000, 0, None);
    assert_eq!(
        r.fetch(&route, test_deadline()).await.err().unwrap().code,
        "fx_depeg"
    );
}
#[tokio::test]
async fn stablecoin_any_fresh_depeg_overrides_all_healthy_sources() {
    let mut route = route();
    route.pricing.mode = PricingMode::Stablecoin;
    for id in ["chainlink", "kraken"] {
        let mut r = runtime();
        r.sources = vec![
            entry("healthy", 100_000_000, 0, None),
            entry(id, 98_000_000, 0, None),
        ];
        assert_eq!(
            r.fetch(&route, test_deadline()).await.err().unwrap().code,
            "depeg"
        );
        r.sources[1] = entry(id, 98_000_000, 1000, None);
        assert_eq!(
            r.fetch(&route, test_deadline())
                .await
                .ok()
                .unwrap()
                .price
                .value(),
            100_000_000
        );
        r.sources[0] = entry("healthy", 100_000_000, 1000, None);
        assert!(r.fetch(&route, test_deadline()).await.is_err());
    }
}
#[tokio::test]
async fn heartbeat_fresh_chainlink_is_not_subject_to_exchange_age() {
    let mut r = runtime();
    let mut route = route();
    route.pricing.mode = PricingMode::Stablecoin;
    let mut cl = entry("chainlink", 100_000_000, 3600, None);
    cl.max_age_s = Some(82860);
    r.sources = vec![cl];
    assert!(r.fetch(&route, test_deadline()).await.is_ok());
}
#[tokio::test]
async fn another_stablecoin_cannot_authorize_credit_for_a_missing_asset_price() {
    let mut route = route();
    route.pricing.mode = PricingMode::Stablecoin;
    route.asset.symbol = "usdc".into();
    let mut r = runtime();
    let mut usdc = entry("kraken", 100_000_000, 1000, None);
    usdc.asset = Some("usdc".into());
    let mut usdt = entry("chainlink", 100_000_000, 0, None);
    usdt.asset = Some("usdt".into());
    r.sources = vec![usdc, usdt];
    assert!(r.fetch(&route, test_deadline()).await.is_err());
}
struct CountingSource {
    calls: std::sync::atomic::AtomicUsize,
    fail: std::sync::atomic::AtomicBool,
    delay: Duration,
    reuse_until: Option<UnixSeconds>,
    observed_at: UnixSeconds,
    price: u64,
}
impl CountingSource {
    fn new(delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
            fail: std::sync::atomic::AtomicBool::new(false),
            delay,
            reuse_until: None,
            observed_at: validation_time().unwrap(),
            price: 100_000_000,
        })
    }
    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}
#[async_trait]
impl PriceSource for CountingSource {
    async fn observe(&self) -> Result<Observation, PriceError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(PriceError::Timeout);
        }
        Ok(Observation {
            source: SourceId::new("counted"),
            price: ScaledPrice::new(self.price, 8).unwrap(),
            observed_at: self.observed_at,
        })
    }
    async fn quote(&self) -> Result<PriceQuote, PriceError> {
        let valuation = self.observe().await?;
        Ok(PriceQuote {
            agreement_price: valuation.price,
            spread_bps: None,
            valuation,
            evidence: Value::Null,
            reuse_until: self.reuse_until,
        })
    }
}
fn shared(inner: Arc<dyn PriceSource>) -> SharedSource {
    SharedSource::new(inner, SOURCE_REUSE, "counted", "counted")
}
#[tokio::test(start_paused = true)]
async fn fetch_fresh_does_not_reuse_a_warmed_quote() {
    let inner = Arc::new(CountingSource {
        price: 10_000_000,
        ..Arc::try_unwrap(CountingSource::new(Duration::from_millis(1)))
            .ok()
            .unwrap()
    });
    let mut runtime = runtime();
    runtime.primary[0].source = Arc::new(shared(inner.clone()));
    runtime.fetch(&route(), test_deadline()).await.unwrap();
    assert_eq!(inner.calls(), 1);
    tokio::time::advance(Duration::from_millis(1)).await;
    let quote = runtime
        .fetch_fresh(&route(), test_deadline())
        .await
        .unwrap();
    assert_eq!(
        inner.calls(),
        2,
        "fresh valuation must bypass the quote TTL"
    );
    assert!(
        quote.evidence["observations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o.get("cached").is_none())
    );
}
#[tokio::test(start_paused = true)]
async fn shared_source_coalesces_concurrent_quotes() {
    let inner = CountingSource::new(Duration::from_millis(10));
    let source = shared(inner.clone());
    let results =
        futures_util::future::join_all((0..10).map(|_| source.quote_shared_fresh(test_deadline())))
            .await;
    assert_eq!(inner.calls(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| r.as_ref().unwrap().1.is_none())
            .count(),
        1
    );
    assert!(results.iter().all(Result::is_ok));
}
#[tokio::test(start_paused = true)]
async fn concurrent_waiters_share_errors_but_the_next_call_refetches() {
    let inner = CountingSource::new(Duration::from_millis(10));
    inner.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let source = shared(inner.clone());
    let results =
        futures_util::future::join_all((0..10).map(|_| source.quote_shared(test_deadline()))).await;
    assert!(
        results
            .iter()
            .all(|r| matches!(r, Err(PriceError::Timeout)))
    );
    assert_eq!(inner.calls(), 1);
    assert!(source.coalesced.state.lock().unwrap().cached.is_none());
    inner.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        source
            .quote_shared(test_deadline())
            .await
            .unwrap()
            .1
            .is_none()
    );
    assert_eq!(inner.calls(), 2);
}
#[tokio::test(start_paused = true)]
async fn waiters_arriving_during_a_fetch_share_its_failure_without_serial_retries() {
    let inner = CountingSource::new(SOURCE_TIMEOUT);
    inner.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let source = shared(inner.clone());
    let started = tokio::time::Instant::now();
    let results = futures_util::future::join_all((0..10).map(|i| {
        let source = &source;
        async move {
            tokio::time::sleep(Duration::from_secs(i)).await;
            source.quote_shared(test_deadline()).await
        }
    }))
    .await;
    assert!(
        results
            .iter()
            .all(|r| matches!(r, Err(PriceError::Timeout)))
    );
    assert_eq!(inner.calls(), 1);
    assert_eq!(started.elapsed(), SOURCE_TIMEOUT);
    assert!(source.coalesced.state.lock().unwrap().cached.is_none());
    inner.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        source
            .quote_shared(test_deadline())
            .await
            .unwrap()
            .1
            .is_none()
    );
    assert_eq!(inner.calls(), 2);
}
#[tokio::test(start_paused = true)]
async fn dropping_the_first_awaiter_does_not_cancel_other_waiters() {
    let inner = CountingSource::new(Duration::from_secs(20));
    let source = shared(inner.clone());
    let first = tokio::time::timeout(
        Duration::from_secs(15),
        source.quote_shared(test_deadline()),
    );
    let other = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        source.quote_shared(test_deadline()).await
    };
    let (first, other) = tokio::join!(first, other);
    assert!(first.is_err());
    assert!(other.unwrap().1.is_some());
    assert_eq!(inner.calls(), 1);
    assert!(source.coalesced.state.lock().unwrap().in_flight.is_none());
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_cancellation_removes_the_last_in_flight_generation() {
    struct Gate {
        calls: std::sync::atomic::AtomicUsize,
        entered: Arc<tokio::sync::Barrier>,
        release: tokio::sync::Notify,
    }
    #[async_trait]
    impl PriceSource for Gate {
        async fn observe(&self) -> Result<Observation, PriceError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.entered.wait().await;
            self.release.notified().await;
            Ok(Observation {
                source: SourceId::new("gate"),
                price: ScaledPrice::new(10_000_000, 8).unwrap(),
                observed_at: validation_time().unwrap(),
            })
        }
    }
    let inner = Arc::new(Gate {
        calls: std::sync::atomic::AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Barrier::new(2)),
        release: tokio::sync::Notify::new(),
    });
    let source = Arc::new(shared(inner.clone()));
    let first = {
        let source = source.clone();
        tokio::spawn(async move { source.quote_shared(test_deadline()).await })
    };
    inner.entered.wait().await;
    let mut second = Box::pin({
        let source = source.clone();
        async move { source.quote_shared(test_deadline()).await }
    });
    assert!(futures_util::poll!(second.as_mut()).is_pending());
    assert_eq!(source.coalesced.state.lock().unwrap().waiters, 2);
    let second = tokio::spawn(second);
    first.abort();
    second.abort();
    let _ = first.await;
    let _ = second.await;
    assert!(source.coalesced.state.lock().unwrap().in_flight.is_none());
    assert_eq!(inner.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}
#[tokio::test(start_paused = true)]
async fn shared_source_reuses_within_ttl_and_refetches_after() {
    let inner = CountingSource::new(Duration::from_millis(1));
    let source = shared(inner.clone());
    assert!(
        source
            .quote_shared(test_deadline())
            .await
            .unwrap()
            .1
            .is_none()
    );
    tokio::time::advance(Duration::from_secs(12)).await;
    assert_eq!(
        source.quote_shared(test_deadline()).await.unwrap().1,
        Some(12_000)
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(
        source
            .quote_shared(test_deadline())
            .await
            .unwrap()
            .1
            .is_none()
    );
    assert_eq!(inner.calls(), 2);
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(
        source
            .quote_shared_fresh(test_deadline())
            .await
            .unwrap()
            .1
            .is_none()
    );
    assert_eq!(
        inner.calls(),
        3,
        "confirm cannot reuse a completed quote fetch"
    );
}
#[tokio::test(start_paused = true)]
async fn shared_source_never_caches_errors() {
    let inner = CountingSource::new(Duration::from_millis(1));
    let source = shared(inner.clone());
    source.quote_shared(test_deadline()).await.unwrap();
    tokio::time::advance(Duration::from_secs(13)).await;
    inner.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(source.quote_shared(test_deadline()).await.is_err());
    assert!(source.coalesced.state.lock().unwrap().cached.is_none());
    assert!(source.quote_shared(test_deadline()).await.is_err());
    inner.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        source
            .quote_shared(test_deadline())
            .await
            .unwrap()
            .1
            .is_none()
    );
    assert_eq!(inner.calls(), 4);
}
#[tokio::test(start_paused = true)]
async fn shared_source_respects_reuse_until() {
    GOLDEN_NOW
        .scope(1000, async {
            let inner = Arc::new(CountingSource {
                reuse_until: Some(UnixSeconds::new(1001)),
                ..Arc::try_unwrap(CountingSource::new(Duration::from_millis(1)))
                    .ok()
                    .unwrap()
            });
            let source = shared(inner.clone());
            source.quote_shared(test_deadline()).await.unwrap();
            tokio::time::advance(Duration::from_millis(1)).await;
            GOLDEN_NOW
                .scope(1001, async {
                    assert!(
                        source
                            .quote_shared(test_deadline())
                            .await
                            .unwrap()
                            .1
                            .is_some()
                    );
                })
                .await;
            GOLDEN_NOW
                .scope(1002, async {
                    assert!(
                        source
                            .quote_shared(test_deadline())
                            .await
                            .unwrap()
                            .1
                            .is_none()
                    );
                })
                .await;
            assert_eq!(inner.calls(), 2);
        })
        .await;
}
#[tokio::test(start_paused = true)]
async fn coalesced_result_rechecks_reuse_until_before_returning() {
    GOLDEN_NOW
        .scope(1000, async {
            struct Gate {
                calls: std::sync::atomic::AtomicUsize,
                started: tokio::sync::Notify,
            }
            #[async_trait]
            impl PriceSource for Gate {
                async fn observe(&self) -> Result<Observation, PriceError> {
                    self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    self.started.notify_one();
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    Ok(Observation {
                        source: SourceId::new("gate"),
                        price: ScaledPrice::new(10_000_000, 8).unwrap(),
                        observed_at: validation_time().unwrap(),
                    })
                }
                async fn quote(&self) -> Result<PriceQuote, PriceError> {
                    Ok(PriceQuote {
                        agreement_price: ScaledPrice::new(10_000_000, 8).unwrap(),
                        spread_bps: None,
                        valuation: self.observe().await?,
                        evidence: Value::Null,
                        reuse_until: Some(UnixSeconds::new(1000)),
                    })
                }
            }
            let inner = Arc::new(Gate {
                calls: std::sync::atomic::AtomicUsize::new(0),
                started: tokio::sync::Notify::new(),
            });
            let source = shared(inner.clone());
            let leader = source.quote_shared(test_deadline());
            let waiter = async {
                inner.started.notified().await;
                GOLDEN_NOW
                    .scope(1001, async {
                        tokio::time::advance(Duration::from_secs(1)).await;
                        source.quote_shared(test_deadline()).await
                    })
                    .await
            };
            let (leader, waiter) = tokio::join!(leader, waiter);
            assert!(leader.is_ok() && waiter.is_ok());
            assert_eq!(inner.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
            assert!(waiter.unwrap().1.is_none());
        })
        .await;
}
#[tokio::test(start_paused = true)]
async fn cache_hit_marks_observation_age_and_rechecks_route_freshness() {
    GOLDEN_NOW
        .scope(1000, async {
            let inner = CountingSource::new(Duration::from_millis(1));
            let mut entry = entry("counted", 100_000_000, 0, None);
            entry.source = Arc::new(shared(inner.clone()));
            entry.max_age_s = Some(1);
            let mut audit = Audit::default();
            observe(
                &entry,
                &route(),
                "primary",
                &mut audit,
                Reuse::Ttl,
                test_deadline(),
            )
            .await
            .unwrap();
            assert!(audit.observations[0].get("cached").is_none());
            tokio::time::advance(Duration::from_millis(500)).await;
            observe(
                &entry,
                &route(),
                "primary",
                &mut audit,
                Reuse::Ttl,
                test_deadline(),
            )
            .await
            .unwrap();
            assert_eq!(audit.observations[1]["cached"], json!({"age_ms":500}));
            GOLDEN_NOW
                .scope(1002, async {
                    assert!(
                        observe(
                            &entry,
                            &route(),
                            "primary",
                            &mut audit,
                            Reuse::Ttl,
                            test_deadline()
                        )
                        .await
                        .unwrap()
                        .is_none()
                    );
                    assert_eq!(audit.observations[2]["error"], "stale");
                    assert_eq!(audit.observations[2]["cached"], json!({"age_ms": 500}));
                })
                .await;
            assert_eq!(inner.calls(), 1);
        })
        .await;
}
#[tokio::test(start_paused = true)]
async fn cancelled_leader_releases_source_for_next_fetch() {
    let inner = CountingSource::new(Duration::from_secs(20));
    let source = shared(inner.clone());
    assert!(
        tokio::time::timeout(
            Duration::from_secs(15),
            source.quote_shared(test_deadline())
        )
        .await
        .is_err()
    );
    assert!(
        source
            .quote_shared_fresh(test_deadline())
            .await
            .unwrap()
            .1
            .is_none()
    );
    assert_eq!(inner.calls(), 2);
}
#[tokio::test(start_paused = true)]
async fn observe_timeout_excludes_waiting_for_the_source_lock() {
    struct SlowLeader(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl PriceSource for SlowLeader {
        async fn observe(&self) -> Result<Observation, PriceError> {
            let call = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(Duration::from_secs(if call == 0 { 31 } else { 5 })).await;
            Ok(Observation {
                source: SourceId::new("slow"),
                price: ScaledPrice::new(10_000_000, 8).unwrap(),
                observed_at: validation_time().unwrap(),
            })
        }
    }
    let inner = Arc::new(SlowLeader(std::sync::atomic::AtomicUsize::new(0)));
    let mut entry = entry("slow", 10_000_000, 0, None);
    entry.source = Arc::new(shared(inner.clone()));
    let started = tokio::time::Instant::now();
    let mut leader_audit = Audit::default();
    let mut waiter_audit = Audit::default();
    let route = route();
    let leader = observe(
        &entry,
        &route,
        "primary",
        &mut leader_audit,
        Reuse::Fresh,
        test_deadline(),
    );
    let waiter = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(
            observe(
                &entry,
                &route,
                "primary",
                &mut waiter_audit,
                Reuse::Fresh,
                test_deadline()
            )
            .await
            .unwrap()
            .is_none()
        );
        // All current waiters receive the timeout; this independent call starts a retry.
        observe(
            &entry,
            &route,
            "primary",
            &mut waiter_audit,
            Reuse::Fresh,
            test_deadline(),
        )
        .await
    };
    let (leader, waiter) = tokio::join!(leader, waiter);
    assert!(leader.unwrap().is_none());
    assert_eq!(leader_audit.observations[0]["error"], "timeout");
    assert!(waiter.unwrap().is_some());
    assert_eq!(inner.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(started.elapsed(), Duration::from_secs(35));
}
fn pha_routes() -> [RouteFile; 2] {
    let mut a = route();
    a.chain.rpc_providers = vec!["a".into(), "b".into()];
    a.pricing.primary = vec![Source::UniswapV2Twap {
        observation_chain_id: None,
        twap: topup_core::price::TwapConfig::default(),
    }];
    a.pricing.check = vec![Source::Kraken {
        symbol: "PHAUSD".into(),
        company: "kraken".into(),
    }];
    a.pricing.fx = vec![Source::Chainlink {
        feed: "USDT_USD".into(),
        chain_id: 1,

        observation_chain_id: None,
    }];
    let mut b = a.clone();
    b.route = "phala-cloud-sepolia-pha-usd".into();
    b.chain.chain_id = 11155111;
    b.livemode = false;
    if let Source::UniswapV2Twap {
        observation_chain_id,
        ..
    } = &mut b.pricing.primary[0]
    {
        *observation_chain_id = Some(b.chain.chain_id);
    }
    if let Source::Chainlink {
        observation_chain_id,
        ..
    } = &mut b.pricing.fx[0]
    {
        *observation_chain_id = Some(b.chain.chain_id);
    }
    [a, b]
}
#[tokio::test]
async fn routes_share_one_source_per_adapter_identity() {
    let [a, b] = pha_routes();
    let now = validation_time().unwrap().value();
    let ra =
        topup_adapters::pricing::test_rpc::chainlink("a", 100_000_000, 20, 20, now, false).await;
    let rb =
        topup_adapters::pricing::test_rpc::chainlink("b", 100_000_000, 20, 20, now, false).await;
    let routes = RouteSet::with_rpc(
        vec![a.clone(), b.clone()],
        BTreeMap::from([(
            1,
            crate::chain_rpc::ChainRpc {
                max_issued_addresses: 1000,
                read: ra.client.clone(),
                verify: rb.client.clone(),
            },
        )]),
    )
    .unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/shared-pricing")
        .unwrap();
    let runtimes = PricingRuntime::build_all(&routes, pool).unwrap();
    let a = &runtimes[&(a.route.clone(), a.version)];
    let b = &runtimes[&(b.route.clone(), b.version)];
    for (a, b) in [
        (&a.primary[0], &b.primary[0]),
        (&a.check[0], &b.check[0]),
        (&a.fx[0], &b.fx[0]),
    ] {
        assert!(Arc::ptr_eq(&a.source, &b.source));
    }
    assert_ne!(a.primary[0].descriptor, b.primary[0].descriptor);
}
#[tokio::test(start_paused = true)]
async fn sampler_fetches_pair_once_per_interval_across_routes() {
    let inner = CountingSource::new(Duration::from_millis(1));
    let source = Arc::new(shared(inner.clone()));
    let make_runtime = || {
        let mut r = runtime();
        r.primary[0].source = source.clone();
        r.primary[0].company = "uniswap-v2-onchain";
        r
    };
    let a = make_runtime();
    let b = make_runtime();
    let routes = pha_routes();
    for expected in 1..=3 {
        let arrived = tokio::time::Instant::now();
        a.sample_twaps(&routes[0], arrived).await;
        b.sample_twaps(&routes[1], arrived).await;
        assert_eq!(inner.calls(), expected);
        tokio::time::advance(Duration::from_secs(60)).await;
    }
}
#[tokio::test(start_paused = true)]
async fn service_sampler_uses_environment_defaults_and_configured_intervals() {
    for (environment, configured, interval) in [
        ("staging", None, 300),
        ("testnet", None, 60),
        ("production", None, 60),
        ("staging", Some(60), 60),
        ("testnet", Some(300), 300),
        ("production", Some(120), 120),
    ] {
        let inner = CountingSource::new(Duration::ZERO);
        let mut runtime = runtime();
        runtime.primary[0].source = Arc::new(shared(inner.clone()));
        runtime.primary[0].company = "uniswap-v2-onchain";
        let route = route();
        let mut routes = RouteSet::new(vec![route.clone()])
            .unwrap()
            .with_environment(environment.into());
        if let Some(configured) = configured {
            routes = routes.with_twap_sample_interval_s(configured).unwrap();
        }
        let provider = crate::locks::ConfiguredQuoteProvider::from_runtimes(Arc::new(
            BTreeMap::from([((route.route, route.version), Arc::new(runtime))]),
        ));
        let cancellation = tokio_util::sync::CancellationToken::new();
        let stop = cancellation.clone();
        let task = tokio::spawn(async move { provider.sample_twaps(&routes, stop).await });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(inner.calls(), 1);
        tokio::time::advance(Duration::from_secs(interval - 1)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            inner.calls(),
            1,
            "{environment} sampled before its interval"
        );
        tokio::time::advance(Duration::from_secs(1)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(inner.calls(), 2, "{environment} skipped the next sample");
        cancellation.cancel();
        task.await.unwrap();
    }
}

#[test]
fn sampler_reports_precise_refusals_without_new_alert_dimensions() {
    use sentry::test::with_captured_events_options;

    let executor = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    for role in ["primary", "check"] {
        for (error, code) in [
            (
                Some(PriceError::Feed {
                    class: "twap_liquidity",
                    evidence: json!({"detail":"untrusted-provider-detail"}),
                }),
                "twap_liquidity",
            ),
            (
                Some(PriceError::Feed {
                    class: "twap_sample_jump",
                    evidence: Value::Null,
                }),
                "twap_sample_jump",
            ),
            (
                Some(PriceError::Feed {
                    class: "twap_storage",
                    evidence: Value::Null,
                }),
                "twap_storage",
            ),
            (Some(PriceError::RpcUnavailable), "outage"),
            (Some(PriceError::Disagreement), "divergent"),
            (None, "timeout"),
        ] {
            let mut runtime = runtime();
            let mut source = entry("uniswap-v2-onchain", 10_000_000, 0, error.clone());
            if error.is_none() {
                source.source = Arc::new(shared(CountingSource::new(Duration::from_secs(31))));
            }
            match role {
                "primary" => runtime.primary = vec![source],
                _ => runtime.check = vec![source],
            }
            let mut route = route();
            route.route = format!("sampler-{role}-{code}");
            let events = with_captured_events_options(
                || {
                    tracing::subscriber::with_default(
                        crate::observability::log_subscriber(std::io::sink),
                        || {
                            executor.block_on(async {
                                tokio::time::pause();
                                for _ in 0..2 {
                                    runtime
                                        .sample_twaps(&route, tokio::time::Instant::now())
                                        .await;
                                    tokio::time::advance(Duration::from_secs(60)).await;
                                }
                                tokio::time::resume();
                            });
                        },
                    );
                },
                sentry::ClientOptions::default(),
            );
            assert_eq!(events.len(), 2, "{role}: {code}");
            for event in events {
                assert_eq!(event.tags.len(), 4);
                assert_eq!(event.tags["alert"], "price-outage");
                assert_eq!(event.tags["route"], route.route);
                assert_eq!(event.tags["asset"], route.asset.symbol);
                assert_eq!(event.tags["check"], code);
                assert!(
                    !serde_json::to_string(&event)
                        .unwrap()
                        .contains("untrusted-provider-detail")
                );
            }
            let refusals = price_metrics::collect().unwrap();
            let refusals = refusals
                .iter()
                .find(|family| family.name() == "price_source_refusals_total")
                .unwrap();
            assert!(
                refusals.get_metric().iter().any(|metric| {
                    [
                        ("route", route.route.as_str()),
                        ("asset", route.asset.symbol.as_str()),
                        ("role", role),
                        ("source", "uniswap_v2_twap"),
                        ("company", "uniswap-v2-onchain"),
                        ("code", code),
                    ]
                    .into_iter()
                    .all(|(name, value)| {
                        metric
                            .get_label()
                            .iter()
                            .any(|label| label.name() == name && label.value() == value)
                    }) && metric.get_counter().get_value() == 2.0
                }),
                "missing sampler refusal metric for {role}: {code}"
            );
        }
    }
}

#[tokio::test(start_paused = true)]
async fn sampler_does_not_reuse_a_quote_completed_before_the_tick() {
    struct SampledSource {
        last_recorded: tokio::sync::Mutex<tokio::time::Instant>,
        calls: std::sync::atomic::AtomicUsize,
        records: std::sync::atomic::AtomicUsize,
    }
    #[async_trait]
    impl PriceSource for SampledSource {
        async fn observe(&self) -> Result<Observation, PriceError> {
            use std::sync::atomic::Ordering;
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut recorded = self.last_recorded.lock().await;
            if recorded.elapsed() >= Duration::from_secs(60) {
                *recorded = tokio::time::Instant::now();
                self.records.fetch_add(1, Ordering::SeqCst);
            }
            Ok(Observation {
                source: SourceId::new("sampled"),
                price: ScaledPrice::new(10_000_000, 8).unwrap(),
                observed_at: validation_time().unwrap(),
            })
        }
    }
    let inner = Arc::new(SampledSource {
        last_recorded: tokio::sync::Mutex::new(tokio::time::Instant::now()),
        calls: std::sync::atomic::AtomicUsize::new(0),
        records: std::sync::atomic::AtomicUsize::new(0),
    });
    let mut runtime = runtime();
    runtime.primary[0].source = Arc::new(shared(inner.clone()));
    runtime.primary[0].company = "uniswap-v2-onchain";
    tokio::time::advance(Duration::from_secs(59)).await;
    runtime.fetch(&route(), test_deadline()).await.unwrap();
    assert_eq!(inner.records.load(std::sync::atomic::Ordering::SeqCst), 0);
    tokio::time::advance(Duration::from_secs(1)).await;
    runtime
        .sample_twaps(&route(), tokio::time::Instant::now())
        .await;
    assert_eq!(inner.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(inner.records.load(std::sync::atomic::Ordering::SeqCst), 1);
}
#[tokio::test(start_paused = true)]
async fn quote_pricing_budget_maps_to_pricing_unavailable() {
    struct Stalled;
    #[async_trait]
    impl crate::locks::QuoteProvider for Stalled {
        async fn quote(
            &self,
            _: &RouteFile,
            _deadline: tokio::time::Instant,
        ) -> Result<ValidatedQuote, Value> {
            std::future::pending().await
        }
    }
    let provider: Arc<dyn crate::locks::QuoteProvider> = Arc::new(Stalled);
    let started = tokio::time::Instant::now();
    assert!(matches!(
        crate::locks::quote_with_budget(&provider, &route(), test_deadline()).await,
        Err(crate::locks::RateLockError::PricingUnavailable)
    ));
    assert_eq!(started.elapsed(), Duration::from_secs(15));
}

#[tokio::test(start_paused = true)]
async fn quote_deadline_caps_the_underlying_source_fetch() {
    struct DroppedAt(Arc<Mutex<Option<tokio::time::Instant>>>);
    impl Drop for DroppedAt {
        fn drop(&mut self) {
            *self.0.lock().unwrap() = Some(tokio::time::Instant::now());
        }
    }
    struct SlowSource(Arc<Mutex<Option<tokio::time::Instant>>>);
    #[async_trait]
    impl PriceSource for SlowSource {
        async fn observe(&self) -> Result<Observation, PriceError> {
            let _dropped = DroppedAt(self.0.clone());
            tokio::time::sleep(Duration::from_secs(20)).await;
            Ok(Observation {
                source: SourceId::new("slow"),
                price: ScaledPrice::new(10_000_000, 8).unwrap(),
                observed_at: validation_time().unwrap(),
            })
        }
    }
    struct Quote {
        runtime: Arc<PricingRuntime>,
        deadline: Arc<Mutex<Option<tokio::time::Instant>>>,
    }
    #[async_trait]
    impl crate::locks::QuoteProvider for Quote {
        async fn quote(
            &self,
            route: &RouteFile,
            deadline: tokio::time::Instant,
        ) -> Result<ValidatedQuote, Value> {
            *self.deadline.lock().unwrap() = Some(deadline);
            self.runtime
                .fetch(route, deadline)
                .await
                .map_err(Value::from)
        }
    }
    let dropped = Arc::new(Mutex::new(None));
    let passed = Arc::new(Mutex::new(None));
    let mut runtime = runtime();
    runtime.primary[0].source = Arc::new(shared(Arc::new(SlowSource(dropped.clone()))));
    let runtime = Arc::new(runtime);
    let provider: Arc<dyn crate::locks::QuoteProvider> = Arc::new(Quote {
        runtime: runtime.clone(),
        deadline: passed.clone(),
    });
    let started = tokio::time::Instant::now();
    assert!(matches!(
        crate::locks::quote_with_budget(
            &provider,
            &route(),
            tokio::time::Instant::now() + crate::locks::QUOTE_PRICING_BUDGET
        )
        .await,
        Err(crate::locks::RateLockError::PricingUnavailable)
    ));
    let deadline = started + crate::locks::QUOTE_PRICING_BUDGET;
    assert_eq!(*passed.lock().unwrap(), Some(deadline));
    assert_eq!(*dropped.lock().unwrap(), Some(deadline));
    assert_eq!(started.elapsed(), crate::locks::QUOTE_PRICING_BUDGET);
    assert!(
        runtime.primary[0]
            .source
            .coalesced
            .state
            .lock()
            .unwrap()
            .in_flight
            .is_none()
    );
}
#[tokio::test(start_paused = true)]
async fn source_timeout_at_caps_inner_fetch_without_waiter_timeout() {
    struct DropAt(Arc<Mutex<Option<tokio::time::Instant>>>);
    impl Drop for DropAt {
        fn drop(&mut self) {
            *self.0.lock().unwrap() = Some(tokio::time::Instant::now());
        }
    }
    struct Slow {
        dropped: Arc<Mutex<Option<tokio::time::Instant>>>,
    }
    #[async_trait]
    impl PriceSource for Slow {
        async fn observe(&self) -> Result<Observation, PriceError> {
            let _drop_at = DropAt(self.dropped.clone());
            tokio::time::sleep(Duration::from_secs(30)).await;
            Err(PriceError::Timeout)
        }
    }
    let dropped = Arc::new(Mutex::new(None));
    let inner: Arc<dyn PriceSource> = Arc::new(Slow {
        dropped: dropped.clone(),
    });
    let source = Coalesced::new("slow", "slow");
    let fetch_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let waiter_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let result = source
        .get(
            Duration::ZERO,
            tokio::time::Instant::now(),
            waiter_deadline,
            |_| true,
            || {
                let inner = inner.clone();
                async move {
                    tokio::time::timeout_at(fetch_deadline, inner.quote())
                        .await
                        .map_err(|_| PriceError::Timeout)?
                }
                .boxed()
            },
        )
        .await;
    assert!(matches!(result, Err(PriceError::Timeout)));
    assert_eq!(*dropped.lock().unwrap(), Some(fetch_deadline));
}
struct CountingStore {
    history: tokio::sync::Mutex<Vec<topup_adapters::pricing::uniswap_v2::Sample>>,
    records: std::sync::atomic::AtomicUsize,
}
#[async_trait]
impl topup_adapters::pricing::uniswap_v2::ObservationStore for CountingStore {
    async fn history(
        &self,
        _: &topup_core::price::TwapConfig,
    ) -> Result<Vec<topup_adapters::pricing::uniswap_v2::Sample>, PriceError> {
        Ok(self.history.lock().await.clone())
    }
    async fn latest(
        &self,
        _: &topup_core::price::TwapConfig,
    ) -> Result<Option<topup_adapters::pricing::uniswap_v2::Sample>, PriceError> {
        Ok(self.history.lock().await.last().cloned())
    }
    async fn record(
        &self,
        sample: &topup_adapters::pricing::uniswap_v2::Sample,
        _: &topup_core::price::TwapConfig,
    ) -> Result<Vec<topup_adapters::pricing::uniswap_v2::Sample>, PriceError> {
        self.records
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut history = self.history.lock().await;
        if history
            .last()
            .is_none_or(|previous| previous.timestamp < sample.timestamp)
        {
            history.push(sample.clone());
        }
        Ok(history.clone())
    }
}
#[tokio::test]
async fn concurrent_pha_quotes_send_only_one_cold_fetch_and_cached_quote_sends_zero() {
    use alloy_primitives::{B256, U256};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use topup_adapters::pricing::uniswap_v2::{PHA, PairState, Sample, WETH, counterfactual};
    let now = validation_time().unwrap().value();
    let hash = B256::repeat_byte(1);
    let mut state = PairState {
        token0: PHA,
        token1: WETH,
        reserve0: U256::from(100_000_000_000_000_000_000_000_u128),
        reserve1: U256::from(100_000_000_000_000_000_000_u128),
        timestamp_last: u32::try_from(now).unwrap(),
        cumulative0: U256::ZERO,
        cumulative1: U256::ZERO,
    };
    let spot = counterfactual(
        &state,
        topup_adapters::pricing::chainlink::PriceBlock {
            number: 98,
            hash,
            timestamp: now,
        },
    )
    .unwrap()
    .0
    .spot;
    state.cumulative0 = spot * U256::from(1800);
    let history = (0..30_u64)
        .map(|i| Sample {
            block: 67 + i,
            hash,
            timestamp: now - 1800 + i * 60,
            spot,
            cumulative: spot * U256::from(i * 60),
        })
        .collect();
    let store = Arc::new(CountingStore {
        history: tokio::sync::Mutex::new(history),
        records: AtomicUsize::new(0),
    });
    let sends = Arc::new(AtomicUsize::new(0));
    let a = topup_adapters::pricing::test_rpc::uniswap_v2(
        "a",
        (100, hash),
        state.clone(),
        200_000_000_000,
        now,
        sends.clone(),
    )
    .await;
    let b = topup_adapters::pricing::test_rpc::uniswap_v2(
        "b",
        (100, hash),
        state,
        200_000_000_000,
        now,
        sends.clone(),
    )
    .await;
    let primary = Arc::new(SharedSource::new(
        Arc::new(
            UniswapV2::new(
                a.client.clone(),
                b.client.clone(),
                topup_core::price::TwapConfig::default(),
                store.clone(),
            )
            .unwrap(),
        ),
        SOURCE_REUSE,
        "uniswap_v2_twap",
        "uniswap-v2-onchain",
    ));
    let fx = Arc::new(SharedSource::new(
        Arc::new(
            Chainlink::new(
                a.client.clone(),
                b.client.clone(),
                feed("USDT_USD", 1).unwrap(),
            )
            .unwrap(),
        ),
        SOURCE_REUSE,
        "chainlink",
        "chainlink",
    ));
    let make_runtime = || {
        let mut r = runtime();
        r.primary[0].source = primary.clone();
        r.primary[0].company = "uniswap-v2-onchain";
        r.primary[0].max_age_s = Some(180);
        r.check = vec![entry("kraken", 1, 0, None)];
        r.check[0].usdt_quoted = false;
        r.fx[0].source = fx.clone();
        r
    };
    let price = topup_adapters::pricing::uniswap_v2::usd_price(
        spot,
        ScaledPrice::new(200_000_000_000, 8).unwrap(),
    )
    .unwrap()
    .value();
    let mut cold = make_runtime();
    cold.check[0] = entry("kraken", price, 0, None);
    cold.check[0].usdt_quoted = false;
    sends.store(0, Ordering::SeqCst);
    store.records.store(0, Ordering::SeqCst);
    cold.fetch(&route(), test_deadline()).await.unwrap();
    let cold_sends = sends.load(Ordering::SeqCst);
    assert!(
        cold_sends > 0,
        "the cold quote must actually fetch RPC evidence"
    );
    primary.coalesced.state.lock().unwrap().cached = None;
    fx.coalesced.state.lock().unwrap().cached = None;
    tokio::time::sleep(Duration::from_secs(12)).await;
    sends.store(0, Ordering::SeqCst);
    store.records.store(0, Ordering::SeqCst);
    let market = Arc::new(CountingSource {
        price,
        ..Arc::try_unwrap(CountingSource::new(Duration::from_millis(10)))
            .ok()
            .unwrap()
    });
    let check = Arc::new(SharedSource::new(
        market.clone(),
        Duration::ZERO,
        "kraken",
        "kraken",
    ));
    let make_runtime = || {
        let mut r = make_runtime();
        r.check = vec![entry("kraken", price, 0, None)];
        r.check[0].source = check.clone();
        r.check[0].usdt_quoted = false;
        r
    };
    let runtimes = [make_runtime(), make_runtime()];
    let routes = pha_routes();
    let results = futures_util::future::join_all(
        (0..10).map(|i| runtimes[i % 2].fetch(&routes[i % 2], test_deadline())),
    )
    .await;
    assert!(results.iter().all(Result::is_ok));
    assert_eq!(store.records.load(Ordering::SeqCst), 1);
    assert_eq!(market.calls(), 1, "CEX only coalesces concurrent fetches");
    assert_eq!(sends.load(Ordering::SeqCst), cold_sends);
    let quote = runtimes[1]
        .fetch(&routes[1], test_deadline())
        .await
        .unwrap();
    assert_eq!(
        sends.load(Ordering::SeqCst),
        cold_sends,
        "cached quote sends zero RPCs"
    );
    assert!(quote.evidence["observations"][0].get("cached").is_some());
    println!(
        "PR-3 PHA acceptance: cold={cold_sends} sends; 10 concurrent quotes={cold_sends} sends / 1 TWAP fetch; next quote=0 additional sends"
    );
}
#[tokio::test]
async fn sequencer_coalesces_only_and_never_caches_errors() {
    use alloy::sol_types::SolCall;
    use alloy_primitives::{B256, I256, U256};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use topup_adapters::pricing::{
        chainlink::{decimalsCall, latestRoundDataCall, latestRoundDataReturn},
        test_rpc,
    };
    let now = validation_time().unwrap().value();
    let sends = Arc::new(AtomicUsize::new(0));
    let down = Arc::new(AtomicBool::new(false));
    let fixture = |id: &'static str| {
        let sends = sends.clone();
        let down = down.clone();
        test_rpc::rpc(id, move |request| {
            sends.fetch_add(1, Ordering::SeqCst);
            if request["method"] == "eth_blockNumber" {
                return json!("0x64");
            }
            if request["method"] == "eth_getBlockByNumber" {
                let mut head = serde_json::to_value(alloy::rpc::types::Block::<
                    alloy::rpc::types::Transaction,
                >::default())
                .unwrap();
                head["number"] = if request["params"][0] == "latest" {
                    json!("0x64")
                } else {
                    request["params"][0].clone()
                };
                head["hash"] = json!(B256::repeat_byte(1));
                head["parentHash"] = json!(B256::repeat_byte(2));
                head["timestamp"] = json!(format!("0x{now:x}"));
                return head;
            }
            let input = request["params"][0]["input"]
                .as_str()
                .or_else(|| request["params"][0]["data"].as_str())
                .unwrap();
            let bytes = if input.starts_with("0x313ce567") {
                decimalsCall::abi_encode_returns(&0)
            } else {
                latestRoundDataCall::abi_encode_returns(&latestRoundDataReturn {
                    roundId: alloy_primitives::Uint::<80, 2>::from(20),
                    answer: I256::try_from(if down.load(Ordering::SeqCst) { 1 } else { 0 })
                        .unwrap(),
                    startedAt: U256::from(now - 7200),
                    updatedAt: U256::from(now),
                    answeredInRound: alloy_primitives::Uint::<80, 2>::from(20),
                })
            };
            json!(format!("0x{}", hex::encode(bytes)))
        })
    };
    let a = fixture("sequencer-a").await;
    let b = fixture("sequencer-b").await;
    let sequencer = SharedSequencer {
        inner: Arc::new(
            Chainlink::new(
                a.client.clone(),
                b.client.clone(),
                feed("BASE_SEQUENCER_UPTIME", BASE_CHAIN_ID).unwrap(),
            )
            .unwrap(),
        ),
        grace_s: 3600,
        coalesced: Coalesced::new("sequencer", "chainlink"),
    };
    let results = futures_util::future::join_all(
        (0..10).map(|_| sequencer.evidence_for(Reuse::Fresh, test_deadline())),
    )
    .await;
    assert!(results.iter().all(Result::is_ok));
    let one_fetch = sends.load(Ordering::SeqCst);
    assert!(one_fetch > 0, "sequencer evidence must actually be fetched");
    sequencer
        .evidence_for(Reuse::Fresh, test_deadline())
        .await
        .unwrap();
    assert_eq!(
        sends.load(Ordering::SeqCst),
        2 * one_fetch,
        "sequencer must fetch again after completion"
    );
    down.store(true, Ordering::SeqCst);
    assert!(
        sequencer
            .evidence_for(Reuse::Fresh, test_deadline())
            .await
            .is_err()
    );
    assert!(sequencer.coalesced.state.lock().unwrap().cached.is_none());
    assert!(
        sequencer
            .evidence_for(Reuse::Fresh, test_deadline())
            .await
            .is_err()
    );
    down.store(false, Ordering::SeqCst);
    sequencer
        .evidence_for(Reuse::Fresh, test_deadline())
        .await
        .unwrap();
    assert_eq!(sends.load(Ordering::SeqCst), 5 * one_fetch);
}
