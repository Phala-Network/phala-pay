//! Deposits as the API returns them (`GET /v1/deposits/{id}`).

use std::str::FromStr;

use alloy_primitives::U256;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::types::Json as JsonColumn;
use sqlx::{FromRow, PgExecutor, Postgres, QueryBuilder};
use utoipa::ToSchema;
use uuid::Uuid;

use super::ObjectError;
use super::quote::{ExpandableQuote, decimal};
use crate::ids;
use crate::metadata::Metadata;
use crate::routes::RouteSet;
use crate::tenancy::Scope;

/// A transfer to a quote's address or a deposit address at the route's confirmation: valued,
/// screened, and credited, or rejected; `reversed` if its transaction left the chain before
/// finality.
///
/// Every `deposit.*` event carries the whole deposit, with cumulative amounts, so the customer's
/// balance can be recomputed from the latest snapshot whatever order events arrive in: the
/// deposit contributes `amount - amount_refunded - amount_reversed` cents while its `status` is
/// `credited` or `reversed`, and nothing while it is `pending` or `rejected`. `status` only moves
/// forward (`pending`, then `credited` or `rejected`, then possibly `reversed`) and
/// `amount_refunded` only grows, so of two snapshots the later one has the later status or, for
/// the same status, the larger `amount_refunded`.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct Deposit {
    /// `dep_` and the hex of the deposit's deterministic UUID,
    /// `uuid_v5(DEPOSIT_NAMESPACE, "{chain_id}:{tx_hash}:{receipt_log_index}")`, where
    /// `receipt_log_index` is the transfer's position among its transaction's receipt logs. A
    /// deposit recorded at a position after the deposit there was reversed (`replaces`) has
    /// another id, `uuid_v5(DEPOSIT_NAMESPACE, "{chain_id}:{tx_hash}:{receipt_log_index}:{revision}")`.
    pub id: String,
    /// Always `deposit`.
    pub object: String,
    /// Whether the deposit is on a live-mode route.
    pub livemode: bool,
    /// Your identifier of the customer the deposit is credited to.
    pub client_reference_id: String,
    /// The quote consumed by this transfer; `null` when no quote was consumed.
    pub quote: Option<ExpandableQuote>,
    /// The deposit address that received the transfer, `da_…`, on `chain_id` at `address`; `null`
    /// for a historical single-use address. Transfers that do not consume a quote use spot.
    pub deposit_address: Option<String>,
    /// `pending` (recorded at the route's confirmation and being valued and screened, or held
    /// while the account's or customer's `settlement` is paused), `credited`, `rejected` (see
    /// `rejection_reason`), or `reversed` (its transaction is not in the final chain: its credit is
    /// taken back, `amount_reversed`). New values may be added.
    pub status: String,
    /// Whether the deposit's block is final on both providers: a final deposit can no longer be
    /// reversed, and only a final deposit can be refunded. A deposit is credited at the route's
    /// confirmation, before it is final (`GET /v1/config` `typical_finality_seconds`).
    #[serde(rename = "final")]
    pub is_final: bool,
    /// When the finality watch found the deposit's block final on both providers, Unix seconds;
    /// `null` until `final`.
    pub final_at: Option<i64>,
    /// Whether a finalized `Flushed` event after the deposit moved its forwarder's balance of
    /// its token to the treasury (`GET /v1/sweeps`), whoever sent the flush.
    pub swept: bool,
    /// Why the deposit was rejected: `unsupported_asset`, `asset_not_accepted` (a routed asset
    /// the payment settings the deposit is bound to do not accept), `below_minimum`,
    /// `out_of_bounds`, `out_of_range`, or `sanctioned`.
    pub rejection_reason: Option<String>,
    /// EVM chain identifier.
    pub chain_id: u64,
    /// Asset code; `null` for a token without a route.
    pub asset: Option<String>,
    /// Token contract address.
    pub asset_contract: String,
    /// Token amount in base units, as a decimal string.
    pub amount_atomic: String,
    /// Credit in the currency's minor unit (cents), once valued.
    #[serde(serialize_with = "crate::objects::cents::serialize_option")]
    #[schema(maximum = 9007199254740991_u64)]
    pub amount: Option<u64>,
    /// `usd`.
    pub currency: String,
    /// USD per token, a decimal string with 8 places, once valued.
    pub exchange_rate: Option<String>,
    /// `quote` (the quoted price) or `spot`, once valued.
    pub price_source: Option<String>,
    /// Valuation time, Unix seconds.
    pub valued_at: Option<i64>,
    /// Receiving forwarder address.
    pub address: String,
    /// Sender of the transfer.
    pub from_address: String,
    /// Transaction hash.
    pub tx_hash: String,
    /// Position of the transfer among its transaction's receipt logs: with `chain_id`, `tx_hash`,
    /// and `revision`, what `id` is derived from.
    pub receipt_log_index: u64,
    /// How many deposits at the same receipt position were reversed before this one: `0`, or
    /// the revision of the deposit it `replaces` plus one.
    pub revision: u64,
    /// Block-wide log index of the transfer; it changes if the transaction is re-included.
    pub log_index: u64,
    /// Number of the block the transfer is in; it changes if the transaction is re-included.
    pub block_number: u64,
    /// Hash of the block the transfer is in; it changes if the transaction is re-included.
    pub block_hash: String,
    /// Time of the block the transfer is in, Unix seconds.
    pub block_time: i64,
    /// Refunded token amount in base units, as a decimal string: the sum of succeeded refunds.
    pub amount_refunded_atomic: String,
    /// Whether the deposit is fully refunded.
    pub refunded: bool,
    /// Cents of `amount` its succeeded refunds take back: `amount` times `amount_refunded_atomic`
    /// over `amount_atomic`, rounded down, so it never exceeds the refunded share, and all of
    /// `amount` once fully refunded. Computed from the cumulative refunded amount, it only grows.
    /// `0` without `amount`.
    #[serde(serialize_with = "crate::objects::cents::serialize")]
    #[schema(maximum = 9007199254740991_u64)]
    pub amount_refunded: u64,
    /// Cents of `amount` the reversal takes back: `amount` once `status` is `reversed` (a
    /// deposit is refunded only once final, and a final deposit is never reversed, so a reversed
    /// deposit has no refunds); `0` otherwise.
    #[serde(serialize_with = "crate::objects::cents::serialize")]
    #[schema(maximum = 9007199254740991_u64)]
    pub amount_reversed: u64,
    /// The reversed deposit whose place this one took, `dep_…`: its transaction was re-included
    /// before finality against other state (a router or swap output), and the transfer at the same
    /// position in the final chain is this deposit. `null` otherwise, or when that deposit is in
    /// another account or mode.
    pub replaces: Option<String>,
    /// The deposit that took this reversed deposit's place, `dep_…` (its `replaces` is this one);
    /// `null` otherwise, or when that deposit is in another account or mode.
    pub replaced_by: Option<String>,
    /// Detection time, Unix seconds.
    pub created: i64,
    /// Your key/value pairs ([metadata](https://docs.stripe.com/api/metadata)): copied from the
    /// consumed quote, otherwise from the deposit address when recorded; independent afterwards.
    pub metadata: std::collections::BTreeMap<String, String>,
    /// The operator's view of the deposit's internals; only in `GET /v1/admin/deposits/{id}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub admin: Option<Box<DepositAdmin>>,
}

