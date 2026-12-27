//! The payment settings as the API returns them (`GET /v1/payment_settings`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use topup_core::money::{AtomicAmount, Bps};
use topup_core::route::{Bounded, Confirmations, PricingMode, RouteFile};
use utoipa::ToSchema;

use super::ObjectError;
use crate::payment_config::{self, Document, Resolution};
use crate::routes::RouteSet;
use crate::tenancy::Scope;

/// Public id prefix of a payment settings revision.
const REVISION: &str = "psrev_";

/// Your payment settings in the key's mode (`GET /v1/payment_settings`): what you accept and on
/// what terms, chosen from the operator's catalog within its bounds
/// (docs/design/payment-settings.md).
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct PaymentSettingsObject {
    /// Always `payment_settings`.
    pub object: String,
    /// The mode of the key that reads it.
    pub livemode: bool,
    /// `unconfigured` (accepts nothing: never configured), `configured`, or `held` (after a
    /// restore of the service, until you reconfirm with `POST /v1/payment_settings`; nothing is
    /// accepted meanwhile, and payments recorded wait).
    pub status: String,
    /// The current revision, `psrev_…`: unique and never reused, with no order.
    pub revision: String,
    /// When the current revision was written, Unix seconds.
    pub updated: i64,
    /// One customer's quote creations in a rolling minute; `null` for the default.
    #[schema(required = true)]
    pub quote_creations_per_customer_per_minute: Option<u64>,
    /// The chains you accept, each with its accepted assets. A chain or asset not listed is not
    /// accepted.
    pub chains: Vec<PaymentSettingsChain>,
    /// The operator's catalog of the mode: every chain and asset you may accept, with its
    /// defaults and bounds, and whether you accept it.
    pub available: Vec<AvailableChain>,
}

/// An accepted chain of your payment settings.
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PaymentSettingsChain {
    /// A chain of the key's mode.
    pub chain_id: u64,
    /// The confirmation you require on the chain: a depth (`"12"`: the block and eleven more),
    /// `"safe"`, or `"finalized"`, never weaker than the chain's floor and of the chain's kind (a
    /// depth or `finalized` on Ethereum; a depth, `safe`, or `finalized` on an OP-stack chain).
    /// `null` for the floor.
    #[serde(default)]
    #[schema(required = false)]
    pub confirmations: Option<String>,
    /// The accepted assets of the chain, at least one.
    pub assets: Vec<PaymentSettingsAsset>,
}

/// An accepted asset and your terms on it; a term `null` or not sent takes the operator's default.
#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PaymentSettingsAsset {
    /// An asset code routed on the chain, such as `usdc`.
    pub asset: String,
    /// A quote's payment window, in seconds.
    #[serde(default)]
    #[schema(required = false)]
    pub quote_ttl_seconds: Option<u64>,
    /// A quote's spread below spot, in basis points.
    #[serde(default)]
    #[schema(required = false)]
    pub quote_spread_bps: Option<u16>,
    /// A quote's two-sided payment tolerance, in basis points.
    #[serde(default)]
    #[schema(required = false)]
    pub quote_tolerance_bps: Option<u16>,
    /// The minimum credit in cents of a quote or a deposit valued at spot.
    #[serde(serialize_with = "crate::objects::cents::serialize_option")]
    #[serde(default)]
    #[schema(required = false, maximum = 9007199254740991_u64)]
    pub min_amount: Option<u64>,
    /// The minimum creditable deposit in base units, a decimal string.
    #[serde(default)]
    #[schema(required = false)]
    pub min_deposit_atomic: Option<String>,
    /// The maximum creditable deposit in base units, a decimal string.
    #[serde(default)]
    #[schema(required = false)]
    pub max_deposit_atomic: Option<String>,
    /// The refund dust floor in base units, a decimal string.
    #[serde(default)]
    #[schema(required = false)]
    pub min_refund_atomic: Option<String>,
}

