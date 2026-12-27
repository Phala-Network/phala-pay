//! Detected-to-confirmed deposit step: both providers show the same log at the transfer's receipt
//! position, in the same block, at the route's required confirmation; then the deposit is valued.
//!
//! Each endpoint independently reads its confirmation head, receipt, transaction and header.
//! Every decision field agrees, including block time and sender nonce, before valuation.

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;

use alloy_primitives::{Address, B256, U256};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use topup_adapters::chain::evm::{
    ChainError, ChainReader, FinalizedHead, FinalizedReader, ReceiptLookup, TransferLog,
};
use topup_adapters::pricing::PriceSource;
use topup_core::deposit::{RejectReason, RetryError, StepOutcome, WaitReason};
use topup_core::identity::event_id;
use topup_core::money::{AtomicAmount, MinorAmount, PRICE_SCALE, ScaledPrice, credit};
use topup_core::route::{ChainHeads, Confirmations, RouteFile, UNIT_DECIMALS};
use topup_core::valuation::{
    LockTerms, RouteValuation, UnixSeconds, ValuationError, ValuationSource, lock_applies,
    value_deposit,
};
use uuid::Uuid;

use crate::db::{
    CanonicalEvidence, Deposit, EventObject, LockConsumption, OutboxEvent, StoredValuation,
    TransitionEffects,
};
use crate::locks::pricing::{
    PricingRuntime, PricingRuntimes, ValidatedQuote, valuation_error_code,
};
use crate::payment_config::{Binding, Resolution, Terms, required_confirmations};
use crate::pump::{Step, StepResult};
use crate::restore_mode::{DeliveredTransfer, ImportedCredit};
use crate::routes::RouteSet;

#[async_trait]
trait ConfirmationReader: Send + Sync {
    async fn header(&self, _number: u64) -> Result<(B256, DateTime<Utc>), ChainError> {
        Err(ChainError::MissingField("confirmation header"))
    }
    async fn probe(
        &self,
        confirmations: Confirmations,
    ) -> Result<(FinalizedHead, B256), ChainError>;
    async fn receipt(&self, tx: B256, position: u64) -> Result<ReceiptLookup, ChainError>;
}

#[async_trait]
impl<R> ConfirmationReader for R
where
    R: ChainReader + Send + Sync,
{
    async fn header(&self, number: u64) -> Result<(B256, DateTime<Utc>), ChainError> {
        ChainReader::header(self, number).await
    }
    async fn probe(
        &self,
        confirmations: Confirmations,
    ) -> Result<(FinalizedHead, B256), ChainError> {
        ChainReader::confirmation_probe(self, confirmations).await
    }
    async fn receipt(&self, tx: B256, position: u64) -> Result<ReceiptLookup, ChainError> {
        ChainReader::receipt_transfer(self, tx, position).await
    }
}

/// Complete independent confirmation evidence persisted with the transition that uses it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ConfirmationEvidence {
    /// The actual confirmation strategy used for these heads.
    pub policy: Confirmations,
    /// Whether fresh dual receipt evidence is at or below both finalized horizons.
    pub terminal: bool,
    /// Independently observed heads, one per endpoint.
    pub heads: [ChainHeads; 2],
    /// Complete independently decoded receipts, including status, origin and transfer.
    pub receipts: [ReceiptLookup; 2],
}

/// Transfer identity is immutable; its inclusion position may change after a reorg.
pub(crate) fn transfer_identity_matches(
    transfer: &TransferLog,
    to: Address,
    token: Address,
    from: Address,
    amount: AtomicAmount,
    origin: (Option<Address>, Option<u64>),
) -> bool {
    transfer.to == to
        && transfer.token == token
        && transfer.from == from
        && transfer.amount == amount
        && origin.0 == Some(transfer.tx_from)
        && origin.1 == Some(transfer.tx_nonce)
}

/// Whether `log` is the transfer `deposit` recorded, paid to `address`.
fn is_deposit_transfer(log: &TransferLog, deposit: &Deposit, address: Address) -> bool {
    transfer_identity_matches(
        log,
        address,
        deposit.asset_contract,
        deposit.from_address,
        deposit.amount_atomic,
        (deposit.tx_from, deposit.tx_nonce),
    )
}

struct ChainPair {
    confirmations: Confirmations,
    primary: Arc<dyn ConfirmationReader>,
    secondary: Arc<dyn ConfirmationReader>,
}

struct RouteRuntime {
    route: RouteFile,
    pricing: Arc<PricingRuntime>,
}

/// Invalid detected-step runtime configuration.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct ConfirmConfigError(String);

/// Two-provider finality, quote validation, and credit computation for detected deposits.
pub struct ConfirmStep {
    context_lookup: Arc<dyn ContextLookup>,
    routes: BTreeMap<(String, u64), RouteRuntime>,
    asset_routes: BTreeMap<(u64, Address), (String, u64)>,
    chains: BTreeMap<u64, ChainPair>,
}

impl ConfirmStep {
    /// Builds production adapters for every loaded route version and each chain's providers.
    pub fn from_routes(
        pool: PgPool,
        routes: &RouteSet,
        pricing: PricingRuntimes,
    ) -> Result<Self, ConfirmConfigError> {
        let mut runtimes = BTreeMap::new();
        for route in routes.routes() {
            let pricing = pricing
                .get(&(route.route.clone(), route.version))
                .cloned()
                .ok_or_else(|| {
                    ConfirmConfigError(format!(
                        "missing pricing runtime for route `{}` version {}",
                        route.route, route.version
                    ))
                })?;
            runtimes.insert(
                (route.route.clone(), route.version),
                RouteRuntime {
                    route: route.clone(),
                    pricing,
                },
            );
        }
        let asset_routes = routes
            .current()
            .map(|route| {
                (
                    (route.chain.chain_id, route.asset.contract),
                    (route.route.clone(), route.version),
                )
            })
            .collect();
        let mut chains = BTreeMap::new();
        for chain_id in routes.chain_ids() {
            let reader = |index| -> Result<Arc<dyn ConfirmationReader>, ConfirmConfigError> {
                let client = routes
                    .provider(chain_id, index)
                    .map_err(|error| ConfirmConfigError(error.to_string()))?;
                Ok(Arc::new(FinalizedReader::new(Arc::clone(client))))
            };
            let confirmations = routes
                .chain(chain_id)
                .ok_or_else(|| ConfirmConfigError(format!("chain {chain_id} has no route")))?
                .confirmations;
            chains.insert(
                chain_id,
                ChainPair {
                    confirmations,
                    primary: reader(0)?,
                    secondary: reader(1)?,
                },
            );
        }
        Ok(Self {
            context_lookup: Arc::new(PostgresContextLookup(pool)),
            routes: runtimes,
            asset_routes,
            chains,
        })
    }

