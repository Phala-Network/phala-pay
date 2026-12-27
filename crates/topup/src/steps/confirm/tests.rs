use std::future::ready;
use std::time::Duration;

use topup_adapters::chain::evm::FinalizedHead;
use topup_adapters::pricing::{Observation, PriceError};
use topup_core::route::PricingMode;
use topup_core::valuation::SourceId;

use super::*;
use topup_core::deposit::DepositState;

fn test_deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + crate::pump::STEP_TIMEOUT
}

#[derive(Clone)]
struct MockChain {
    head: Result<u64, ChainError>,
    latest_ahead: u64,
    logs: Result<Vec<TransferLog>, ChainError>,
}

impl ChainReader for MockChain {
    fn finalized_head(
        &self,
    ) -> impl std::future::Future<Output = Result<FinalizedHead, ChainError>> + Send {
        ready(self.head.clone().map(|number| FinalizedHead {
            number,
            time: DateTime::UNIX_EPOCH,
        }))
    }

    async fn confirmation_probe(
        &self,
        policy: Confirmations,
    ) -> Result<(FinalizedHead, B256), ChainError> {
        let heads = self.confirmation_heads(policy).await?;
        let number = if policy.needs_latest() {
            heads.latest.unwrap_or(heads.finalized)
        } else {
            heads.finalized
        };
        Ok((
            FinalizedHead {
                number,
                time: DateTime::UNIX_EPOCH,
            },
            B256::ZERO,
        ))
    }
    fn confirmation_heads(
        &self,
        confirmations: Confirmations,
    ) -> impl std::future::Future<Output = Result<ChainHeads, ChainError>> + Send {
        // `latest` is two blocks past `finalized` when the route asks for it.
        ready(self.head.clone().map(|finalized| {
            ChainHeads {
                latest: confirmations
                    .needs_latest()
                    .then(|| finalized + self.latest_ahead),
                safe: None,
                finalized,
            }
        }))
    }

    async fn nonce_at(&self, _account: Address, _block: u64) -> Result<u64, ChainError> {
        panic!("the confirm step never reads nonces")
    }