/// A deposit id, or the deposit with `expand[]`.
#[derive(Clone, Debug, Serialize, ToSchema)]
#[serde(untagged)]
#[schema(no_recursion)]
pub enum ExpandableDeposit {
    /// `dep_` id.
    Id(String),
    /// The expanded deposit.
    Object(Box<Deposit>),
}

/// The operator's view of a deposit's internals (`GET /v1/admin/deposits/{id}`), returned as the
/// `admin` field of the deposit; never present in a merchant response or an event.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct DepositAdmin {
    /// The merchant account the deposit belongs to, `acct_…`.
    pub account: String,
    /// The processing state: `detected`, `confirmed`, `credited`, `swept`, `rejected`, or
    /// `reversed` (`status` is its merchant view).
    pub state: String,
    /// Selected route.
    pub route: Option<String>,
    /// Selected route version.
    pub route_version: Option<u64>,
    /// The payment settings revision the deposit is bound to (`psrev_…`): current in the snapshot
    /// of the statement that recorded it. `null` while `settings_hold` is set.
    pub settings_revision: Option<String>,
    /// The restore whose hold the deposit was recorded under; it waits for the merchant's
    /// reconfirmation, which binds it. `null` when `settings_revision` is set.
    pub settings_hold: Option<Uuid>,
    /// Position of the transfer log in its transaction's receipt; with the chain and transaction,
    /// the deposit's identity.
    pub receipt_log_index: u64,
    /// Including block time.
    pub block_time: DateTime<Utc>,
    /// When both providers showed the transfer at or below `finalized`.
    pub final_at: Option<DateTime<Utc>>,
    /// Eight-decimal scaled price as a decimal string.
    pub price_scaled: Option<String>,
    /// Last processing update time.
    pub updated_at: DateTime<Utc>,
    /// Transitions in ascending creation order.
    pub transitions: Vec<DepositTransition>,
    /// Events about the deposit in ascending creation order, with their delivery.
    pub events: Vec<DepositEventDelivery>,
}