    /// Builds a one-route step with injected chain and price adapters for tests.
    #[allow(clippy::too_many_arguments)]
    pub fn single<R1, R2>(
        pool: PgPool,
        route: RouteFile,
        primary_chain: R1,
        secondary_chain: R2,
        primary_price: Arc<dyn PriceSource>,
        check_price: Option<Arc<dyn PriceSource>>,
        fx_price: Option<Arc<dyn PriceSource>>,
    ) -> Self
    where
        R1: ChainReader + Send + Sync + 'static,
        R2: ChainReader + Send + Sync + 'static,
    {
        let chain_id = route.chain.chain_id;
        let confirmations = route.chain.confirmations;
        let asset_contract = route.asset.contract;
        let key = (route.route.clone(), route.version);
        Self {
            context_lookup: Arc::new(PostgresContextLookup(pool)),
            routes: BTreeMap::from([(
                key.clone(),
                RouteRuntime {
                    route,
                    pricing: Arc::new(PricingRuntime::injected(
                        primary_price,
                        check_price,
                        fx_price,
                    )),
                },
            )]),
            asset_routes: BTreeMap::from([((chain_id, asset_contract), key)]),
            chains: BTreeMap::from([(
                chain_id,
                ChainPair {
                    confirmations,
                    primary: Arc::new(primary_chain),
                    secondary: Arc::new(secondary_chain),
                },
            )]),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn bounded_evidence(
        &self,
        chains: &ChainPair,
        policy: Confirmations,
        deposit: &Deposit,
        address: Address,
        clock: Option<DateTime<Utc>>,
        supplied: Option<ConfirmationEvidence>,
    ) -> FinalityResult {
        let unresolved = |error: &str| {
            FinalityResult::Unresolved(
                StepOutcome::Retry {
                    error: RetryError::RpcDisagreement,
                },
                json!({"stage":"finality","error":error}),
            )
        };
        if let Some(evidence) = supplied {
            if evidence
                .receipts
                .iter()
                .filter_map(ReceiptLookup::transfer)
                .any(|log| !is_deposit_transfer(log, deposit, address))
            {
                return unresolved("supplied_confirmation_identity_changed");
            }
            return confirmed_evidence_from(
                Ok((evidence.heads[0], evidence.receipts[0].clone())),
                Ok((evidence.heads[1], evidence.receipts[1].clone())),
                policy,
                deposit,
                address,
            );
        }
        let claim = match self
            .context_lookup
            .claim_probe(deposit, policy, clock.unwrap_or_else(Utc::now))
            .await
        {
            Ok(Some(claim)) if claim.probe => claim,
            Ok(_) => return FinalityResult::Wait(json!({"stage":"finality","result":"not_due"})),
            Err(_) => {
                return FinalityResult::Retry(
                    RetryError::Transient,
                    json!({"stage":"finality","error":"read_claim_failed"}),
                );
            }
        };
        let (a, b) = tokio::join!(chains.primary.probe(policy), chains.secondary.probe(policy));
        // Successful evidence must freeze a conflicting boundary even if its peer failed.
        let successful_heads = [a.as_ref().ok(), b.as_ref().ok()]
            .map(|result| result.map(|(head, hash)| (head.number, *hash)));
        match self
            .context_lookup
            .check_boundary(deposit.chain_id, successful_heads)
            .await
        {
            Ok(true) => {}
            Ok(false) => return unresolved("finalized_checkpoint_conflict"),
            Err(_) => return unresolved("checkpoint_lookup_failed"),
        }
        let ((a, _), (b, _)) = match (a, b) {
            (Ok(a), Ok(b)) => (a, b),
            _ => return unresolved("rpc_failure"),
        };
        let (ha, hb) = (probed_heads(policy, a), probed_heads(policy, b));
        let ready =
            policy.reached(deposit.block_number, ha) && policy.reached(deposit.block_number, hb);
        let now = clock.unwrap_or_else(Utc::now);
        let anchor = match confirmation_anchor(policy, deposit, [a, b], now) {
            Ok(anchor) => anchor,
            Err(error) => return unresolved(error),
        };
        match self
            .context_lookup
            .finish_probe(deposit, claim, policy, anchor, ready, now)
            .await
        {
            Ok(true) => {}
            _ => {
                return FinalityResult::Retry(
                    RetryError::Transient,
                    json!({"stage":"finality","error":"stale_probe"}),
                );
            }
        }
        if !ready {
            return FinalityResult::Wait(
                json!({"stage":"finality","result":"not_confirmed","confirmations":policy.policy_value(),"provider_a_horizon":policy.horizon(ha),"provider_b_horizon":policy.horizon(hb)}),
            );
        }
        match self.context_lookup.reserve_receipt(deposit, claim).await {
            Ok(true) => {}
            _ => return unresolved("receipt_quota_unavailable"),
        }
        let (ra, rb) = tokio::join!(
            chains
                .primary
                .receipt(deposit.tx_hash, deposit.receipt_log_index),
            chains
                .secondary
                .receipt(deposit.tx_hash, deposit.receipt_log_index)
        );
        let read_evidence = match (&ra, &rb) {
            (Ok(a), Ok(b)) => match serde_json::to_value(ConfirmationEvidence {
                policy,
                terminal: false,
                heads: [ha, hb],
                receipts: [a.clone(), b.clone()],
            }) {
                Ok(evidence) => Some(evidence),
                Err(error) => {
                    tracing::error!(%error,"confirmation read evidence serialization failed");
                    return unresolved("evidence_serialization_failed");
                }
            },
            _ => None,
        };
        let result = confirmed_evidence_from(
            ra.map(|r| (ha, r)),
            rb.map(|r| (hb, r)),
            policy,
            deposit,
            address,
        );
        let mut result = match result {
            FinalityResult::Ready { ref log, .. }
                if log.block_number != deposit.block_number
                    || log.block_time != deposit.block_time
                    || log.block_hash != deposit.block_hash
                    || log.log_index != deposit.log_index
                    || !is_deposit_transfer(log, deposit, address) =>
            {
                unresolved("confirmation_evidence_changed")
            }
            FinalityResult::Wait(_) => unresolved("receipt_not_confirmed"),
            FinalityResult::Retry(_, _) => unresolved("rpc_disagreement"),
            other => other,
        };
        if let FinalityResult::Unresolved(_, evidence) = &mut result {
            evidence["confirmation_read"] =
                read_evidence.unwrap_or_else(|| json!({"error":"incomplete_rpc_evidence"}));
        }
        result
    }

    /// The route of the transfer the providers agree on: the deposit's own for its recorded
    /// token, otherwise the current route of the canonical token, if any.
    fn selected_route<'s>(
        &'s self,
        deposit: &'s Deposit,
        canonical: &TransferLog,
    ) -> Option<(&'s String, u64)> {
        if canonical.token == deposit.asset_contract {
            deposit.route.as_ref().zip(deposit.route_version)
        } else {
            self.asset_routes
                .get(&(deposit.chain_id, canonical.token))
                .map(|(name, version)| (name, *version))
        }
    }

    async fn execute(&self, deposit: &Deposit, deadline: tokio::time::Instant) -> StepResult {
        self.execute_with_clock(deposit, deadline, None, None).await
    }

    async fn execute_with_clock(
        &self,
        deposit: &Deposit,
        deadline: tokio::time::Instant,
        clock: Option<DateTime<Utc>>,
        supplied: Option<ConfirmationEvidence>,
    ) -> StepResult {
        self.confirm_and_value(deposit, deadline, clock, supplied)
            .await
            .unwrap_or_else(|stop| *stop)
    }

    /// Confirms the deposit's transfer on both providers, then values it.
    async fn confirm_and_value(
        &self,
        deposit: &Deposit,
        deadline: tokio::time::Instant,
        clock: Option<DateTime<Utc>>,
        supplied: Option<ConfirmationEvidence>,
    ) -> Result<StepResult, Stop> {
        let context = self
            .load_context(deposit, deposit.route.as_deref(), deposit.block_time)
            .await?;
        let Some(chains) = self.chains.get(&deposit.chain_id) else {
            return Err(stop(
                RetryError::InvariantViolation,
                json!({"stage": "chain", "error": "missing_chain"}),
            ));
        };

        let supplied = match supplied {
            Some(evidence) => Some(evidence),
            None => self
                .context_lookup
                .terminal_evidence(deposit.id)
                .await
                .map_err(|_| {
                    stop(
                        RetryError::Transient,
                        json!({"stage":"finality","error":"cached_evidence_invalid"}),
                    )
                })?,
        };
        // Held settings still wait for reconfirmation, but supplied or cached terminal
        // evidence must be validated and retained in this claim before that business wait.
        let settings_held = matches!(context.binding, Binding::Pending { .. })
            && context.delivered.is_none()
            && context.delivered_rejection.is_none();
        if settings_held && supplied.is_none() {
            return Ok(settings_unconfirmed(TransitionEffects::default()));
        }
        let confirmations = context.required_confirmations(
            chains.confirmations,
            deposit.chain_id,
            deposit.route.as_deref(),
        );
        let (supplied, hint_supplied) = match supplied {
            Some(evidence) => (Some(evidence), false),
            None => {
                let hinted = self
                    .hinted_evidence(chains, confirmations, deposit, context.address)
                    .await?;
                let hint_supplied = hinted.is_some();
                (hinted, hint_supplied)
            }
        };

        let (canonical, mut is_final, mut complete_evidence) = match self
            .bounded_evidence(
                chains,
                confirmations,
                deposit,
                context.address,
                clock,
                supplied,
            )
            .await
        {
            FinalityResult::Ready {
                log,
                is_final,
                evidence,
            } => (*log, is_final, *evidence),
            FinalityResult::Unresolved(outcome, evidence) => {
                let mut result = StepResult::new(outcome, evidence);
                result.effects.first_unresolved = true;
                return Ok(result);
            }
            FinalityResult::Wait(evidence) => {
                return Ok(confirmation_wait(confirmations, evidence));
            }
            FinalityResult::Retry(error, evidence) => return Err(stop(error, evidence)),
        };
        if hint_supplied {
            is_final = false;
            complete_evidence.terminal = false;
            for heads in &mut complete_evidence.heads {
                heads.finalized = 0;
            }
        }
        let selected_route = self.selected_route(deposit, &canonical);
        let selected_name = selected_route.map(|(name, _)| name.as_str());
        let context = self
            .load_context(deposit, selected_name, canonical.block_time)
            .await?;
        // The receipt corrected the token: the requirement is that of the corrected facts, so a
        // payment now of the quote's asset is held to the quote's stricter confirmation.
        let corrected =
            context.required_confirmations(chains.confirmations, deposit.chain_id, selected_name);
        if corrected.stricter(confirmations) != confirmations && !is_final {
            let mut result = stop(
                RetryError::RpcDisagreement,
                json!({"stage":"finality","error":"corrected_confirmation_requirement"}),
            );
            result.effects.first_unresolved = true;
            return Err(result);
        }
        let effects = TransitionEffects {
            canonical_evidence: canonical_effect(deposit, &canonical, selected_route),
            mark_final: is_final,
            dual_verified: true,
            confirmation_evidence: match serde_json::to_value(complete_evidence) {
                Ok(evidence) => Some(evidence),
                Err(error) => {
                    tracing::error!(%error, "confirmation evidence serialization failed");
                    return Err(stop(
                        RetryError::InvariantViolation,
                        json!({"error":"evidence_serialization_failed"}),
                    ));
                }
            },
            ..TransitionEffects::default()
        };
        if settings_held {
            return Ok(settings_unconfirmed(effects));
        }
        let effects = delivered_outcome(deposit, &canonical, &context, effects)?;

        let Some((route_name, route_version)) = selected_route else {
            return Ok(rejected_result(
                deposit,
                RejectReason::UnsupportedAsset,
                json!({
                    "stage": "route",
                    "result": "unsupported_asset",
                    "providers": provider_evidence(&canonical),
                }),
                effects,
            ));
        };
        let Some(runtime) = self.routes.get(&(route_name.clone(), route_version)) else {
            return Ok(retry(
                RetryError::InvariantViolation,
                json!({"stage": "route", "error": "unknown_route_version"}),
                effects,
            ));
        };
        let (governing, effects) =
            governing_terms(deposit, &canonical, &context, &runtime.route, effects)?;

        let valuation_at = Utc::now();
        let quote = match runtime.pricing.fetch_fresh(&runtime.route, deadline).await {
            Ok(quote) => quote,
            Err(evidence) => {
                return Ok(retry(
                    RetryError::PriceUnavailable,
                    evidence.into(),
                    effects,
                ));
            }
        };
        Ok(valued(
            deposit,
            &canonical,
            &runtime.route,
            &governing,
            (valuation_at, &quote),
            effects,
        ))
    }

    async fn load_context(
        &self,
        deposit: &Deposit,
        route: Option<&str>,
        block_time: DateTime<Utc>,
    ) -> Result<ConfirmationContext, Stop> {
        self.context_lookup
            .load(deposit.address_id, deposit.id, route, block_time)
            .await
            .map_err(|error| Box::new(context_failure(&error)))
    }

    /// The evidence a transaction hint left on the deposit, while both providers still have its
    /// block; any other is cleared.
    async fn hinted_evidence(
        &self,
        chains: &ChainPair,
        confirmations: Confirmations,
        deposit: &Deposit,
        address: Address,
    ) -> Result<Option<ConfirmationEvidence>, Stop> {
        let failed = |error: &str| {
            stop(
                RetryError::Transient,
                json!({"stage":"finality","error":error}),
            )
        };
        let Some(cached) = self
            .context_lookup
            .hint_evidence(deposit.id)
            .await
            .map_err(|_| failed("hint_evidence_load_failed"))?
        else {
            return Ok(None);
        };
        let proof = serde_json::from_value::<ConfirmationEvidence>(cached)
            .ok()
            .filter(|proof| hint_confirms(proof, confirmations, deposit, address));
        if proof.is_some() {
            let (a, b) = tokio::join!(
                chains.primary.header(deposit.block_number),
                chains.secondary.header(deposit.block_number)
            );
            if matches!((a,b), (Ok(a),Ok(b)) if a == b && a == (deposit.block_hash, deposit.block_time))
            {
                return Ok(proof);
            }
        }
        self.context_lookup
            .clear_hint_evidence(deposit.id)
            .await
            .map_err(|_| failed("hint_evidence_clear_failed"))?;
        Ok(None)
    }
}

/// The end of a run before its deposit is valued: the result to record.
type Stop = Box<StepResult>;

/// A retry without effects.
fn stop(error: RetryError, evidence: Value) -> Stop {
    Box::new(retry(error, evidence, TransitionEffects::default()))
}

/// The one head a probe read, as the horizon `policy` is evaluated on.
fn probed_heads(policy: Confirmations, head: FinalizedHead) -> ChainHeads {
    match policy {
        Confirmations::Depth(_) => ChainHeads {
            latest: Some(head.number),
            ..ChainHeads::default()
        },
        Confirmations::Safe => ChainHeads {
            safe: Some(head.number),
            ..ChainHeads::default()
        },
        Confirmations::Finalized => ChainHeads {
            finalized: head.number,
            ..ChainHeads::default()
        },
    }
}

/// When the deposit is expected to reach `policy`: for a depth, the earlier of the providers'
/// estimates from their `heads`, and otherwise `now`.
fn confirmation_anchor(
    policy: Confirmations,
    deposit: &Deposit,
    heads: [FinalizedHead; 2],
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, &'static str> {
    let Confirmations::Depth(depth) = policy else {
        return Ok(now);
    };
    let required = deposit
        .block_number
        .checked_add(depth)
        .and_then(|b| b.checked_sub(1))
        .ok_or("invalid_depth_height")?;
    let block = topup_core::route::block_millis(deposit.chain_id);
    let estimate = |head: FinalizedHead| -> Option<DateTime<Utc>> {
        if head.number >= required {
            return Some(now);
        }
        let delay = required.checked_sub(head.number)?.checked_mul(block)?;
        head.time
            .checked_add_signed(chrono::Duration::try_milliseconds(
                i64::try_from(delay).ok()?,
            )?)
    };
    let (Some(ea), Some(eb)) = (estimate(heads[0]), estimate(heads[1])) else {
        return Err("invalid_depth_time");
    };
    Ok(now.max(ea.min(eb)))
}

/// Whether a hint's cached evidence, never final, confirms exactly the recorded transfer.
fn hint_confirms(
    proof: &ConfirmationEvidence,
    confirmations: Confirmations,
    deposit: &Deposit,
    address: Address,
) -> bool {
    confirmations != Confirmations::Finalized
        && !proof.terminal
        && proof.heads.iter().all(|head| head.finalized == 0)
        && proof.receipts[0] == proof.receipts[1]
        && proof
            .receipts
            .iter()
            .zip(proof.heads)
            .all(|(receipt, heads)| {
                matches!(receipt, ReceiptLookup::Included { status: true, .. })
                    && receipt.transfer().is_some_and(|log| {
                        log.tx_hash == deposit.tx_hash
                            && log.receipt_log_index == deposit.receipt_log_index
                            && log.log_index == deposit.log_index
                            && log.block_number == deposit.block_number
                            && log.block_hash == deposit.block_hash
                            && log.block_time == deposit.block_time
                            && confirmations.reached(log.block_number, heads)
                            && is_deposit_transfer(log, deposit, address)
                    })
            })
}

/// Stops with what the merchant was told of the deposit before a restore, which stands, or
/// returns `effects` when it was told nothing.
fn delivered_outcome(
    deposit: &Deposit,
    canonical: &TransferLog,
    context: &ConfirmationContext,
    effects: TransitionEffects,
) -> Result<TransitionEffects, Stop> {
    // After a restore, the credit the merchant was told for this deposit stands: a settled
    // amount is immutable. A delivered transfer that is not the chain's holds the deposit
    // until the operator discards the delivered credit (deploy/runbooks/restore.md).
    if let Some(delivered) = &context.delivered {
        if let Some(field) = delivered.contradiction(deposit, canonical) {
            return Err(Box::new(retry(
                RetryError::InvariantViolation,
                json!({
                    "stage": "restore",
                    "error": "delivered_event_contradicts_chain",
                    "event": crate::ids::format(crate::ids::EVENT, delivered.event_id),
                    "field": field,
                    "providers": provider_evidence(canonical),
                }),
                effects,
            )));
        }
        return Err(Box::new(carried_forward(
            deposit, canonical, context, delivered, effects,
        )));
    }
    // A rejection the merchant was told before a restore stands: no later policy check
    // rewrites it (docs/design/payment-settings.md §11).
    if let Some(rejection) = &context.delivered_rejection {
        if let Some(field) = rejection.transfer.contradiction(deposit, canonical) {
            return Err(Box::new(retry(
                RetryError::InvariantViolation,
                json!({
                    "stage": "restore",
                    "error": "delivered_event_contradicts_chain",
                    "event": crate::ids::format(
                        crate::ids::EVENT,
                        event_id("deposit.rejected", deposit.id),
                    ),
                    "field": field,
                    "providers": provider_evidence(canonical),
                }),
                effects,
            )));
        }
        return Err(Box::new(rejected_result(
            deposit,
            rejection.reason,
            json!({
                "stage": "restore",
                "result": "delivered_rejection",
                "reason": rejection.reason.code(),
                "providers": provider_evidence(canonical),
            }),
            effects,
        )));
    }
    Ok(effects)
}

/// The terms that govern a payment, and the quote whose price it takes.
struct Governing {
    terms: Terms,
    lock: Option<(Uuid, LockTerms)>,
    /// Which terms they are, for the transition's evidence.
    basis: Value,
}

/// The terms the payment is valued and accepted under; stops while the settings it is bound to
/// are held, and when they do not accept the asset.
fn governing_terms(
    deposit: &Deposit,
    canonical: &TransferLog,
    context: &ConfirmationContext,
    route: &RouteFile,
    effects: TransitionEffects,
) -> Result<(Governing, TransitionEffects), Stop> {
    // A valid payment in a quote's window is governed by the terms the quote was issued
    // with; every other payment by the payment settings the deposit is bound to (design §8).
    let quote_lock = context
        .lock
        .as_ref()
        .filter(|lock| lock.route == route.route)
        .and_then(|lock| {
            Some((
                lock.id,
                LockTerms {
                    asset: canonical.token,
                    amount: lock.amount,
                    price: lock.price,
                    credit_minor: lock.credit_minor,
                    expires_at: lock.expires_at,
                    block_time: unix_seconds(canonical.block_time)?,
                },
                lock.terms,
            ))
        })
        .filter(|(_, lock, terms)| {
            lock_applies(
                canonical.amount,
                &RouteValuation {
                    asset: &route.asset,
                    min_credit_minor: terms.min_amount,
                    lock_tolerance_bps: terms.quote_tolerance_bps,
                },
                lock,
            )
        });
    if let Some((id, lock, terms)) = quote_lock {
        let governing = Governing {
            terms,
            lock: Some((id, lock)),
            basis: json!({"quote_terms": true}),
        };
        return Ok((governing, effects));
    }
    let revision = match &context.binding {
        Binding::Revision { id, .. } => *id,
        Binding::Pending { .. } => return Err(Box::new(settings_unconfirmed(effects))),
    };
    let basis = json!({"revision": crate::ids::format("psrev_", revision)});
    match context.binding.resolve(route) {
        Some(Resolution::Accepted(terms)) => Ok((
            Governing {
                terms,
                lock: None,
                basis,
            },
            effects,
        )),
        resolution => Err(Box::new(rejected_result(
            deposit,
            RejectReason::AssetNotAccepted,
            json!({
                "stage": "payment_settings",
                "result": "asset_not_accepted",
                "basis": basis,
                "disabled": match resolution {
                    Some(Resolution::Disabled(reason)) => Some(reason),
                    _ => None,
                },
                "providers": provider_evidence(canonical),
            }),
            effects,
        ))),
    }
}

/// Values the confirmed payment with the `quote` fetched at `valuation_at`: it advances with its
/// credit, or is rejected below the minimum or out of range.
fn valued(
    deposit: &Deposit,
    canonical: &TransferLog,
    route: &RouteFile,
    governing: &Governing,
    (valuation_at, quote): (DateTime<Utc>, &ValidatedQuote),
    mut effects: TransitionEffects,
) -> StepResult {
    let valuation = value_deposit(
        canonical.amount,
        quote.price,
        &RouteValuation {
            asset: &route.asset,
            min_credit_minor: governing.terms.min_amount,
            lock_tolerance_bps: governing.terms.quote_tolerance_bps,
        },
        governing.lock.as_ref().map(|(_, lock)| lock),
    );
    let valuation = match valuation {
        Ok(valuation) => valuation,
        Err(ValuationError::BelowMinimum) => {
            let computed = credit(
                canonical.amount,
                quote.price,
                route.asset.decimals,
                UNIT_DECIMALS,
            );
            let Ok(credit_minor) = computed else {
                return reject_out_of_range(deposit, effects, quote);
            };
            effects.valuation = Some(stored_valuation(
                valuation_at,
                quote.price,
                ValuationSource::Spot,
                credit_minor,
                quote.evidence.clone(),
            ));
            return rejected_result(
                deposit,
                RejectReason::BelowMinimum,
                json!({
                    "stage": "valuation",
                    "result": "below_minimum",
                    "providers": provider_evidence(canonical),
                    "quote": quote.evidence,
                }),
                effects,
            );
        }
        Err(ValuationError::ArithmeticOutOfRange | ValuationError::Credit(_)) => {
            return reject_out_of_range(deposit, effects, quote);
        }
        Err(error) => {
            return retry(
                RetryError::PriceUnavailable,
                json!({
                    "stage": "valuation",
                    "error": valuation_error_code(&error),
                    "quote": quote.evidence,
                }),
                effects,
            );
        }
    };
    if valuation.source == ValuationSource::Lock
        && let Some((quote_id, _)) = &governing.lock
    {
        effects.lock_consumption = Some(LockConsumption {
            quote_id: *quote_id,
            block_time: canonical.block_time,
            idempotent: false,
        });
    }
    effects.valuation = Some(stored_valuation(
        valuation_at,
        valuation.price,
        valuation.source,
        valuation.credit_minor,
        quote.evidence.clone(),
    ));
    StepResult {
        outcome: StepOutcome::Advance,
        evidence: json!({
            "stage": "confirmed",
            "providers": provider_evidence(canonical),
            "corrected": effects.canonical_evidence.is_some(),
            "terms": governing.basis,
            "quote": quote.evidence,
            "valuation": {
                "price_scaled": valuation.price.value().to_string(),
                "price_source": valuation_source_code(valuation.source),
                "credit_minor": valuation.credit_minor.value().to_string(),
                "valuation_at": valuation_at,
            },
        }),
        events: Vec::new(),
        effects,
    }
}

/// Values the deposit at the credit a delivered event told the merchant, and consumes the quote it
/// paid when that credit was the quote's.
fn carried_forward(
    _deposit: &Deposit,
    canonical: &TransferLog,
    context: &ConfirmationContext,
    delivered: &ImportedCredit,
    mut effects: TransitionEffects,
) -> StepResult {
    let credit = &delivered.credit;
    let event = crate::ids::format(crate::ids::EVENT, delivered.event_id);
    if credit.source == ValuationSource::Lock
        && let Some(lock) = &context.lock
    {
        effects.lock_consumption = Some(LockConsumption {
            quote_id: lock.id,
            block_time: canonical.block_time,
            idempotent: false,
        });
    }
    effects.valuation = Some(stored_valuation(
        credit.valuation_at,
        credit.price,
        credit.source,
        credit.credit_minor,
        json!({"source": "delivered_event", "event": event}),
    ));
    StepResult {
        outcome: StepOutcome::Advance,
        evidence: json!({
            "stage": "confirmed",
            "providers": provider_evidence(canonical),
            "corrected": effects.canonical_evidence.is_some(),
            "valuation": {
                "price_scaled": credit.price.value().to_string(),
                "price_source": valuation_source_code(credit.source),
                "credit_minor": credit.credit_minor.value().to_string(),
                "valuation_at": credit.valuation_at,
                "delivered_event": event,
            },
        }),
        events: Vec::new(),
        effects,
    }
}

#[async_trait]
impl Step for ConfirmStep {
    async fn run(&self, deposit: &Deposit) -> StepResult {
        self.execute(
            deposit,
            tokio::time::Instant::now() + crate::pump::STEP_TIMEOUT,
        )
        .await
    }
    async fn run_with_clock(
        &self,
        deposit: &Deposit,
        deadline: tokio::time::Instant,
        clock: Option<DateTime<Utc>>,
    ) -> StepResult {
        self.execute_with_clock(deposit, deadline, clock, None)
            .await
    }
    async fn run_with_final_evidence(
        &self,
        deposit: &Deposit,
        evidence: ConfirmationEvidence,
        deadline: tokio::time::Instant,
        now: DateTime<Utc>,
    ) -> StepResult {
        self.execute_with_clock(deposit, deadline, Some(now), Some(evidence))
            .await
    }
    async fn run_with_deadline(
        &self,
        deposit: &Deposit,
        deadline: tokio::time::Instant,
    ) -> StepResult {
        self.execute(deposit, deadline).await
    }
}

#[derive(Clone)]
struct ConfirmationContext {
    address: Address,
    lock: Option<StoredLock>,
    /// The payment settings the deposit is bound to.
    binding: Binding,
    /// The credit a delivered event imported after a restore told the merchant.
    delivered: Option<ImportedCredit>,
    /// The rejection a delivered `deposit.rejected` imported after a restore told the merchant.
    delivered_rejection: Option<DeliveredRejection>,
}

impl ConfirmationContext {
    /// The stricter of the chain's current `floor`, the confirmation the deposit's binding
    /// requires, and, for a payment of a quote's asset (`route`) to its address, the quote's
    /// (design §7): which of the two governs is known only once the deposit is confirmed.
    fn required_confirmations(
        &self,
        floor: Confirmations,
        chain_id: u64,
        route: Option<&str>,
    ) -> Confirmations {
        let quoted = self
            .lock
            .as_ref()
            .filter(|lock| route == Some(lock.route.as_str()))
            .map(|lock| lock.terms.confirmations);
        required_confirmations(
            floor,
            self.binding
                .confirmations(chain_id)
                .into_iter()
                .chain(quoted),
        )
    }
}

/// A delivered `deposit.rejected` of the deposit, imported after a restore.
#[derive(Clone)]
struct DeliveredRejection {
    reason: RejectReason,
    /// The transfer the delivery names, checked as a delivered credit's is.
    transfer: DeliveredTransfer,
}

#[derive(Clone)]
struct StoredLock {
    id: Uuid,
    route: String,
    amount: AtomicAmount,
    price: ScaledPrice,
    credit_minor: MinorAmount,
    expires_at: UnixSeconds,
    /// The terms the quote was issued with.
    terms: Terms,
}

fn settings_unconfirmed(effects: TransitionEffects) -> StepResult {
    let mut result = StepResult::new(
        StepOutcome::Wait {
            reason: WaitReason::SettingsUnconfirmed,
        },
        json!({"stage": "payment_settings", "result": "awaiting_reconfirmation"}),
    );
    result.effects = effects;
    result
}

#[async_trait]
trait ContextLookup: Send + Sync {
    async fn hint_evidence(&self, _id: Uuid) -> Result<Option<Value>, sqlx::Error> {
        Ok(None)
    }
    async fn clear_hint_evidence(&self, _id: Uuid) -> Result<(), sqlx::Error> {
        Ok(())
    }
    async fn terminal_evidence(
        &self,
        _id: Uuid,
    ) -> Result<Option<ConfirmationEvidence>, sqlx::Error> {
        Ok(None)
    }
    async fn check_boundary(
        &self,
        _chain: u64,
        _heads: [Option<(u64, B256)>; 2],
    ) -> Result<bool, sqlx::Error> {
        Ok(true)
    }
    async fn claim_probe(
        &self,
        deposit: &Deposit,
        policy: Confirmations,
        now: DateTime<Utc>,
    ) -> Result<Option<crate::db::confirmation::ReadClaim>, sqlx::Error>;
    async fn reserve_receipt(
        &self,
        deposit: &Deposit,
        claim: crate::db::confirmation::ReadClaim,
    ) -> Result<bool, sqlx::Error>;
    async fn finish_probe(
        &self,
        deposit: &Deposit,
        claim: crate::db::confirmation::ReadClaim,
        policy: Confirmations,
        anchor: DateTime<Utc>,
        ready: bool,
        now: DateTime<Utc>,
    ) -> Result<bool, sqlx::Error>;
    async fn load(
        &self,
        address_id: Uuid,
        deposit_id: Uuid,
        route: Option<&str>,
        block_time: DateTime<Utc>,
    ) -> Result<ConfirmationContext, sqlx::Error>;
}

struct PostgresContextLookup(PgPool);

#[async_trait]
impl ContextLookup for PostgresContextLookup {
    async fn hint_evidence(&self, id: Uuid) -> Result<Option<Value>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT hint_confirmation_evidence FROM deposits WHERE id=$1 AND state='detected'",
        )
        .bind(id)
        .fetch_optional(&self.0)
        .await
        .map(Option::flatten)
    }
    async fn clear_hint_evidence(&self, id: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE deposits SET hint_confirmation_evidence=NULL WHERE id=$1")
            .bind(id)
            .execute(&self.0)
            .await?;
        Ok(())
    }
    async fn terminal_evidence(
        &self,
        id: Uuid,
    ) -> Result<Option<ConfirmationEvidence>, sqlx::Error> {
        let evidence: Option<Value> =
            sqlx::query_scalar("SELECT confirmation_terminal_evidence($1)")
                .bind(id)
                .fetch_one(&self.0)
                .await?;
        evidence
            .map(|value| {
                serde_json::from_value(value).map_err(|error| sqlx::Error::Decode(error.into()))
            })
            .transpose()
    }
    async fn check_boundary(
        &self,
        chain: u64,
        heads: [Option<(u64, B256)>; 2],
    ) -> Result<bool, sqlx::Error> {
        let (checkpoint, coverage) = tokio::try_join!(
            crate::db::chain_reads::checkpoint(&self.0, chain),
            crate::db::chain_reads::coverage(&self.0, chain)
        )?;
        for boundary in checkpoint.into_iter().chain(coverage) {
            if heads
                .iter()
                .flatten()
                .any(|(number, hash)| *number == boundary.number && *hash != boundary.hash)
            {
                crate::db::chain_reads::freeze(&self.0, chain, "finalized_checkpoint_conflict")
                    .await?;
                tracing::error!(
                    tags.alert = "TopupFinalizedCheckpointConflict",
                    chain_id = chain,
                    "stored confirmation boundary hash changed; chain frozen"
                );
                return Ok(false);
            }
        }
        Ok(true)
    }
    async fn claim_probe(
        &self,
        deposit: &Deposit,
        policy: Confirmations,
        now: DateTime<Utc>,
    ) -> Result<Option<crate::db::confirmation::ReadClaim>, sqlx::Error> {
        let token = deposit.lease_token.ok_or_else(|| {
            sqlx::Error::Protocol("confirmation requires a processing lease".into())
        })?;
        crate::db::confirmation::claim_read(
            &self.0,
            deposit.id,
            token,
            crate::db::confirmation::Reader::Confirm(policy),
            now,
        )
        .await
    }
    async fn reserve_receipt(
        &self,
        deposit: &Deposit,
        claim: crate::db::confirmation::ReadClaim,
    ) -> Result<bool, sqlx::Error> {
        let token = deposit.lease_token.ok_or_else(|| {
            sqlx::Error::Protocol("confirmation requires a processing lease".into())
        })?;
        crate::db::confirmation::reserve_receipt(&self.0, deposit.id, token, claim.version).await
    }
    async fn finish_probe(
        &self,
        deposit: &Deposit,
        claim: crate::db::confirmation::ReadClaim,
        policy: Confirmations,
        anchor: DateTime<Utc>,
        ready: bool,
        now: DateTime<Utc>,
    ) -> Result<bool, sqlx::Error> {
        let token = deposit.lease_token.ok_or_else(|| {
            sqlx::Error::Protocol("confirmation requires a processing lease".into())
        })?;
        crate::db::confirmation::finish_probe(
            &self.0, deposit.id, token, claim, policy, anchor, ready, now,
        )
        .await
    }
    async fn load(
        &self,
        address_id: Uuid,
        deposit_id: Uuid,
        route: Option<&str>,
        block_time: DateTime<Utc>,
    ) -> Result<ConfirmationContext, sqlx::Error> {
        load_context(&self.0, address_id, deposit_id, route, block_time).await
    }
}