    async fn transfer_logs_to(
        &self,
        _addresses: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<TransferLog>, ChainError> {
        panic!("confirm finality must locate the log by receipt identity")
    }

    async fn factory_logs(
        &self,
        _factory: Address,
        _forwarders: &[Address],
        _from_block: u64,
        _to_block: u64,
    ) -> Result<Vec<topup_adapters::chain::evm::FactoryLog>, ChainError> {
        panic!("the confirm step never reads factory events")
    }

    fn receipt_transfer(
        &self,
        tx_hash: B256,
        receipt_log_index: u64,
    ) -> impl std::future::Future<Output = Result<ReceiptLookup, ChainError>> + Send {
        ready(self.logs.clone().map(|logs| {
            logs.into_iter()
                .find(|log| log.tx_hash == tx_hash && log.receipt_log_index == receipt_log_index)
                .map_or(ReceiptLookup::Missing, |log| ReceiptLookup::Included {
                    block_number: log.block_number,
                    block_hash: log.block_hash,
                    block_time: log.block_time,
                    status: true,
                    tx_from: log.tx_from,
                    tx_nonce: log.tx_nonce,
                    transfer: Some(Box::new(log)),
                })
        }))
    }
}

struct MockPrice(Result<Observation, PriceError>);

#[async_trait]
impl PriceSource for MockPrice {
    async fn observe(&self) -> Result<Observation, PriceError> {
        self.0.clone()
    }
}

struct DelayedPrice {
    source: &'static str,
    value: u64,
    delay: Duration,
}

#[async_trait]
impl PriceSource for DelayedPrice {
    async fn observe(&self) -> Result<Observation, PriceError> {
        tokio::time::sleep(self.delay).await;
        Ok(observation(self.source, self.value, now_seconds()))
    }
}

struct MockContext(ConfirmationContext);

#[async_trait]
impl ContextLookup for MockContext {
    async fn claim_probe(
        &self,
        deposit: &Deposit,
        _policy: Confirmations,
        _now: DateTime<Utc>,
    ) -> Result<Option<crate::db::confirmation::ReadClaim>, sqlx::Error> {
        Ok(Some(crate::db::confirmation::ReadClaim {
            version: deposit.updated_at,
            head_checks: 1,
            deadline: None,
            first_slow_at: None,
            probe: true,
        }))
    }
    async fn reserve_receipt(
        &self,
        _deposit: &Deposit,
        _claim: crate::db::confirmation::ReadClaim,
    ) -> Result<bool, sqlx::Error> {
        Ok(true)
    }
    async fn finish_probe(
        &self,
        _deposit: &Deposit,
        _claim: crate::db::confirmation::ReadClaim,
        _policy: Confirmations,
        _anchor: DateTime<Utc>,
        _ready: bool,
        _now: DateTime<Utc>,
    ) -> Result<bool, sqlx::Error> {
        Ok(true)
    }
    async fn load(
        &self,
        _address_id: Uuid,
        _deposit_id: Uuid,
        _route: Option<&str>,
        _block_time: DateTime<Utc>,
    ) -> Result<ConfirmationContext, sqlx::Error> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn quote_and_confirm_share_one_runtime() {
    let mut route: RouteFile =
        serde_saphyr::from_str(include_str!("../../../tests/fixtures/phala-cloud-pha.yaml"))
            .unwrap();
    route.route = "shared-pricing-runtime".into();
    route.chain.rpc_providers = vec!["http://127.0.0.1:1".into(), "http://127.0.0.1:2".into()];
    let key = (route.route.clone(), route.version);
    let routes = RouteSet::new(vec![route.clone()]).unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/shared-pricing")
        .unwrap();
    let pricing = PricingRuntime::build_all(&routes, pool.clone()).unwrap();
    let runtime = Arc::clone(&pricing[&key]);
    let confirm = ConfirmStep::from_routes(pool, &routes, pricing).unwrap();
    assert!(Arc::ptr_eq(&runtime, &confirm.routes[&key].pricing));
}

#[tokio::test(start_paused = true)]
async fn confirm_evidence_records_coalesced_fetch_provenance() {
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let mut confirm = step(
        route(PricingMode::Spot),
        chain(100, vec![log.clone()]),
        chain(100, vec![log]),
        prices(now_seconds()),
        context(None),
    );
    let runtime = confirm.routes.values_mut().next().unwrap();
    runtime.pricing = Arc::new(PricingRuntime::injected(
        Arc::new(DelayedPrice {
            source: "primary",
            value: 10_000_000,
            delay: Duration::from_millis(10),
        }),
        Some(Arc::new(DelayedPrice {
            source: "check",
            value: 10_000_000,
            delay: Duration::from_millis(10),
        })),
        Some(Arc::new(DelayedPrice {
            source: "fx",
            value: 100_000_000,
            delay: Duration::from_millis(10),
        })),
    ));
    // Both confirm callers arrive before the shared fetch completes (D1).
    let (a, b) = tokio::join!(confirm.run(&deposit), confirm.run(&deposit));
    assert_eq!(a.outcome, StepOutcome::Advance);
    assert_eq!(b.outcome, StepOutcome::Advance);
    let observations = &b.effects.valuation.as_ref().unwrap().quote["observations"];
    assert!(
        observations
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o.get("cached").is_some())
    );
    assert_eq!(b.evidence["quote"]["observations"], *observations);
    tokio::time::advance(Duration::from_millis(1)).await;
    let fresh = confirm.run(&deposit).await;
    assert_eq!(fresh.outcome, StepOutcome::Advance);
    assert!(
        fresh.effects.valuation.unwrap().quote["observations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o.get("cached").is_none())
    );
}
#[tokio::test(start_paused = true)]
async fn confirm_does_not_reuse_a_warmed_quote() {
    struct CountedPrice(std::sync::atomic::AtomicUsize);
    #[async_trait]
    impl PriceSource for CountedPrice {
        async fn observe(&self) -> Result<Observation, PriceError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(observation("primary", 10_000_000, now_seconds()))
        }
    }
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let mut confirm = step(
        route(PricingMode::Spot),
        chain(100, vec![log.clone()]),
        chain(100, vec![log]),
        prices(now_seconds()),
        context(None),
    );
    let primary = Arc::new(CountedPrice(std::sync::atomic::AtomicUsize::new(0)));
    let runtime = confirm.routes.values_mut().next().unwrap();
    runtime.pricing = Arc::new(PricingRuntime::injected_onchain(
        primary.clone(),
        Some(Arc::new(MockPrice(Ok(observation(
            "check",
            10_000_000,
            now_seconds(),
        ))))),
        Some(Arc::new(MockPrice(Ok(observation(
            "fx",
            100_000_000,
            now_seconds(),
        ))))),
    ));
    runtime
        .pricing
        .fetch(&runtime.route, test_deadline())
        .await
        .unwrap();
    assert_eq!(primary.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_millis(1)).await;
    let result = confirm.run(&deposit).await;
    assert_eq!(result.outcome, StepOutcome::Advance);
    assert_eq!(primary.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    let observations = &result.effects.valuation.as_ref().unwrap().quote["observations"];
    assert!(
        observations
            .as_array()
            .unwrap()
            .iter()
            .all(|o| o.get("cached").is_none())
    );
    assert_eq!(result.evidence["quote"]["observations"], *observations);
}
#[tokio::test]
async fn each_decision_field_on_either_endpoint_must_agree_before_advancing() {
    for side in [0, 1] {
        for field in [
            "tx",
            "position",
            "log_index",
            "block",
            "hash",
            "time",
            "sender",
            "nonce",
            "token",
            "from",
            "to",
            "amount",
        ] {
            let deposit = deposit(1_000);
            let agreed = transfer(&deposit);
            let mut forged = agreed.clone();
            match field {
                "tx" => forged.tx_hash = B256::repeat_byte(9),
                "position" => forged.receipt_log_index += 1,
                "log_index" => forged.log_index += 1,
                "block" => forged.block_number += 1,
                "hash" => forged.block_hash = B256::repeat_byte(9),
                "time" => forged.block_time += chrono::TimeDelta::seconds(1),
                "sender" => forged.tx_from = Address::repeat_byte(9),
                "nonce" => forged.tx_nonce += 1,
                "token" => forged.token = Address::repeat_byte(9),
                "from" => forged.from = Address::repeat_byte(9),
                "to" => forged.to = Address::repeat_byte(9),
                "amount" => forged.amount = AtomicAmount::new(U256::from(999)),
                _ => unreachable!(),
            }
            let (a, b) = if side == 0 {
                (forged, agreed)
            } else {
                (agreed, forged)
            };
            let result = step(
                route(PricingMode::Spot),
                chain(100, vec![a]),
                chain(100, vec![b]),
                prices(now_seconds()),
                context(None),
            )
            .run(&deposit)
            .await;
            assert_ne!(result.outcome, StepOutcome::Advance, "{side} {field}");
            assert!(!result.effects.dual_verified, "{side} {field}");
        }
    }
    let deposit = deposit(1_000);
    let agreed = transfer(&deposit);
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![agreed.clone()]),
        chain(100, vec![agreed]),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit)
    .await;
    assert_eq!(result.outcome, StepOutcome::Advance);
    assert!(result.effects.dual_verified);
}

