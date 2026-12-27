//! Quotes as the API returns them (`GET /v1/quotes/{id}`).

use serde::Serialize;
use sqlx::PgConnection;
use topup_core::route::RouteFile;
use utoipa::ToSchema;
use uuid::Uuid;

use super::ObjectError;
use super::deposit::ExpandableDeposit;
use super::payment::{Payment, quote_payment};
use crate::ids;
use crate::locks::{self, RateLock, RateLockError, RateLockStatus};
use crate::payment_config::Terms;
use crate::routes::RouteSet;
use crate::tenancy::Scope;

/// A price window on the customer's persistent deposit address.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct Quote {
    /// `qt_` id.
    pub id: String,
    /// Always `quote`.
    pub object: String,
    /// Whether the quote was created with a live key.
    pub livemode: bool,
    /// Your identifier of the customer the quote credits.
    pub client_reference_id: String,
    /// Credit in the currency's minor unit.
    #[serde(serialize_with = "crate::objects::cents::serialize")]
    #[schema(maximum = 9007199254740991_u64)]
    pub amount: u64,
    /// `usd`.
    pub currency: String,
    /// EVM chain identifier.
    pub chain_id: u64,
    /// Asset code.
    pub asset: String,
    /// The exact token amount to pay, in base units, as a decimal string.
    pub amount_atomic: String,
    /// The locked price in USD per token, a decimal string with 8 decimal places.
    pub exchange_rate: String,
    /// Customer deposit-address network to pay.
    pub address: String,
    /// Deposit address id; null only for historical single-use quotes.
    #[schema(required = true)]
    pub deposit_address: Option<String>,
    /// Deposit-address salt version; null only for historical single-use quotes.
    #[schema(required = true)]
    pub deposit_address_version: Option<u64>,
    /// The quote that closed this price window, if replaced.
    #[schema(required = true)]
    pub replaced_by: Option<String>,
    /// Exclusive start of the payment window, Unix seconds.
    pub window_start: i64,
    /// The treasury the address pays: your treasury of the chain when the quote was created. The
    /// address is the factory's `CREATE2` over it and the salt.
    pub treasury: String,
    /// EIP-681 URI carrying the token, chain, address, and amount.
    pub payment_uri: String,
    /// `open`, `complete` (a matching payment consumed it), `expired`, or `canceled`. A quote stays
    /// `open` after `expires_at` until the finalized chain passes it, so a payment mined in time
    /// is never reported as expired; hide the address once `expires_at` has passed.
    pub status: String,
    /// End of the payment window, Unix seconds.
    pub expires_at: i64,
    /// Deferred cancellation request time, Unix seconds; null before a request.
    pub cancel_requested_at: Option<i64>,
    /// Creation time, Unix seconds.
    pub created: i64,
    /// The payment the checkout page should show, once one is seen on chain; display only.
    pub payment: Option<Payment>,
    /// The deposit that completed the quote: its `dep_` id, or the object with `expand[]=deposit`.
    pub deposit: Option<ExpandableDeposit>,
    /// Lets the payer's browser read the quote's public view, `ClientQuote`, from
    /// `GET /v1/quotes/{id}?client_secret=…` without an API key. Returned only by
    /// `POST /v1/quotes`; a repeat with the same `Idempotency-Key` within 24 hours replays the
    /// first response, the same secret included. Give it only to the paying customer's page, and
    /// do not log it.
    pub client_secret: Option<String>,
    /// The terms the quote was issued with, from your payment settings then; the quote keeps
    /// them whatever the settings say later.
    pub terms: QuoteTerms,
    /// Your key/value pairs ([metadata](https://docs.stripe.com/api/metadata)); `{}` when none.
    pub metadata: std::collections::BTreeMap<String, String>,
}

/// The terms a quote was issued with.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct QuoteTerms {
    /// The payment window, in seconds.
    pub quote_ttl_seconds: u64,
    /// The spread below spot of the locked price, in basis points.
    pub quote_spread_bps: u16,
    /// A payment within this many basis points of `amount_atomic`, either way, completes the
    /// quote at its `amount`.
    pub quote_tolerance_bps: u16,
    /// Token decimals `amount_atomic` was rounded up to.
    pub quote_amount_decimals: u8,
    /// Minimum credit in cents of a payment valued at spot.
    #[serde(serialize_with = "crate::objects::cents::serialize")]
    #[schema(maximum = 9007199254740991_u64)]
    pub min_amount: u64,
    /// Minimum creditable deposit in base units, as a decimal string.
    pub min_deposit_atomic: String,
    /// Maximum creditable deposit in base units, as a decimal string.
    pub max_deposit_atomic: String,
    /// Refund dust floor in base units, as a decimal string.
    pub min_refund_atomic: String,
    /// The confirmation the quote required when issued: a depth, `safe`, or `finalized`. A payment
    /// not credited yet waits for the stricter of it and the chain's current floor.
    pub confirmations: String,
}

/// A quote id, or the quote with `expand[]`.
#[derive(Clone, Debug, Serialize, ToSchema)]
#[serde(untagged)]
#[schema(no_recursion)]
pub enum ExpandableQuote {
    /// `qt_` id.
    Id(String),
    /// The expanded quote.
    Object(Box<Quote>),
}

/// Returns the scope's quote `id`.
pub(crate) async fn find_quote(
    connection: &mut PgConnection,
    routes: &RouteSet,
    scope: Scope,
    id: Uuid,
) -> Result<Option<Quote>, ObjectError> {
    match locks::get(&mut *connection, scope, id)
        .await
        .map_err(|error| match error {
            RateLockError::Database(error) => ObjectError::Database(error),
            _ => ObjectError::Invariant,
        })? {
        Some(lock) => quote_object(connection, routes, lock).await.map(Some),
        None => Ok(None),
    }
}