fn context_failure(error: &sqlx::Error) -> StepResult {
    let overlap =
        matches!(error, sqlx::Error::Protocol(message) if message == "overlapping quote windows");
    if overlap {
        tracing::error!(tags.alert = "TopupQuoteWindowOverlap", %error, "quote windows overlap");
    } else {
        tracing::error!(%error, "confirm context load failed");
    }
    retry(
        if overlap {
            RetryError::InvariantViolation
        } else {
            RetryError::Transient
        },
        json!({"stage":"context", "error": if overlap { "overlapping_quote_windows" } else { "database" }}),
        TransitionEffects::default(),
    )
}

async fn load_context(
    pool: &PgPool,
    address_id: Uuid,
    deposit_id: Uuid,
    route: Option<&str>,
    block_time: DateTime<Utc>,
) -> Result<ConfirmationContext, sqlx::Error> {
    let rows = sqlx::query(
        r#"
        SELECT address.address, quote.id AS quote_id, quote.terms,
               quote.route, quote.amount_atomic::text AS amount_atomic,
               quote.price_scaled::text AS price_scaled,
               quote.credit_minor::text AS credit_minor,
               quote.expires_at, quote.consumed_by, quote.status AS lock_status
        FROM addresses AS address
        LEFT JOIN quotes AS quote ON quote.address_id = address.id AND quote.route = $2
          AND quote.status IN ('open', 'expired') AND quote.consumed_by IS NULL
          AND quote.window_start < $3 AND $3 <= quote.expires_at
        WHERE address.id = $1
        "#,
    )
    .bind(address_id)
    .bind(route)
    .bind(block_time)
    .fetch_all(pool)
    .await?;
    if rows.len() > 1 {
        return Err(sqlx::Error::Protocol("overlapping quote windows".into()));
    }
    let row = rows.into_iter().next().ok_or(sqlx::Error::RowNotFound)?;
    let address_text: String = row.try_get("address")?;
    let address = Address::from_str(&address_text)
        .map_err(|error| sqlx::Error::Decode(format!("invalid address: {error}").into()))?;
    let consumed_by: Option<Uuid> = row.try_get("consumed_by")?;
    let lock_status: Option<String> = row.try_get("lock_status")?;
    let lock = if consumed_by.is_none()
        && matches!(lock_status.as_deref(), Some("open" | "expired"))
    {
        let route: Option<String> = row.try_get("route")?;
        let amount: Option<String> = row.try_get("amount_atomic")?;
        let price: Option<String> = row.try_get("price_scaled")?;
        let credit_minor: Option<String> = row.try_get("credit_minor")?;
        let expires_at: Option<DateTime<Utc>> = row.try_get("expires_at")?;
        Some(StoredLock {
            id: row.try_get("quote_id")?,
            route: route.ok_or_else(|| sqlx::Error::Decode("lock route is missing".into()))?,
            amount: AtomicAmount::new(
                U256::from_str(
                    amount
                        .as_deref()
                        .ok_or_else(|| sqlx::Error::Decode("lock amount is missing".into()))?,
                )
                .map_err(|error| sqlx::Error::Decode(error.to_string().into()))?,
            ),
            price: ScaledPrice::new(
                price
                    .as_deref()
                    .ok_or_else(|| sqlx::Error::Decode("lock price is missing".into()))?
                    .parse::<u64>()
                    .map_err(|error| sqlx::Error::Decode(error.to_string().into()))?,
                PRICE_SCALE,
            )
            .map_err(|error| sqlx::Error::Decode(error.to_string().into()))?,
            credit_minor: MinorAmount::new(
                credit_minor
                    .as_deref()
                    .ok_or_else(|| sqlx::Error::Decode("lock credit is missing".into()))?
                    .parse::<u64>()
                    .map_err(|error| sqlx::Error::Decode(error.to_string().into()))?,
            ),
            expires_at: unix_seconds(
                expires_at.ok_or_else(|| sqlx::Error::Decode("lock expiry is missing".into()))?,
            )
            .ok_or_else(|| sqlx::Error::Decode("lock expiry is invalid".into()))?,
            terms: row
                .try_get::<Option<sqlx::types::Json<Terms>>, _>("terms")?
                .ok_or_else(|| sqlx::Error::Decode("lock terms are missing".into()))?
                .0,
        })
    } else {
        None
    };
    let mut connection = pool.acquire().await?;
    Ok(ConfirmationContext {
        address,
        lock,
        binding: crate::payment_config::deposit_binding(&mut connection, deposit_id).await?,
        delivered: crate::restore_mode::imported_credit(pool, deposit_id).await?,
        delivered_rejection: delivered_rejection(&mut connection, deposit_id).await?,
    })
}