#[tokio::test]
async fn provider_disagreement_retries() {
    let deposit = deposit(1_000);
    let first = transfer(&deposit);
    let mut second = first.clone();
    second.block_hash = B256::repeat_byte(9);
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![first]),
        chain(100, vec![second]),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit)
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Retry {
            error: RetryError::RpcDisagreement
        }
    );
    assert_eq!(result.evidence["error"], "rpc_disagreement");
}

#[tokio::test]
async fn log_absent_on_both_final_providers_is_not_a_disagreement() {
    let result = step(
        route(PricingMode::Spot),
        chain(100, Vec::new()),
        chain(100, Vec::new()),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit(1_000))
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Retry {
            error: RetryError::InvariantViolation
        }
    );
    assert_eq!(result.evidence["error"], "log_absent_at_finality");
}

#[tokio::test]
async fn lagging_provider_waits_for_finality() {
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![log.clone()]),
        chain(9, vec![log]),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit)
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Wait {
            reason: WaitReason::Finality
        }
    );
}

#[tokio::test]
async fn lagging_provider_without_receipt_waits_for_finality() {
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![log]),
        chain(9, Vec::new()),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit)
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Wait {
            reason: WaitReason::Finality
        }
    );
}

fn depth_route() -> RouteFile {
    let mut route = route(PricingMode::Spot);
    route.chain.confirmations = Confirmations::Depth(2);
    route
}

fn chain_at(finalized: u64, latest: u64, logs: Vec<TransferLog>) -> MockChain {
    MockChain {
        head: Ok(finalized),
        latest_ahead: latest - finalized,
        logs: Ok(logs),
    }
}

#[tokio::test]
async fn a_depth_route_confirms_before_finality_without_marking_final() {
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    // Block 10 with the heads at 11: two blocks, the transfer's own included.
    let result = step(
        depth_route(),
        chain_at(4, 11, vec![log.clone()]),
        chain_at(4, 11, vec![log]),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit)
    .await;
    assert_eq!(result.outcome, StepOutcome::Advance);
    assert!(!result.effects.mark_final);
}

#[tokio::test]
async fn an_account_requirement_stricter_than_the_route_holds_the_credit() {
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    for (policy, reason) in [
        (Confirmations::Depth(5), WaitReason::Confirmations),
        (Confirmations::Finalized, WaitReason::Finality),
    ] {
        let result = step(
            depth_route(),
            chain_at(4, 11, vec![log.clone()]),
            chain_at(4, 11, vec![log.clone()]),
            prices(now_seconds()),
            ConfirmationContext {
                binding: accepting(Some(policy)),
                ..context(None)
            },
        )
        .run(&deposit)
        .await;
        assert_eq!(result.outcome, StepOutcome::Wait { reason }, "{policy:?}");
    }
    // A requirement weaker than the route's floor never lowers it.
    let result = step(
        depth_route(),
        chain_at(4, 10, vec![log.clone()]),
        chain_at(4, 10, vec![log]),
        prices(now_seconds()),
        ConfirmationContext {
            binding: accepting(Some(Confirmations::Depth(1))),
            ..context(None)
        },
    )
    .run(&deposit)
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Wait {
            reason: WaitReason::Confirmations
        }
    );
}

#[tokio::test]
async fn a_depth_route_waits_for_a_lagging_provider_at_the_head_poll_interval() {
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let result = step(
        depth_route(),
        chain_at(4, 11, vec![log.clone()]),
        chain_at(4, 10, vec![log]),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit)
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Wait {
            reason: WaitReason::Confirmations
        }
    );
    assert_eq!(result.evidence["result"], "not_confirmed");
}

#[tokio::test]
async fn a_transfer_gone_before_finality_waits_for_the_finality_watch() {
    let result = step(
        depth_route(),
        chain_at(4, 20, Vec::new()),
        chain_at(4, 20, Vec::new()),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit(1_000))
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Wait {
            reason: WaitReason::Confirmations
        }
    );
    assert_eq!(result.evidence["result"], "transfer_absent");
}

#[tokio::test]
async fn a_block_final_on_both_providers_marks_the_deposit_final() {
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let result = step(
        route(PricingMode::Spot),
        chain_at(10, 12, vec![log.clone()]),
        chain_at(10, 12, vec![log]),
        prices(now_seconds()),
        context(None),
    )
    .run(&deposit)
    .await;
    assert_eq!(result.outcome, StepOutcome::Advance);
    assert!(result.effects.mark_final);
}

fn terminal(log: &TransferLog) -> ConfirmationEvidence {
    let receipt = ReceiptLookup::Included {
        block_number: log.block_number,
        block_hash: log.block_hash,
        block_time: log.block_time,
        status: true,
        tx_from: log.tx_from,
        tx_nonce: log.tx_nonce,
        transfer: Some(Box::new(log.clone())),
    };
    ConfirmationEvidence {
        policy: Confirmations::Finalized,
        terminal: true,
        heads: [ChainHeads {
            finalized: u64::MAX,
            ..Default::default()
        }; 2],
        receipts: [receipt.clone(), receipt],
    }
}