/// One immutable state transition of a deposit.
#[derive(Clone, Debug, FromRow, Serialize, ToSchema)]
pub struct DepositTransition {
    /// Timeline row identifier.
    pub id: Uuid,
    /// State before the transition attempt.
    pub from_state: String,
    /// State after the transition attempt.
    pub to_state: String,
    /// Retry attempt recorded for this transition.
    pub attempt: i32,
    /// Durable transition evidence.
    pub evidence: serde_json::Value,
    /// Transition creation time.
    pub created_at: DateTime<Utc>,
}

/// An event about a deposit and its delivery state.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct DepositEventDelivery {
    /// Event id, `evt_…`.
    pub id: String,
    /// Event type, such as `deposit.credited`.
    #[serde(rename = "type")]
    pub event_type: String,
    /// Event creation time.
    pub created_at: DateTime<Utc>,
    /// When the last of the account's webhook endpoints accepted the event, or `null` while one
    /// has not or the account has none.
    pub delivered_at: Option<DateTime<Utc>>,
}

/// A deposit's merchant-visible `status` and the processing states it covers.
pub(crate) const DEPOSIT_STATUSES: [(&str, &[&str]); 4] = [
    ("pending", &["detected", "confirmed"]),
    ("credited", &["credited", "swept"]),
    ("rejected", &["rejected"]),
    ("reversed", &["reversed"]),
];

/// The merchant-visible `status` of a processing state.
fn deposit_status(state: &str) -> &'static str {
    DEPOSIT_STATUSES
        .iter()
        .find(|(_, states)| states.contains(&state))
        .map_or("pending", |(status, _)| status)
}

/// The scope's deposit `id`, if it exists.
pub(crate) async fn find_deposit<'e>(
    executor: impl PgExecutor<'e>,
    routes: &RouteSet,
    scope: Scope,
    id: Uuid,
) -> Result<Option<Deposit>, ObjectError> {
    let mut builder = scoped_deposit_query(scope);
    builder.push(" AND deposit.id = ").push_bind(id);
    builder
        .build_query_as::<DepositRow>()
        .fetch_optional(executor)
        .await?
        .map(|row| deposit_object(routes, row))
        .transpose()
}

/// Deposits of `scope`; callers append further `AND` conditions.
pub(crate) fn scoped_deposit_query(scope: Scope) -> QueryBuilder<Postgres> {
    let mut builder = QueryBuilder::new(
        r#"
        SELECT deposit.id, deposit.livemode, customer.client_reference_id,
               deposit.quote_id,
               address.deposit_address_id,
               deposit.state, deposit.final_at IS NOT NULL AS is_final, deposit.final_at,
               deposit.state = 'swept' OR EXISTS (
                   SELECT 1 FROM flushed
                   WHERE flushed.address_id = deposit.address_id
                     AND flushed.token = deposit.asset_contract
                     AND (flushed.block_number, flushed.log_index)
                         > (deposit.block_number, deposit.log_index)
               ) AS swept,
               deposit.reason, deposit.chain_id, deposit.route,
               deposit.asset_contract, deposit.amount_atomic::text AS amount_atomic,
               deposit.credit_minor::text AS credit_minor,
               deposit.price_scaled::text AS price_scaled, deposit.price_source,
               deposit.valuation_at, address.address, deposit.from_address, deposit.tx_hash,
               deposit.receipt_log_index, deposit.revision, deposit.log_index,
               deposit.block_number, deposit.block_hash, deposit.block_time,
               COALESCE((
                   SELECT sum(refund.amount_atomic)
                   FROM refunds AS refund
                   WHERE refund.deposit_id = deposit.id AND refund.status = 'succeeded'
               ), 0)::text AS amount_refunded_atomic,
               deposit.replaces,
               (
                   SELECT successor.id FROM deposits AS successor
                   WHERE successor.replaces = deposit.id
               ) AS replaced_by,
               deposit.created_at, deposit.metadata
        FROM deposits AS deposit
        JOIN customers AS customer ON customer.id = deposit.customer_id
        JOIN addresses AS address ON address.id = deposit.address_id
        WHERE deposit.account_id = "#,
    );
    builder
        .push_bind(scope.account_id())
        .push(" AND deposit.livemode = ")
        .push_bind(scope.livemode());
    builder
}