/// The rejection of an imported delivered `deposit.rejected` of `deposit_id`, if any.
async fn delivered_rejection(
    connection: &mut sqlx::PgConnection,
    deposit_id: Uuid,
) -> Result<Option<DeliveredRejection>, sqlx::Error> {
    let row: Option<(Uuid, bool, Value)> = sqlx::query_as(
        "SELECT event.account_id, event.livemode, event.data -> 'object' \
         FROM events AS event \
         JOIN restore_delivered_events AS delivered ON delivered.event_id = event.id \
         WHERE event.id = $1",
    )
    .bind(event_id("deposit.rejected", deposit_id))
    .fetch_optional(connection)
    .await?;
    let Some((account_id, livemode, object)) = row else {
        return Ok(None);
    };
    let invalid = || sqlx::Error::Decode("a delivered deposit.rejected is invalid".into());
    let text = |field: &str| {
        object
            .get(field)
            .and_then(Value::as_str)
            .ok_or_else(invalid)
    };
    let address = |field: &str| Address::from_str(text(field)?).map_err(|_| invalid());
    Ok(Some(DeliveredRejection {
        reason: crate::db::parse_reason(object.get("rejection_reason").and_then(Value::as_str))?
            .ok_or_else(invalid)?,
        transfer: DeliveredTransfer {
            account_id,
            livemode,
            chain_id: object
                .get("chain_id")
                .and_then(Value::as_u64)
                .ok_or_else(invalid)?,
            tx_hash: B256::from_str(text("tx_hash")?).map_err(|_| invalid())?,
            address: address("address")?,
            asset_contract: address("asset_contract")?,
            from_address: address("from_address")?,
            amount_atomic: AtomicAmount::new(
                U256::from_str(text("amount_atomic")?).map_err(|_| invalid())?,
            ),
        },
    }))
}