#[tokio::test]
async fn supplied_evidence_requires_every_transfer_identity_field() {
    for field in ["to", "token", "from", "amount", "tx_from", "tx_nonce"] {
        let deposit = deposit(1_000);
        let mut changed = transfer(&deposit);
        match field {
            "to" => changed.to = Address::repeat_byte(9),
            "token" => changed.token = Address::repeat_byte(9),
            "from" => changed.from = Address::repeat_byte(9),
            "amount" => changed.amount = AtomicAmount::new(U256::from(2_000)),
            "tx_from" => changed.tx_from = Address::repeat_byte(9),
            "tx_nonce" => changed.tx_nonce += 1,
            _ => unreachable!(),
        }
        let result = step(
            route(PricingMode::Spot),
            chain(100, vec![]),
            chain(100, vec![]),
            prices(now_seconds()),
            context(None),
        )
        .run_with_final_evidence(
            &deposit,
            terminal(&changed),
            tokio::time::Instant::now() + crate::pump::STEP_TIMEOUT,
            Utc::now(),
        )
        .await;
        assert_eq!(
            result.evidence["error"], "supplied_confirmation_identity_changed",
            "{field}"
        );
        assert!(result.effects.first_unresolved, "{field}");
        assert!(result.effects.valuation.is_none(), "{field}");
        assert!(result.effects.canonical_evidence.is_none(), "{field}");
        assert!(result.events.is_empty(), "{field}");
    }
}

#[tokio::test]
async fn agreed_reincluded_evidence_corrects_inclusion_position() {
    let deposit = deposit(1_000);
    let mut canonical = transfer(&deposit);
    canonical.block_hash = B256::repeat_byte(7);
    canonical.block_time += chrono::TimeDelta::seconds(1);
    canonical.log_index += 1;
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![canonical.clone()]),
        chain(100, vec![canonical.clone()]),
        prices(now_seconds()),
        context(None),
    )
    .run_with_final_evidence(
        &deposit,
        terminal(&canonical),
        tokio::time::Instant::now() + crate::pump::STEP_TIMEOUT,
        Utc::now(),
    )
    .await;
    assert_eq!(result.outcome, StepOutcome::Advance);
    let correction = result.effects.canonical_evidence.expect("correction");
    assert_eq!(correction.block_hash, canonical.block_hash);
    assert_eq!(correction.from_address, canonical.from);
    assert_eq!(result.evidence["corrected"], true);
}

#[tokio::test]
async fn wrong_provisional_block_is_corrected_from_receipt_identity() {
    let mut deposit = deposit(1_000);
    deposit.block_number = 4;
    let mut canonical = transfer(&deposit);
    canonical.block_number = 80;
    canonical.block_hash = B256::repeat_byte(8);
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![canonical.clone()]),
        chain(100, vec![canonical.clone()]),
        prices(now_seconds()),
        context(None),
    )
    .run_with_final_evidence(
        &deposit,
        terminal(&canonical),
        tokio::time::Instant::now() + crate::pump::STEP_TIMEOUT,
        Utc::now(),
    )
    .await;
    assert_eq!(result.outcome, StepOutcome::Advance);
    assert_eq!(
        result
            .effects
            .canonical_evidence
            .expect("block correction")
            .block_number,
        canonical.block_number
    );
}

#[tokio::test]
async fn changed_supplied_token_cannot_reselect_route_or_value_original() {
    let deposit = deposit(1_000);
    let mut canonical_route = route(PricingMode::Spot);
    canonical_route.route = "canonical-token-route".to_owned();
    canonical_route.version = 7;
    canonical_route.asset.contract = Address::repeat_byte(9);
    canonical_route.asset.decimals = 3;
    canonical_route.merchant.min_amount.default = 5;
    let mut canonical = transfer(&deposit);
    canonical.token = canonical_route.asset.contract;
    let original_route = route(PricingMode::Spot);
    let original_key = (original_route.route.clone(), original_route.version);
    let canonical_key = (canonical_route.route.clone(), canonical_route.version);
    let now = now_seconds();
    let runtime = |route: RouteFile| RouteRuntime {
        route,
        pricing: Arc::new(PricingRuntime::injected(
            Arc::new(MockPrice(Ok(observation("primary", 10_000_000, now)))),
            Some(Arc::new(MockPrice(Ok(observation(
                "check", 10_000_000, now,
            ))))),
            Some(Arc::new(MockPrice(Ok(observation("fx", 100_000_000, now))))),
        )),
    };
    let context = context(None);
    let step = ConfirmStep {
        context_lookup: Arc::new(MockContext(context)),
        routes: BTreeMap::from([
            (original_key.clone(), runtime(original_route)),
            (canonical_key.clone(), runtime(canonical_route.clone())),
        ]),
        asset_routes: BTreeMap::from([
            ((deposit.chain_id, deposit.asset_contract), original_key),
            ((deposit.chain_id, canonical.token), canonical_key),
        ]),
        chains: BTreeMap::from([(
            deposit.chain_id,
            ChainPair {
                confirmations: Confirmations::Finalized,
                primary: Arc::new(chain(100, vec![canonical.clone()])),
                secondary: Arc::new(chain(100, vec![canonical.clone()])),
            },
        )]),
    };
    let result = step
        .run_with_final_evidence(
            &deposit,
            terminal(&canonical),
            tokio::time::Instant::now() + crate::pump::STEP_TIMEOUT,
            Utc::now(),
        )
        .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Retry {
            error: RetryError::RpcDisagreement
        }
    );
    assert_eq!(
        result.evidence["error"],
        "supplied_confirmation_identity_changed"
    );
    assert!(result.effects.first_unresolved);
    assert!(result.effects.canonical_evidence.is_none());
    assert!(result.effects.valuation.is_none());
    assert!(result.events.is_empty());
}