#[derive(FromRow)]
pub(crate) struct DepositRow {
    id: Uuid,
    livemode: bool,
    client_reference_id: String,
    quote_id: Option<Uuid>,
    deposit_address_id: Option<Uuid>,
    state: String,
    is_final: bool,
    final_at: Option<DateTime<Utc>>,
    swept: bool,
    reason: Option<String>,
    chain_id: i64,
    route: Option<String>,
    asset_contract: String,
    amount_atomic: String,
    credit_minor: Option<String>,
    price_scaled: Option<String>,
    price_source: Option<String>,
    valuation_at: Option<DateTime<Utc>>,
    address: String,
    from_address: String,
    tx_hash: String,
    receipt_log_index: i64,
    revision: i64,
    log_index: i64,
    block_number: i64,
    block_hash: String,
    block_time: DateTime<Utc>,
    amount_refunded_atomic: String,
    replaces: Option<Uuid>,
    replaced_by: Option<Uuid>,
    created_at: DateTime<Utc>,
    metadata: JsonColumn<Metadata>,
}

pub(crate) fn deposit_object(routes: &RouteSet, row: DepositRow) -> Result<Deposit, ObjectError> {
    let asset = row.route.as_deref().and_then(|name| {
        routes
            .routes()
            .iter()
            .find(|route| route.route == name)
            .map(|route| route.asset.symbol.clone())
    });
    let refunded = row.amount_refunded_atomic == row.amount_atomic;
    let amount = row
        .credit_minor
        .map(|credit| credit.parse::<u64>())
        .transpose()
        .map_err(|_| ObjectError::Invariant)?;
    let status = deposit_status(&row.state);
    let amount_refunded = match amount {
        Some(credit) => topup_core::refund::refunded_credit(
            credit,
            decimal_u256(&row.amount_atomic).ok_or(ObjectError::Invariant)?,
            decimal_u256(&row.amount_refunded_atomic).ok_or(ObjectError::Invariant)?,
        ),
        None => 0,
    };
    let amount_reversed = if status == "reversed" {
        amount.unwrap_or(0)
    } else {
        0
    };
    Ok(Deposit {
        id: ids::format(ids::DEPOSIT, row.id),
        object: "deposit".to_owned(),
        livemode: row.livemode,
        client_reference_id: row.client_reference_id,
        quote: row
            .quote_id
            .map(|quote| ExpandableQuote::Id(ids::format(ids::QUOTE, quote))),
        deposit_address: row
            .deposit_address_id
            .map(crate::deposit_addresses::public_id),
        status: status.to_owned(),
        is_final: row.is_final,
        final_at: row.final_at.map(|at| at.timestamp()),
        swept: row.swept,
        rejection_reason: row.reason,
        chain_id: u64::try_from(row.chain_id).map_err(|_| ObjectError::Invariant)?,
        asset,
        asset_contract: row.asset_contract,
        amount_atomic: row.amount_atomic,
        amount,
        currency: "usd".to_owned(),
        exchange_rate: row
            .price_scaled
            .map(|price| price.parse::<u64>().map(decimal))
            .transpose()
            .map_err(|_| ObjectError::Invariant)?,
        price_source: row.price_source.map(|source| {
            if source == "lock" {
                "quote".to_owned()
            } else {
                source
            }
        }),
        valued_at: row.valuation_at.map(|at| at.timestamp()),
        address: row.address,
        from_address: row.from_address,
        tx_hash: row.tx_hash,
        receipt_log_index: u64::try_from(row.receipt_log_index)
            .map_err(|_| ObjectError::Invariant)?,
        revision: u64::try_from(row.revision).map_err(|_| ObjectError::Invariant)?,
        log_index: u64::try_from(row.log_index).map_err(|_| ObjectError::Invariant)?,
        block_number: u64::try_from(row.block_number).map_err(|_| ObjectError::Invariant)?,
        block_hash: row.block_hash,
        block_time: row.block_time.timestamp(),
        amount_refunded_atomic: row.amount_refunded_atomic,
        refunded,
        amount_refunded,
        amount_reversed,
        replaces: row.replaces.map(|id| ids::format(ids::DEPOSIT, id)),
        replaced_by: row.replaced_by.map(|id| ids::format(ids::DEPOSIT, id)),
        created: row.created_at.timestamp(),
        metadata: row.metadata.0,
        admin: None,
    })
}

/// A non-negative decimal integer, digits only.
pub(crate) fn decimal_u256(value: &str) -> Option<U256> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    U256::from_str(value).ok()
}