/// A deposit short of `confirmations`.
fn confirmation_wait(confirmations: Confirmations, evidence: Value) -> StepResult {
    let reason = if confirmations == Confirmations::Finalized {
        WaitReason::Finality
    } else {
        WaitReason::Confirmations
    };
    StepResult::new(StepOutcome::Wait { reason }, evidence)
}

enum FinalityResult {
    Ready {
        log: Box<TransferLog>,
        is_final: bool,
        evidence: Box<ConfirmationEvidence>,
    },
    Wait(Value),
    Retry(RetryError, Value),
    Unresolved(StepOutcome, Value),
}

fn receipt_block(lookup: &ReceiptLookup) -> Option<u64> {
    match lookup {
        ReceiptLookup::Missing => None,
        ReceiptLookup::Included { block_number, .. } => Some(*block_number),
    }
}

/// Reads the transfer at the deposit's receipt position on both providers and returns it once
/// both show the same log in the same block and the block has reached the route's confirmation
/// on both. The block is final too when both providers' `finalized` covers it.
fn confirmed_evidence_from(
    primary: Result<(ChainHeads, ReceiptLookup), ChainError>,
    secondary: Result<(ChainHeads, ReceiptLookup), ChainError>,
    confirmations: Confirmations,
    deposit: &Deposit,
    address: Address,
) -> FinalityResult {
    let (primary_heads, primary_receipt) = match primary {
        Ok((h, r)) => (Ok(h), Ok(r)),
        Err(e) => (Err(e.clone()), Err(e)),
    };
    let (secondary_heads, secondary_receipt) = match secondary {
        Ok((h, r)) => (Ok(h), Ok(r)),
        Err(e) => (Err(e.clone()), Err(e)),
    };
    let (primary_heads, secondary_heads, primary_receipt, secondary_receipt) = match (
        primary_heads,
        secondary_heads,
        primary_receipt,
        secondary_receipt,
    ) {
        (Ok(primary_heads), Ok(secondary_heads), Ok(primary), Ok(secondary)) => {
            (primary_heads, secondary_heads, primary, secondary)
        }
        (primary_heads, secondary_heads, primary_receipt, secondary_receipt) => {
            return FinalityResult::Retry(
                RetryError::RpcDisagreement,
                json!({
                    "stage": "finality",
                    "error": "rpc_failure",
                    "provider_a_head": chain_result_code(&primary_heads),
                    "provider_b_head": chain_result_code(&secondary_heads),
                    "provider_a_receipt": chain_result_code(&primary_receipt),
                    "provider_b_receipt": chain_result_code(&secondary_receipt),
                }),
            );
        }
    };
    let required_block = receipt_block(&primary_receipt)
        .into_iter()
        .chain(receipt_block(&secondary_receipt))
        .max()
        .unwrap_or(deposit.block_number);
    if !confirmations.reached(required_block, primary_heads)
        || !confirmations.reached(required_block, secondary_heads)
    {
        let evidence = json!({
            "stage": "finality",
            "result": "not_confirmed",
            "confirmations": confirmations.policy_value(),
            "required_block": required_block,
            "provider_a_horizon": confirmations.horizon(primary_heads),
            "provider_b_horizon": confirmations.horizon(secondary_heads),
            "provider_a_finalized": primary_heads.finalized,
            "provider_b_finalized": secondary_heads.finalized,
        });
        return if primary_receipt.transfer().is_none() && secondary_receipt.transfer().is_none() {
            FinalityResult::Unresolved(
                confirmation_wait(confirmations, evidence.clone()).outcome,
                evidence,
            )
        } else {
            FinalityResult::Wait(evidence)
        };
    }
    let is_final =
        required_block <= primary_heads.finalized && required_block <= secondary_heads.finalized;
    match (primary_receipt.transfer(), secondary_receipt.transfer()) {
        (Some(primary), Some(secondary))
            if primary == secondary && primary_receipt == secondary_receipt =>
        {
            if primary.to != address {
                return FinalityResult::Retry(
                    RetryError::RpcDisagreement,
                    json!({
                        "stage": "finality",
                        "error": "recipient_mismatch",
                        "expected_to": format!("{address:#x}"),
                        "provider_a": provider_evidence(primary),
                        "provider_b": provider_evidence(secondary),
                    }),
                );
            }
            FinalityResult::Ready {
                log: Box::new(primary.clone()),
                is_final,
                evidence: Box::new(ConfirmationEvidence {
                    policy: confirmations,
                    terminal: is_final,
                    heads: [primary_heads, secondary_heads],
                    receipts: [primary_receipt.clone(), secondary_receipt.clone()],
                }),
            }
        }
        // Past finality on both providers, a missing transfer is a finality or provider fault
        // until the finality watch proves the transaction dropped and reverses the deposit.
        (None, None) if is_final || deposit.final_at.is_some() => FinalityResult::Unresolved(
            StepOutcome::Retry {
                error: RetryError::InvariantViolation,
            },
            json!({
                "stage": "finality",
                "error": "log_absent_at_finality",
                "provider_a_finalized": primary_heads.finalized,
                "provider_b_finalized": secondary_heads.finalized,
            }),
        ),
        // Before finality the transaction may be re-included; the finality watch follows it.
        (None, None) => {
            let evidence = json!({
                "stage": "finality",
                "result": "transfer_absent",
                "provider_a_receipt": receipt_block(&primary_receipt),
                "provider_b_receipt": receipt_block(&secondary_receipt),
            });
            FinalityResult::Unresolved(
                confirmation_wait(confirmations, evidence.clone()).outcome,
                evidence,
            )
        }
        (primary, secondary) => {
            tracing::warn!(
                tags.alert = "TopupRpcDisagreement",
                chain_id = deposit.chain_id,
                "confirmation decision fields disagreed; waiting"
            );
            FinalityResult::Retry(
                RetryError::RpcDisagreement,
                json!({
                    "stage": "finality",
                    "error": "rpc_disagreement",
                    "provider_a": primary.map(provider_evidence),
                    "provider_b": secondary.map(provider_evidence),
                }),
            )
        }
    }
}