/// A chain of the operator's catalog in the key's mode.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AvailableChain {
    /// EVM chain identifier.
    pub chain_id: u64,
    /// `active` (accepted, with a treasury), `treasury_not_set` (accepted, without a treasury:
    /// nothing is offered on it until you set one), or `not_configured`.
    pub status: String,
    /// The chain's confirmation floor, also its default.
    pub confirmations: AvailableConfirmations,
    /// The chain's assets.
    pub assets: Vec<AvailableAsset>,
}

/// A chain's confirmation floor.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AvailableConfirmations {
    /// The weakest confirmation you may require, a depth, `safe`, or `finalized`.
    pub floor: String,
    /// The confirmation of a chain whose `confirmations` is `null`: the floor.
    pub default: String,
}

/// An asset of the operator's catalog and its bounds.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AvailableAsset {
    /// Asset code.
    pub asset: String,
    /// Token contract address.
    pub contract: String,
    /// Token decimals.
    pub decimals: u8,
    /// `spot` or `stablecoin`.
    pub pricing: String,
    /// Token decimals a quote's amount is rounded up to (the operator's).
    pub quote_amount_decimals: u8,
    /// Whether your settings list it.
    pub accepted: bool,
    /// Whether its terms, each clamped to its bounds, can be used together; an accepted asset that
    /// is not enabled is not offered or credited until you or the operator change it.
    pub enabled: bool,
    /// Bounds of `quote_ttl_seconds`.
    pub quote_ttl_seconds: BoundsU64,
    /// Bounds of `quote_spread_bps`.
    pub quote_spread_bps: BoundsU64,
    /// Bounds of `quote_tolerance_bps`.
    pub quote_tolerance_bps: BoundsU64,
    /// Bounds of `min_amount`.
    pub min_amount: BoundsU64,
    /// Bounds of `min_deposit_atomic`.
    pub min_deposit_atomic: BoundsAtomic,
    /// Bounds of `max_deposit_atomic`.
    pub max_deposit_atomic: BoundsAtomic,
    /// Bounds of `min_refund_atomic`.
    pub min_refund_atomic: BoundsAtomic,
}

/// The operator's default of an integer term and its inclusive bounds.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct BoundsU64 {
    /// The value when you set none.
    #[serde(serialize_with = "crate::objects::cents::serialize")]
    #[schema(maximum = 9007199254740991_u64)]
    pub default: u64,
    /// The lowest value you may set.
    #[serde(serialize_with = "crate::objects::cents::serialize")]
    #[schema(maximum = 9007199254740991_u64)]
    pub min: u64,
    /// The highest value you may set.
    #[serde(serialize_with = "crate::objects::cents::serialize")]
    #[schema(maximum = 9007199254740991_u64)]
    pub max: u64,
}

/// The operator's default of a base-unit amount and its inclusive bounds, as decimal strings.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct BoundsAtomic {
    /// The value when you set none.
    pub default: String,
    /// The lowest value you may set.
    pub min: String,
    /// The highest value you may set.
    pub max: String,
}