#[tokio::test]
async fn a_payment_corrected_to_the_quotes_asset_waits_for_the_quotes_confirmation() {
    // Recorded as another token, the transfer is the quote's asset on both providers: the
    // quote's stricter confirmation governs a payment of it (design §7).
    let mut other = depth_route();
    other.route = "other-token-route".to_owned();
    other.asset.contract = Address::repeat_byte(9);
    let quoted = depth_route();
    let mut deposit = deposit(1_000);
    deposit.route = Some(other.route.clone());
    deposit.asset_contract = other.asset.contract;
    let mut canonical = transfer(&deposit);
    canonical.token = quoted.asset.contract;
    let now = now_seconds();
    let mut quote = lock(now);
    quote.terms.confirmations = Confirmations::Depth(10);
    let runtime = |route: RouteFile| RouteRuntime {
        route,
        pricing: Arc::new(PricingRuntime::injected(
            Arc::new(MockPrice(Ok(observation("primary", 10_000_000, now)))),
            Some(Arc::new(MockPrice(Ok(observation(
                "check", 10_000_000, now,
            ))))),
            Some(Arc::new(MockPrice(Ok(observation("fx", 100_000_000, now))))),
        )),
    };
    let other_key = (other.route.clone(), other.version);
    let quoted_key = (quoted.route.clone(), quoted.version);
    let step = ConfirmStep {
        context_lookup: Arc::new(MockContext(context(Some(quote)))),
        routes: BTreeMap::from([
            (other_key.clone(), runtime(other.clone())),
            (quoted_key.clone(), runtime(quoted.clone())),
        ]),
        asset_routes: BTreeMap::from([
            ((deposit.chain_id, other.asset.contract), other_key),
            ((deposit.chain_id, quoted.asset.contract), quoted_key),
        ]),
        chains: BTreeMap::from([(
            deposit.chain_id,
            ChainPair {
                confirmations: Confirmations::Depth(2),
                // Block 10 with the heads at 11: two confirmations, short of the quote's ten.
                primary: Arc::new(chain_at(4, 11, vec![canonical.clone()])),
                secondary: Arc::new(chain_at(4, 11, vec![canonical])),
            },
        )]),
    };
    let result = step.run(&deposit).await;
    assert_eq!(
        result.outcome,
        StepOutcome::Retry {
            error: RetryError::RpcDisagreement
        }
    );
    assert!(result.effects.valuation.is_none());
    assert!(result.effects.first_unresolved);
}

#[tokio::test]
async fn unsupported_canonical_token_rejects_with_event() {
    let mut deposit = deposit(1_000);
    deposit.asset_contract = Address::repeat_byte(9);
    deposit.route = None;
    deposit.route_version = None;
    let canonical = transfer(&deposit);
    let context = context(None);
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![canonical.clone()]),
        chain(100, vec![canonical.clone()]),
        prices(now_seconds()),
        context,
    )
    .run_with_final_evidence(
        &deposit,
        terminal(&canonical),
        tokio::time::Instant::now() + crate::pump::STEP_TIMEOUT,
        Utc::now(),
    )
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Reject(RejectReason::UnsupportedAsset)
    );
    assert_rejected_event(&result.events[0], &deposit);
}

#[tokio::test]
async fn freshness_reference_is_captured_after_slow_price_fetches() {
    let mut route = route(PricingMode::Spot);
    route.pricing.max_age_s = 1;
    let runtime = RouteRuntime {
        route,
        pricing: Arc::new(PricingRuntime::injected(
            Arc::new(DelayedPrice {
                source: "primary",
                value: 10_000_000,
                delay: Duration::from_secs(2),
            }),
            Some(Arc::new(DelayedPrice {
                source: "check",
                value: 10_000_000,
                delay: Duration::from_secs(2),
            })),
            Some(Arc::new(DelayedPrice {
                source: "fx",
                value: 100_000_000,
                delay: Duration::from_secs(2),
            })),
        )),
    };
    let quote = runtime
        .pricing
        .fetch(&runtime.route, test_deadline())
        .await
        .expect("slow quote remains fresh");
    assert_eq!(quote.price.value(), 10_000_000);
}

#[tokio::test]
async fn stale_divergent_and_depegged_quotes_retry_with_observations() {
    let now = now_seconds();
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let cases = [
        (
            route(PricingMode::Spot),
            PriceSet {
                primary: observation("primary", 10_000_000, now - 121),
                check: Some(observation("check", 10_000_000, now)),
                fx: Some(observation("fx", 100_000_000, now)),
            },
            "stale",
        ),
        (
            route(PricingMode::Spot),
            PriceSet {
                primary: observation("primary", 10_000_000, now),
                check: Some(observation("check", 20_000_000, now)),
                fx: Some(observation("fx", 100_000_000, now)),
            },
            "divergent",
        ),
        (
            route(PricingMode::Stablecoin),
            PriceSet {
                primary: observation("primary", 90_000_000, now),
                check: None,
                fx: None,
            },
            "depeg",
        ),
    ];
    for (route, prices, error) in cases {
        let result = step(
            route,
            chain(100, vec![log.clone()]),
            chain(100, vec![log.clone()]),
            prices,
            context(None),
        )
        .run(&deposit)
        .await;
        assert_eq!(
            result.outcome,
            StepOutcome::Retry {
                error: RetryError::PriceUnavailable
            }
        );
        assert_eq!(result.evidence["error"], error);
        assert!(result.evidence["quote"].is_object());
    }
}

#[tokio::test]
async fn stablecoin_mode_uses_fixed_dollar_without_check_sources() {
    let now = now_seconds();
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let result = step(
        route(PricingMode::Stablecoin),
        chain(100, vec![log.clone()]),
        chain(100, vec![log]),
        PriceSet {
            primary: observation("primary", 100_500_000, now),
            check: None,
            fx: None,
        },
        context(None),
    )
    .run(&deposit)
    .await;
    assert_eq!(result.outcome, StepOutcome::Advance);
    let valuation = result.effects.valuation.expect("valuation");
    assert_eq!(valuation.price_scaled, 100_000_000);
    assert_eq!(valuation.price_source, "spot");
}