fn chain_result_code<T>(result: &Result<T, ChainError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(ChainError::FinalizedHeadRegressed { .. }) => "finalized_regression",
        Err(_) => "rpc_error",
    }
}

fn canonical_effect(
    deposit: &Deposit,
    canonical: &TransferLog,
    selected_route: Option<(&String, u64)>,
) -> Option<CanonicalEvidence> {
    let selected_name = selected_route.map(|(name, _)| name.as_str());
    let selected_version = selected_route.map(|(_, version)| version);
    let changed = deposit.block_number != canonical.block_number
        || deposit.log_index != canonical.log_index
        || deposit.block_hash != canonical.block_hash
        || deposit.block_time != canonical.block_time
        || deposit.asset_contract != canonical.token
        || deposit.from_address != canonical.from
        || deposit.tx_from != Some(canonical.tx_from)
        || deposit.tx_nonce != Some(canonical.tx_nonce)
        || deposit.amount_atomic != canonical.amount
        || deposit.route.as_deref() != selected_name
        || deposit.route_version != selected_version;
    changed.then_some(CanonicalEvidence {
        log_index: canonical.log_index,
        block_number: canonical.block_number,
        block_hash: canonical.block_hash,
        block_time: canonical.block_time,
        asset_contract: canonical.token,
        from_address: canonical.from,
        amount_atomic: canonical.amount,
        tx_from: canonical.tx_from,
        tx_nonce: canonical.tx_nonce,
        route: selected_name.map(str::to_owned),
        route_version: selected_version,
    })
}