/// The API representation of a quote.
pub(crate) async fn quote_object(
    connection: &mut PgConnection,
    routes: &RouteSet,
    lock: RateLock,
) -> Result<Quote, ObjectError> {
    let route = quote_route(routes, &lock)?;
    let payment = quote_payment(connection, route, &lock).await?;
    Ok(render_quote(route, lock, payment))
}

pub(crate) fn quote_route<'a>(
    routes: &'a RouteSet,
    lock: &RateLock,
) -> Result<&'a RouteFile, ObjectError> {
    // Retired quote versions use the current route's unchanged chain and asset, and frozen terms.
    routes
        .current()
        .find(|route| route.route == lock.route)
        .ok_or_else(|| {
            tracing::error!(route = %lock.route, "quote route is not loaded");
            ObjectError::Invariant
        })
}

pub(crate) fn render_quote(route: &RouteFile, lock: RateLock, payment: Option<Payment>) -> Quote {
    let payment_uri = payment_uri(route, &lock);
    Quote {
        id: locks::quote_id(lock.id),
        object: "quote".to_owned(),
        livemode: lock.livemode,
        client_reference_id: lock.client_reference_id,
        amount: lock.credit_minor.value(),
        currency: "usd".to_owned(),
        chain_id: lock.chain_id,
        asset: route.asset.symbol.clone(),
        amount_atomic: lock.amount_atomic.value().to_string(),
        exchange_rate: decimal(lock.price.value()),
        address: format!("{:#x}", lock.address),
        deposit_address: lock
            .deposit_address_id
            .map(crate::deposit_addresses::public_id),
        deposit_address_version: lock.deposit_address_version,
        replaced_by: lock.replaced_by.map(locks::quote_id),
        window_start: lock.window_start.timestamp(),
        treasury: format!("{:#x}", lock.treasury),
        payment_uri,
        status: quote_status(lock.status).to_owned(),
        expires_at: lock.expires_at.timestamp(),
        cancel_requested_at: lock.cancel_requested_at.map(|at| at.timestamp()),
        created: lock.created_at.timestamp(),
        payment,
        deposit: lock
            .consumed_by
            .map(|deposit| ExpandableDeposit::Id(ids::format(ids::DEPOSIT, deposit))),
        client_secret: None,
        terms: quote_terms(&lock.terms),
        metadata: lock.metadata,
    }
}

/// The terms a quote was issued with, exactly as stored: a later catalog never changes them. A
/// payment's current wait is the payer's view's `typical_credit_seconds`.
fn quote_terms(terms: &Terms) -> QuoteTerms {
    QuoteTerms {
        quote_ttl_seconds: terms.quote_ttl_seconds,
        quote_spread_bps: terms.quote_spread_bps.value(),
        quote_tolerance_bps: terms.quote_tolerance_bps.value(),
        quote_amount_decimals: terms.quote_amount_decimals,
        min_amount: terms.min_amount,
        min_deposit_atomic: terms.min_deposit_atomic.value().to_string(),
        max_deposit_atomic: terms.max_deposit_atomic.value().to_string(),
        min_refund_atomic: terms.min_refund_atomic.value().to_string(),
        confirmations: terms.confirmations.policy_value(),
    }
}

pub(crate) fn payment_uri(route: &RouteFile, lock: &RateLock) -> String {
    format!(
        "ethereum:{:#x}@{}/transfer?address={:#x}&uint256={}",
        route.asset.contract,
        lock.chain_id,
        lock.address,
        lock.amount_atomic.value()
    )
}

pub(crate) const fn quote_status(status: RateLockStatus) -> &'static str {
    match status {
        RateLockStatus::Open => "open",
        RateLockStatus::Consumed => "complete",
        RateLockStatus::Expired => "expired",
        RateLockStatus::Cancelled => "canceled",
    }
}

/// An eight-decimal scaled price as an exact decimal string, such as `0.24875621`.
pub(crate) fn decimal(scaled: u64) -> String {
    let digits = format!("{scaled:09}");
    let (integer, fraction) = digits.split_at(digits.len().saturating_sub(8));
    format!("{integer}.{fraction}")
}

/// The scaled price of an exact decimal string as [`decimal`] writes it, such as `0.24875621`.
pub(crate) fn parse_decimal(text: &str) -> Option<u64> {
    let (integer, fraction) = text.split_once('.')?;
    let scaled = format!("{integer}{fraction}")
        .parse::<u64>()
        .ok()
        .filter(|_| fraction.len() == 8 && integer.bytes().all(|byte| byte.is_ascii_digit()))?;
    (decimal(scaled) == text).then_some(scaled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_prices_render_exactly() {
        assert_eq!(decimal(24_875_621), "0.24875621");
        assert_eq!(decimal(100_000_000), "1.00000000");
        assert_eq!(decimal(1_234_500_000_001), "12345.00000001");
        assert_eq!(decimal(0), "0.00000000");
    }

    #[test]
    fn rendered_prices_parse_back_and_nothing_else_does() {
        for scaled in [24_875_621, 100_000_000, 1_234_500_000_001, 0] {
            assert_eq!(parse_decimal(&decimal(scaled)), Some(scaled));
        }
        for text in [
            "0.2487562",
            "00.24875621",
            "+0.24875621",
            "1",
            "1.000000000",
            ".24875621",
        ] {
            assert_eq!(parse_decimal(text), None, "{text}");
        }
    }
}