#[tokio::test]
async fn lock_at_both_tolerance_bounds_uses_frozen_credit() {
    for amount in [990, 1_010] {
        let now = now_seconds();
        let deposit = deposit(amount);
        let log = transfer(&deposit);
        let result = step(
            route(PricingMode::Spot),
            chain(100, vec![log.clone()]),
            chain(100, vec![log]),
            prices(now),
            context(Some(lock(now))),
        )
        .run(&deposit)
        .await;
        assert_eq!(result.outcome, StepOutcome::Advance);
        let valuation = result.effects.valuation.expect("valuation");
        assert_eq!(valuation.price_source, "lock");
        assert_eq!(valuation.price_scaled, 9_000_000);
        assert_eq!(valuation.credit_minor, MinorAmount::new(777));
        assert!(result.effects.lock_consumption.is_some());
    }
}

#[tokio::test]
async fn lock_miss_falls_back_to_validated_spot() {
    let now = now_seconds();
    let deposit = deposit(1_011);
    let log = transfer(&deposit);
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![log.clone()]),
        chain(100, vec![log]),
        prices(now),
        context(Some(lock(now))),
    )
    .run(&deposit)
    .await;
    assert_eq!(result.outcome, StepOutcome::Advance);
    let valuation = result.effects.valuation.expect("valuation");
    assert_eq!(valuation.price_source, "spot");
    assert_eq!(valuation.credit_minor, MinorAmount::new(101));
    assert!(result.effects.lock_consumption.is_none());
}

fn delivered(deposit: &Deposit, source: ValuationSource) -> ImportedCredit {
    ImportedCredit {
        event_id: event_id("deposit.credited", deposit.id),
        account_id: deposit.account_id,
        livemode: deposit.livemode,
        credit: crate::restore_mode::DeliveredCredit {
            chain_id: deposit.chain_id,
            tx_hash: deposit.tx_hash,
            address: recipient(),
            asset_contract: deposit.asset_contract,
            from_address: deposit.from_address,
            amount_atomic: deposit.amount_atomic,
            price: ScaledPrice::new(25_000_000, PRICE_SCALE).expect("price"),
            source,
            credit_minor: MinorAmount::new(250),
            valuation_at: DateTime::from_timestamp(1_790_000_000, 0).expect("time"),
        },
    }
}

#[tokio::test]
async fn a_delivered_credit_is_carried_forward_instead_of_revaluing_the_deposit() {
    let now = now_seconds();
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    for (source, lock) in [
        (ValuationSource::Spot, None),
        (ValuationSource::Lock, Some(lock(now))),
    ] {
        let result = step(
            route(PricingMode::Spot),
            chain(100, vec![log.clone()]),
            chain(100, vec![log.clone()]),
            prices(now),
            ConfirmationContext {
                delivered: Some(delivered(&deposit, source)),
                ..context(lock.clone())
            },
        )
        .run(&deposit)
        .await;
        assert_eq!(result.outcome, StepOutcome::Advance);
        // Spot would credit 100 cents at 0.10; the merchant was told 250 at 0.25.
        let valuation = result.effects.valuation.expect("valuation");
        assert_eq!(valuation.credit_minor, MinorAmount::new(250));
        assert_eq!(valuation.price_scaled, 25_000_000);
        assert_eq!(valuation.price_source, valuation_source_code(source));
        assert_eq!(valuation.valuation_at.timestamp(), 1_790_000_000);
        assert_eq!(valuation.quote["source"], "delivered_event");
        // The quote it paid is consumed, as when it was first credited.
        assert_eq!(result.effects.lock_consumption.is_some(), lock.is_some());
    }
}

#[tokio::test]
async fn a_delivered_credit_the_chain_contradicts_holds_the_deposit() {
    let now = now_seconds();
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let mut other_recipient = delivered(&deposit, ValuationSource::Spot);
    other_recipient.credit.address = Address::repeat_byte(9);
    let mut other_amount = delivered(&deposit, ValuationSource::Spot);
    other_amount.credit.amount_atomic = AtomicAmount::new(U256::from(999_u64));
    let mut other_account = delivered(&deposit, ValuationSource::Spot);
    other_account.account_id = Uuid::new_v4();
    for (delivered, field) in [
        (other_recipient, "address"),
        (other_amount, "amount_atomic"),
        (other_account, "account"),
    ] {
        let result = step(
            route(PricingMode::Spot),
            chain(100, vec![log.clone()]),
            chain(100, vec![log.clone()]),
            prices(now),
            ConfirmationContext {
                delivered: Some(delivered),
                ..context(None)
            },
        )
        .run(&deposit)
        .await;
        assert_eq!(
            result.outcome,
            StepOutcome::Retry {
                error: RetryError::InvariantViolation
            }
        );
        assert_eq!(
            result.evidence["error"],
            "delivered_event_contradicts_chain"
        );
        assert_eq!(result.evidence["field"], field);
        assert!(result.effects.valuation.is_none());
    }
}