fn stored_valuation(
    valuation_at: DateTime<Utc>,
    price: ScaledPrice,
    source: ValuationSource,
    credit_minor: MinorAmount,
    quote: Value,
) -> StoredValuation {
    StoredValuation {
        valuation_at,
        price_scaled: price.value(),
        price_source: valuation_source_code(source).to_owned(),
        credit_minor,
        quote,
    }
}

const fn valuation_source_code(source: ValuationSource) -> &'static str {
    match source {
        ValuationSource::Spot => "spot",
        ValuationSource::Lock => "lock",
    }
}

fn reject_out_of_range(
    deposit: &Deposit,
    effects: TransitionEffects,
    quote: &ValidatedQuote,
) -> StepResult {
    rejected_result(
        deposit,
        RejectReason::OutOfRange,
        json!({
            "stage": "valuation",
            "result": "out_of_range",
            "quote": quote.evidence,
        }),
        effects,
    )
}

fn rejected_result(
    deposit: &Deposit,
    reason: RejectReason,
    evidence: Value,
    effects: TransitionEffects,
) -> StepResult {
    StepResult {
        outcome: StepOutcome::Reject(reason),
        evidence,
        events: vec![rejected_event(deposit)],
        effects,
    }
}

fn rejected_event(deposit: &Deposit) -> OutboxEvent {
    OutboxEvent {
        id: event_id("deposit.rejected", deposit.id),
        event_type: "deposit.rejected".to_owned(),
        account_id: deposit.account_id,
        livemode: deposit.livemode,
        object: EventObject::Deposit(deposit.id),
        next_attempt_at: Utc::now(),
        actor: crate::db::SYSTEM_ACTOR.to_owned(),
        request: None,
        signing_key_version: None,
    }
}

fn retry(error: RetryError, evidence: Value, effects: TransitionEffects) -> StepResult {
    StepResult {
        outcome: StepOutcome::Retry { error },
        evidence,
        events: Vec::new(),
        effects,
    }
}

fn unix_seconds(time: DateTime<Utc>) -> Option<UnixSeconds> {
    u64::try_from(time.timestamp()).ok().map(UnixSeconds::new)
}

fn provider_evidence(log: &TransferLog) -> Value {
    json!({
        "tx_hash": format!("{:#x}", log.tx_hash),
        "receipt_log_index": log.receipt_log_index,
        "log_index": log.log_index,
        "block_number": log.block_number,
        "block_hash": format!("{:#x}", log.block_hash),
        "block_time": log.block_time,
        "token": format!("{:#x}", log.token),
        "from": format!("{:#x}", log.from),
        "to": format!("{:#x}", log.to),
        "amount_atomic": log.amount.value().to_string(),
    })
}

#[cfg(test)]
mod tests;