/// The scope's payment settings as `GET /v1/payment_settings` returns them.
pub(crate) async fn payment_settings_object(
    connection: &mut PgConnection,
    routes: &RouteSet,
    scope: Scope,
) -> Result<PaymentSettingsObject, ObjectError> {
    let settings = payment_config::load(connection, scope).await?;
    let treasuries = crate::treasuries::current(connection, scope)
        .await
        .map_err(|_| ObjectError::Invariant)?;
    let document = &settings.document;
    let mut by_chain = BTreeMap::<u64, Vec<&RouteFile>>::new();
    for route in routes.current_in(scope.livemode()) {
        by_chain
            .entry(route.chain.chain_id)
            .or_default()
            .push(route);
    }
    let available = by_chain
        .into_iter()
        .map(|(chain_id, on_chain)| {
            let floor = on_chain
                .first()
                .map(|route| route.chain.confirmations.policy_value())
                .unwrap_or_default();
            let status = match (document.chain(chain_id), treasuries.contains_key(&chain_id)) {
                (None, _) => "not_configured",
                (Some(_), true) => "active",
                (Some(_), false) => "treasury_not_set",
            };
            AvailableChain {
                chain_id,
                status: status.to_owned(),
                confirmations: AvailableConfirmations {
                    default: floor.clone(),
                    floor,
                },
                assets: on_chain
                    .into_iter()
                    .map(|route| available_asset(route, document))
                    .collect(),
            }
        })
        .collect();
    Ok(PaymentSettingsObject {
        object: "payment_settings".to_owned(),
        livemode: scope.livemode(),
        status: settings.status.code().to_owned(),
        revision: crate::ids::format(REVISION, settings.revision),
        updated: settings.updated.timestamp(),
        quote_creations_per_customer_per_minute: document.quote_creations_per_customer_per_minute,
        chains: chains_object(document),
        available,
    })
}

fn chains_object(document: &Document) -> Vec<PaymentSettingsChain> {
    document
        .chains
        .iter()
        .map(|chain| PaymentSettingsChain {
            chain_id: chain.chain_id,
            confirmations: chain.confirmations.map(Confirmations::policy_value),
            assets: chain
                .assets
                .iter()
                .map(|asset| PaymentSettingsAsset {
                    asset: asset.asset.clone(),
                    quote_ttl_seconds: asset.quote_ttl_seconds,
                    quote_spread_bps: asset.quote_spread_bps.map(Bps::value),
                    quote_tolerance_bps: asset.quote_tolerance_bps.map(Bps::value),
                    min_amount: asset.min_amount,
                    min_deposit_atomic: asset.min_deposit_atomic.map(atomic_text),
                    max_deposit_atomic: asset.max_deposit_atomic.map(atomic_text),
                    min_refund_atomic: asset.min_refund_atomic.map(atomic_text),
                })
                .collect(),
        })
        .collect()
}

fn atomic_text(amount: AtomicAmount) -> String {
    amount.value().to_string()
}

fn available_asset(route: &RouteFile, document: &Document) -> AvailableAsset {
    let bounds = &route.merchant;
    let integer = |bounded: Bounded<u64>| BoundsU64 {
        default: bounded.default,
        min: bounded.min,
        max: bounded.max,
    };
    let bps = |bounded: Bounded<Bps>| BoundsU64 {
        default: u64::from(bounded.default.value()),
        min: u64::from(bounded.min.value()),
        max: u64::from(bounded.max.value()),
    };
    let atomic = |bounded: Bounded<AtomicAmount>| BoundsAtomic {
        default: atomic_text(bounded.default),
        min: atomic_text(bounded.min),
        max: atomic_text(bounded.max),
    };
    let resolution = payment_config::resolve(route, document);
    AvailableAsset {
        asset: route.asset.symbol.clone(),
        contract: format!("{:#x}", route.asset.contract),
        decimals: route.asset.decimals,
        pricing: match route.pricing.mode {
            PricingMode::Spot => "spot",
            PricingMode::Stablecoin => "stablecoin",
        }
        .to_owned(),
        quote_amount_decimals: route.asset.quote_amount_decimals,
        accepted: resolution != Resolution::NotAccepted,
        enabled: matches!(resolution, Resolution::Accepted(_)),
        quote_ttl_seconds: integer(bounds.quote_ttl_seconds),
        quote_spread_bps: bps(bounds.quote_spread_bps),
        quote_tolerance_bps: bps(bounds.quote_tolerance_bps),
        min_amount: integer(bounds.min_amount),
        min_deposit_atomic: atomic(bounds.min_deposit_atomic),
        max_deposit_atomic: atomic(bounds.max_deposit_atomic),
        min_refund_atomic: atomic(bounds.min_refund_atomic),
    }
}