#[tokio::test]
async fn a_delivered_rejection_requires_the_full_transfer_identity() {
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let transfer = DeliveredTransfer {
        account_id: deposit.account_id,
        livemode: deposit.livemode,
        chain_id: deposit.chain_id,
        tx_hash: deposit.tx_hash,
        address: log.to,
        asset_contract: log.token,
        from_address: log.from,
        amount_atomic: log.amount,
    };
    for field in [
        "account",
        "livemode",
        "chain_id",
        "tx_hash",
        "address",
        "asset_contract",
        "from_address",
        "amount_atomic",
    ] {
        let mut contradicted = transfer.clone();
        match field {
            "account" => contradicted.account_id = Uuid::new_v4(),
            "livemode" => contradicted.livemode = !deposit.livemode,
            "chain_id" => contradicted.chain_id = 999,
            "tx_hash" => contradicted.tx_hash = B256::repeat_byte(9),
            "address" => contradicted.address = Address::repeat_byte(9),
            "asset_contract" => contradicted.asset_contract = Address::repeat_byte(9),
            "from_address" => contradicted.from_address = Address::repeat_byte(9),
            "amount_atomic" => contradicted.amount_atomic = AtomicAmount::new(U256::from(999)),
            _ => unreachable!(),
        }
        let result = step(
            route(PricingMode::Spot),
            chain(100, vec![log.clone()]),
            chain(100, vec![log.clone()]),
            prices(now_seconds()),
            ConfirmationContext {
                delivered_rejection: Some(DeliveredRejection {
                    reason: RejectReason::BelowMinimum,
                    transfer: contradicted,
                }),
                ..context(None)
            },
        )
        .run(&deposit)
        .await;
        assert_eq!(
            result.outcome,
            StepOutcome::Retry {
                error: RetryError::InvariantViolation,
            },
            "{field}"
        );
        assert_eq!(
            result.evidence["error"],
            "delivered_event_contradicts_chain"
        );
        assert_eq!(result.evidence["field"], field);
        assert!(result.events.is_empty());
        assert!(result.effects.valuation.is_none());
    }
}

#[tokio::test]
async fn an_unrouted_canonical_token_cannot_rewrite_a_delivered_outcome() {
    let deposit = deposit(1_000);
    let mut canonical = transfer(&deposit);
    canonical.token = Address::repeat_byte(9);
    let rejection = DeliveredRejection {
        reason: RejectReason::BelowMinimum,
        transfer: DeliveredTransfer {
            account_id: deposit.account_id,
            livemode: deposit.livemode,
            chain_id: deposit.chain_id,
            tx_hash: deposit.tx_hash,
            address: recipient(),
            asset_contract: deposit.asset_contract,
            from_address: deposit.from_address,
            amount_atomic: deposit.amount_atomic,
        },
    };
    for restored in [
        ConfirmationContext {
            delivered: Some(delivered(&deposit, ValuationSource::Spot)),
            ..context(None)
        },
        ConfirmationContext {
            delivered_rejection: Some(rejection),
            ..context(None)
        },
    ] {
        let result = step(
            route(PricingMode::Spot),
            chain(100, vec![canonical.clone()]),
            chain(100, vec![canonical.clone()]),
            prices(now_seconds()),
            restored,
        )
        .run_with_final_evidence(
            &deposit,
            terminal(&canonical),
            tokio::time::Instant::now() + crate::pump::STEP_TIMEOUT,
            Utc::now(),
        )
        .await;
        assert_eq!(
            result.outcome,
            StepOutcome::Retry {
                error: RetryError::RpcDisagreement,
            }
        );
        assert_eq!(
            result.evidence["error"],
            "supplied_confirmation_identity_changed"
        );
        assert!(result.effects.first_unresolved);
        assert!(result.events.is_empty());
        assert!(result.effects.valuation.is_none());
    }
}

#[tokio::test]
async fn below_minimum_rejects_and_keeps_quote_fields() {
    let now = now_seconds();
    let mut route = route(PricingMode::Spot);
    route.merchant.min_amount = topup_core::route::Bounded::at(200);
    let deposit = deposit(1_000);
    let log = transfer(&deposit);
    let context = context(None);
    let result = step(
        route,
        chain(100, vec![log.clone()]),
        chain(100, vec![log]),
        prices(now),
        context,
    )
    .run(&deposit)
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Reject(RejectReason::BelowMinimum)
    );
    let valuation = result.effects.valuation.expect("valuation");
    assert_eq!(valuation.credit_minor, MinorAmount::new(100));
    assert!(valuation.quote.is_object());
    assert_rejected_event(&result.events[0], &deposit);
}

#[tokio::test]
async fn arithmetic_out_of_range_rejects_with_event() {
    let now = now_seconds();
    let mut deposit = deposit(1);
    deposit.amount_atomic = AtomicAmount::new(U256::MAX);
    let log = transfer(&deposit);
    let context = context(None);
    let result = step(
        route(PricingMode::Spot),
        chain(100, vec![log.clone()]),
        chain(100, vec![log]),
        prices(now),
        context,
    )
    .run(&deposit)
    .await;
    assert_eq!(
        result.outcome,
        StepOutcome::Reject(RejectReason::OutOfRange)
    );
    assert_rejected_event(&result.events[0], &deposit);
}

struct PriceSet {
    primary: Observation,
    check: Option<Observation>,
    fx: Option<Observation>,
}

fn step(
    route: RouteFile,
    primary_chain: MockChain,
    secondary_chain: MockChain,
    prices: PriceSet,
    context: ConfirmationContext,
) -> ConfirmStep {
    let chain_id = route.chain.chain_id;
    let route_confirmations = route.chain.confirmations;
    let asset_contract = route.asset.contract;
    let key = (route.route.clone(), route.version);
    ConfirmStep {
        context_lookup: Arc::new(MockContext(context)),
        routes: BTreeMap::from([(
            key.clone(),
            RouteRuntime {
                route,
                pricing: Arc::new(PricingRuntime::injected(
                    Arc::new(MockPrice(Ok(prices.primary))),
                    prices.check.map(|observation| {
                        Arc::new(MockPrice(Ok(observation))) as Arc<dyn PriceSource>
                    }),
                    prices.fx.map(|observation| {
                        Arc::new(MockPrice(Ok(observation))) as Arc<dyn PriceSource>
                    }),
                )),
            },
        )]),
        asset_routes: BTreeMap::from([((chain_id, asset_contract), key)]),
        chains: BTreeMap::from([(
            chain_id,
            ChainPair {
                confirmations: route_confirmations,
                primary: Arc::new(primary_chain),
                secondary: Arc::new(secondary_chain),
            },
        )]),
    }
}

