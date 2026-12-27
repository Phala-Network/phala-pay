//! Refunds as the API returns them (`GET /v1/refunds/{id}`).

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::types::Json as JsonColumn;
use sqlx::{FromRow, PgExecutor};
use utoipa::ToSchema;
use uuid::Uuid;

use super::ObjectError;
use super::deposit::ExpandableDeposit;
use crate::ids;
use crate::metadata::Metadata;
use crate::tenancy::Scope;

/// A refund of (part of) a deposit to the customer, which the merchant pays from the treasury of
/// the deposit's address and attaches with `mark_paid` (design D5).
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct Refund {
    /// `re_` id.
    pub id: String,
    /// Always `refund`.
    pub object: String,
    /// Whether the refund was requested with a live key.
    pub livemode: bool,
    /// The refunded deposit: its `dep_` id, or the object with `expand[]=deposit`.
    pub deposit: ExpandableDeposit,
    /// Token amount in base units, as a decimal string.
    pub amount_atomic: String,
    /// Destination address.
    pub destination_address: String,
    /// The treasury the refund must be paid from: the one the deposit's address pays, which may
    /// differ from the account's current treasury.
    pub treasury: String,
    /// `pending` (awaiting payment, or its transaction's finality), `succeeded` (the transfer is
    /// final), `failed` (the attached transaction does not pay the refund; see
    /// `failure_reason`), or `canceled` (only before a transaction is attached). A refund marked
    /// paid stays `pending`, reserving its amount of the deposit, until it is `succeeded` or
    /// `failed`.
    pub status: String,
    /// Why the refund failed: `transaction_failed`, `transfer_not_found`, `sender_mismatch`,
    /// `destination_mismatch`, `amount_mismatch`, or `transfer_already_used`.
    /// `transaction_dropped` requires a distinct replacement finalized on both providers with
    /// the original transaction's dual-verified sender and nonce, which does not pay the refund.
    /// Historical refunds may retain `transaction_not_found`; missing transactions remain pending
    /// and alert after 24 hours.
    /// New values may be added.
    pub failure_reason: Option<String>,
    /// The attached refund transaction, once marked paid; the finalized replacement of it, if that
    /// paid the refund.
    pub transaction_hash: Option<String>,
    /// Position of the paying `Transfer` log among the logs of the transaction's receipt: as named
    /// when marked paid, or found at verification.
    pub receipt_log_index: Option<u64>,
    /// Request time, Unix seconds.
    pub created: i64,
    /// Your key/value pairs ([metadata](https://docs.stripe.com/api/metadata)); `{}` when none.
    pub metadata: std::collections::BTreeMap<String, String>,
}

/// The joined columns used by both refund reads and list pages.
macro_rules! select_refund {
    () => {
        r#"
        SELECT refund.id, refund.livemode, refund.deposit_id, refund.amount_atomic::text AS amount_atomic,
               refund.destination_address, address.treasury, refund.status,
               refund.failure_reason, refund.tx_hash, refund.receipt_log_index,
               refund.created_at,
               refund.metadata
        FROM refunds AS refund
        JOIN deposits AS deposit ON deposit.id = refund.deposit_id
        JOIN addresses AS address ON address.id = deposit.address_id
        "#
    };
}
pub(crate) use select_refund;

/// The scope's refund `id`, if it exists.
pub(crate) async fn find_refund<'e>(
    executor: impl PgExecutor<'e>,
    scope: Scope,
    id: Uuid,
) -> Result<Option<Refund>, ObjectError> {
    let row = sqlx::query_as::<_, RefundRow>(concat!(
        select_refund!(),
        " WHERE refund.id = $1 AND refund.account_id = $2 AND refund.livemode = $3"
    ))
    .bind(id)
    .bind(scope.account_id())
    .bind(scope.livemode())
    .fetch_optional(executor)
    .await?;
    row.map(refund_object).transpose()
}

pub(crate) fn refund_object(row: RefundRow) -> Result<Refund, ObjectError> {
    Ok(Refund {
        id: ids::format(ids::REFUND, row.id),
        object: "refund".to_owned(),
        livemode: row.livemode,
        deposit: ExpandableDeposit::Id(ids::format(ids::DEPOSIT, row.deposit_id)),
        amount_atomic: row.amount_atomic,
        destination_address: row.destination_address,
        treasury: row.treasury,
        status: row.status,
        failure_reason: row.failure_reason,
        transaction_hash: row.tx_hash,
        receipt_log_index: row
            .receipt_log_index
            .map(u64::try_from)
            .transpose()
            .map_err(|_| ObjectError::Invariant)?,
        created: row.created_at.timestamp(),
        metadata: row.metadata.0,
    })
}

#[derive(FromRow)]
pub(crate) struct RefundRow {
    id: Uuid,
    livemode: bool,
    deposit_id: Uuid,
    amount_atomic: String,
    destination_address: String,
    treasury: String,
    status: String,
    failure_reason: Option<String>,
    tx_hash: Option<String>,
    receipt_log_index: Option<i64>,
    created_at: DateTime<Utc>,
    metadata: JsonColumn<Metadata>,
}
