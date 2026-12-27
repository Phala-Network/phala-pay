//! The objects of the merchant API: their types, and how each is rendered from what is stored.
//!
//! The API returns them and a webhook event carries the object it is about, so both render an
//! object here. Nothing in this module depends on HTTP.

mod account;
mod api_key;
pub(crate) mod cents;
mod deposit;
mod payment;
mod payment_settings;
mod quote;
mod refund;
mod treasury;
mod webhook_endpoint;

use serde_json::Value;
use sqlx::PgConnection;

use crate::db::EventObject;
use crate::routes::RouteSet;
use crate::tenancy::Scope;

pub(crate) use account::find_account;
pub use account::{AccountObject, WebhookKeyVersion};
pub use api_key::ApiKeyObject;
pub(crate) use api_key::api_key_object;
pub(crate) use deposit::{
    DEPOSIT_STATUSES, DepositRow, decimal_u256, deposit_object, find_deposit, scoped_deposit_query,
};
pub use deposit::{
    Deposit, DepositAdmin, DepositEventDelivery, DepositTransition, ExpandableDeposit,
};
pub use payment::Payment;
pub(crate) use payment::{QuotePayments, estimated_final_at, quote_payment};
pub(crate) use payment_settings::payment_settings_object;
pub use payment_settings::{
    AvailableAsset, AvailableChain, AvailableConfirmations, BoundsAtomic, BoundsU64,
    PaymentSettingsAsset, PaymentSettingsChain, PaymentSettingsObject,
};
pub(crate) use quote::find_quote;
pub use quote::{ExpandableQuote, Quote, QuoteTerms};
pub(crate) use quote::{
    parse_decimal, payment_uri, quote_object, quote_route, quote_status, render_quote,
};
pub use refund::Refund;
pub(crate) use refund::{RefundRow, find_refund, refund_object, select_refund};
pub use treasury::Treasury;
pub(crate) use treasury::treasury_object;
pub use webhook_endpoint::{DeliveryAttempt, WebhookEndpointObject};

/// A failure to render an object.
#[derive(Debug, thiserror::Error)]
pub enum ObjectError {
    /// Stored data violated an internal invariant.
    #[error("stored data of the object is invalid")]
    Invariant,
    /// PostgreSQL failed.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The API representation of the object an event is about, as `GET /v1/deposits/{id}`,
/// `GET /v1/quotes/{id}`, `GET /v1/refunds/{id}`, `GET /v1/api_keys/{id}`,
/// `GET /v1/treasuries/{id}`, `GET /v1/webhook_endpoints/{id}`, or `GET /v1/account` returns it to
/// `scope`, read on `connection` (the transaction recording the event). `Ok(None)` means the
/// object does not exist in `scope`; `Err(())` means rendering failed and was logged.
pub(crate) async fn render(
    connection: &mut PgConnection,
    routes: &RouteSet,
    scope: Scope,
    object: EventObject,
) -> Result<Option<Value>, ()> {
    let rendered = match object {
        EventObject::Deposit(id) => find_deposit(&mut *connection, routes, scope, id)
            .await
            .map(|deposit| deposit.map(serde_json::to_value)),
        EventObject::Quote(id) => find_quote(connection, routes, scope, id)
            .await
            .map(|quote| quote.map(serde_json::to_value)),
        EventObject::Refund(id) => find_refund(&mut *connection, scope, id)
            .await
            .map(|refund| refund.map(serde_json::to_value)),
        EventObject::ApiKey(id) => crate::api_keys::get(&mut *connection, scope, id)
            .await
            .map(|key| key.map(|key| serde_json::to_value(api_key_object(&key, None))))
            .map_err(ObjectError::from),
        EventObject::Treasury(id) => crate::treasuries::get_in(connection, scope, id)
            .await
            .map(|treasury| {
                treasury.map(|treasury| serde_json::to_value(treasury_object(&treasury)))
            })
            .map_err(|_| ObjectError::Invariant),
        EventObject::Account(id) if id == scope.account_id() => find_account(connection, scope)
            .await
            .map(|account| account.map(serde_json::to_value)),
        EventObject::Account(_) => Ok(None),
        EventObject::PaymentSettings(id) if id == scope.account_id() => {
            payment_settings_object(connection, routes, scope)
                .await
                .map(|settings| Some(serde_json::to_value(settings)))
        }
        EventObject::PaymentSettings(_) => Ok(None),
        EventObject::WebhookEndpoint(id) => {
            crate::webhook_endpoints::find_any(connection, scope, id)
                .await
                .map(|endpoint| endpoint.map(serde_json::to_value))
                .map_err(ObjectError::from)
        }
    };
    match rendered {
        Ok(Some(Ok(value))) => Ok(Some(value)),
        Ok(None) => Ok(None),
        Ok(Some(Err(error))) => {
            tracing::error!(%error, "event object serialization failed");
            Err(())
        }
        Err(error) => {
            tracing::error!(object = ?object, %error, "event object rendering failed");
            Err(())
        }
    }
}