fn route(mode: PricingMode) -> RouteFile {
    let mut route: RouteFile =
        serde_saphyr::from_str(include_str!("../../../tests/fixtures/phala-cloud-pha.yaml"))
            .expect("route fixture");
    route.pricing.mode = mode;
    route.asset.decimals = 2;
    route.merchant.min_amount = topup_core::route::Bounded {
        default: 1,
        min: 1,
        max: u64::MAX,
    };
    if mode == PricingMode::Stablecoin {
        route.pricing.check.clear();
        route.pricing.primary.clear();
        route.pricing.fx.clear();
        route.pricing.sources = vec![topup_core::price::Source::Kraken {
            symbol: "USDCUSD".into(),
            company: "kraken".into(),
        }];
    }
    route
}

fn deposit(amount: u64) -> Deposit {
    let now = Utc::now();
    Deposit {
        id: Uuid::new_v4(),
        chain_id: 1,
        tx_hash: B256::repeat_byte(1),
        receipt_log_index: 0,
        log_index: 3,
        block_number: 10,
        block_hash: B256::repeat_byte(2),
        block_time: now,
        address_id: Uuid::new_v4(),
        account_id: Uuid::new_v4(),
        livemode: true,
        customer_id: Uuid::new_v4(),
        route: Some("phala-cloud-ethereum-pha-usd".to_owned()),
        route_version: Some(1),
        asset_contract: asset(),
        from_address: Address::repeat_byte(4),
        amount_atomic: AtomicAmount::new(U256::from(amount)),
        tx_from: Some(Address::repeat_byte(4)),
        tx_nonce: Some(0),
        final_at: None,
        state: DepositState::Detected,
        reason: None,
        attempt: 0,
        next_attempt_at: now,
        lease_token: None,
        lease_until: None,
        valuation_at: None,
        price_scaled: None,
        price_source: None,
        credit_minor: None,
        quote: None,
        created_at: now,
        updated_at: now,
    }
}

fn transfer(deposit: &Deposit) -> TransferLog {
    TransferLog {
        tx_hash: deposit.tx_hash,
        receipt_log_index: deposit.receipt_log_index,
        log_index: deposit.log_index,
        block_number: deposit.block_number,
        block_hash: deposit.block_hash,
        block_time: deposit.block_time,
        tx_from: Address::repeat_byte(4),
        tx_nonce: 0,
        token: deposit.asset_contract,
        from: deposit.from_address,
        to: recipient(),
        amount: deposit.amount_atomic,
    }
}

fn chain(head: u64, logs: Vec<TransferLog>) -> MockChain {
    MockChain {
        head: Ok(head),
        latest_ahead: 2,
        logs: Ok(logs),
    }
}

fn context(lock: Option<StoredLock>) -> ConfirmationContext {
    ConfirmationContext {
        address: recipient(),
        lock,
        binding: accepting(None),
        delivered: None,
        delivered_rejection: None,
    }
}

/// A binding accepting the test routes' asset on chain 1, with `confirmations`.
fn accepting(confirmations: Option<Confirmations>) -> Binding {
    Binding::Revision {
        id: Uuid::nil(),
        document: crate::payment_config::Document {
            quote_creations_per_customer_per_minute: None,
            chains: vec![crate::payment_config::ChainChoice {
                chain_id: 1,
                confirmations,
                assets: vec![crate::payment_config::AssetChoice::on_defaults("pha")],
            }],
        },
    }
}

fn lock(now: u64) -> StoredLock {
    StoredLock {
        id: Uuid::new_v4(),
        route: "phala-cloud-ethereum-pha-usd".to_owned(),
        amount: AtomicAmount::new(U256::from(1_000_u64)),
        price: ScaledPrice::new(9_000_000, PRICE_SCALE).expect("lock price"),
        credit_minor: MinorAmount::new(777),
        expires_at: UnixSeconds::new(now + 300),
        terms: crate::payment_config::Terms::defaults(&route(PricingMode::Spot)),
    }
}

fn prices(now: u64) -> PriceSet {
    PriceSet {
        primary: observation("primary", 10_000_000, now),
        check: Some(observation("check", 10_000_000, now)),
        fx: Some(observation("fx", 100_000_000, now)),
    }
}

fn observation(source: &str, value: u64, at: u64) -> Observation {
    Observation {
        source: SourceId::new(source),
        price: ScaledPrice::new(value, PRICE_SCALE).expect("price"),
        observed_at: UnixSeconds::new(at),
    }
}

fn now_seconds() -> u64 {
    u64::try_from(Utc::now().timestamp()).expect("current timestamp")
}

fn assert_rejected_event(event: &OutboxEvent, deposit: &Deposit) {
    assert_eq!(event.event_type, "deposit.rejected");
    assert_eq!(event.id, event_id("deposit.rejected", deposit.id));
    assert_eq!(event.account_id, deposit.account_id);
    assert_eq!(event.livemode, deposit.livemode);
    assert_eq!(event.object, EventObject::Deposit(deposit.id));
}

fn recipient() -> Address {
    Address::repeat_byte(3)
}

fn asset() -> Address {
    Address::from_str("0x6c5bA91642F10282b576d91922Ae6448C9d52f4E").expect("fixture asset")
}
