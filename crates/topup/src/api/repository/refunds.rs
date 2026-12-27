//! Refunds: requested, marked paid, and canceled, each in one transaction with its audit row and
//! event.
//!
//! Each runs in a savepoint of the handler's transaction, ended by [`crate::db::settle`]: a refusal
//! then releases the deposit and refund rows before the answer. A handler that returns the error
//! drops its transaction, whose rollback can come after the answer, and the verification worker
//! would skip the rows still locked.

use std::str::FromStr;

use alloy_primitives::{Address as EvmAddress, B256, U256};
use sqlx::postgres::PgRow;
use sqlx::{Acquire, Postgres, Row};
use topup_core::money::AtomicAmount;
use topup_core::refund::{RefundDeposit, refund_eligibility};
use topup_core::route::RouteFile;
use uuid::Uuid;

use super::{insert_audit_tx, insert_audit_tx_with_reason};
use crate::api::AppState;
use crate::api::error::ApiError;
use crate::audit::Actor;
use crate::routes::RouteSet;
use crate::tenancy::Scope;

/// A refund request: the deposit, destination, and amount (the unrefunded remainder when absent).
pub struct NewRefund<'a> {
    /// The request's scope.
    pub scope: Scope,
    /// Deposit to refund.
    pub deposit_id: Uuid,
    /// The deposit's route, or the fallback route of an unrouted deposit.
    pub route: &'a RouteFile,
    /// Customer-controlled destination, already screened.
    pub destination: EvmAddress,
    /// Requested amount; `None` refunds the remainder.
    pub amount: Option<AtomicAmount>,
    /// The refund's validated metadata.
    pub metadata: &'a crate::metadata::Metadata,
    /// Audit actor.
    pub actor: &'a Actor,
}

/// Creates a `pending` refund after every policy check and returns its id: the deposit is final
/// and refundable, nothing pauses refunds, and the amount fits the deposit's remainder after its
/// pending and succeeded refunds, which it then reserves. Audited, and announced as
/// `refund.created`.
pub async fn request_refund<'c>(
    db: impl Acquire<'c, Database = Postgres>,
    routes: &RouteSet,
    refund: &NewRefund<'_>,
) -> Result<Uuid, ApiError> {
    let mut transaction = db.begin().await?;
    let result = request_refund_in(&mut transaction, routes, refund).await;
    crate::db::settle(transaction, result).await
}

async fn request_refund_in(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    routes: &RouteSet,
    refund: &NewRefund<'_>,
) -> Result<Uuid, ApiError> {
    let row = sqlx::query(
        r#"
        SELECT deposit.amount_atomic::text AS amount_atomic, deposit.state, deposit.reason,
               deposit.chain_id, deposit.final_at IS NOT NULL AS is_final,
               deposit.sanctions_hit_at IS NOT NULL AS sanctions_hit,
               customer.paused_scopes AS customer_scopes,
               account.paused_scopes AS account_scopes,
               COALESCE(route_pause.paused_scopes, '{}') AS route_scopes
        FROM deposits AS deposit
        JOIN customers AS customer ON customer.id = deposit.customer_id
        JOIN accounts AS account ON account.id = deposit.account_id
        LEFT JOIN route_pauses AS route_pause ON route_pause.route = COALESCE(deposit.route, $4)
        WHERE deposit.id = $1 AND deposit.account_id = $2 AND deposit.livemode = $3
        FOR UPDATE OF deposit, customer
        "#,
    )
    .bind(refund.deposit_id)
    .bind(refund.scope.account_id())
    .bind(refund.scope.livemode())
    .bind(&refund.route.route)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or_else(|| ApiError::not_found().with_param("deposit"))?;

    let customer_scopes: Vec<String> = row.try_get("customer_scopes")?;
    let account_scopes: Vec<String> = row.try_get("account_scopes")?;
    let route_scopes: Vec<String> = row.try_get("route_scopes")?;
    if [&customer_scopes, &account_scopes, &route_scopes]
        .into_iter()
        .any(|scopes| scopes.iter().any(|scope| scope == "refunds"))
    {
        return Err(ApiError::paused("refund requests are paused"));
    }

    // A sanctions hit on a delivered credit preserves its outcome, but not refund eligibility.
    if row.try_get::<bool, _>("sanctions_hit")? {
        return Err(ApiError::deposit_not_refundable());
    }

    let deposit_amount = parse_atomic(row.try_get::<String, _>("amount_atomic")?)?;
    // The dust floor of the terms that govern the deposit, or the route's default for one no
    // terms govern (docs/design/payment-settings.md §9).
    let min_refund =
        crate::payment_config::refund_floor(transaction, routes, refund.deposit_id, refund.route)
            .await?;
    refund_eligibility(refund_deposit_from_row(&row, min_refund)?)
        .map_err(|_| ApiError::deposit_not_refundable())?;
    // Nothing is paid back for a deposit that could still be reversed.
    if !row.try_get::<bool, _>("is_final")? {
        return Err(ApiError::deposit_not_final());
    }
    let chain_id: i64 = row.try_get("chain_id")?;

    let reserved = sqlx::query_scalar::<_, String>(
        r#"
        SELECT COALESCE(sum(amount_atomic), 0)::text
        FROM refunds
        WHERE deposit_id = $1 AND status IN ('pending', 'succeeded')
        "#,
    )
    .bind(refund.deposit_id)
    .fetch_one(&mut **transaction)
    .await?;
    let remaining = deposit_amount
        .checked_sub(parse_atomic(reserved)?)
        .ok_or_else(ApiError::internal)?;
    let amount = refund.amount.map_or(remaining, AtomicAmount::value);
    if amount.is_zero() {
        return Err(ApiError::amount_too_small(
            "amount_atomic",
            "nothing is left to refund",
        ));
    }
    if amount > remaining {
        return Err(ApiError::amount_too_large(
            "amount_atomic",
            format!("at most {remaining} base units are left to refund"),
        ));
    }

    let refund_id = Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO refunds
            (id, account_id, livemode, chain_id, deposit_id, amount_atomic, destination_address,
             status, metadata)
        VALUES ($1, $2, $3, $4, $5, $6::text::numeric, $7, 'pending', $8)
        "#,
    )
    .bind(refund_id)
    .bind(refund.scope.account_id())
    .bind(refund.scope.livemode())
    .bind(chain_id)
    .bind(refund.deposit_id)
    .bind(amount.to_string())
    .bind(format!("{:#x}", refund.destination))
    .bind(sqlx::types::Json(refund.metadata))
    .execute(&mut **transaction)
    .await?;
    insert_audit_tx(
        transaction,
        Some(refund.scope.account_id()),
        refund.actor,
        "refund.create",
        &refund_subject(refund_id),
    )
    .await?;
    let event = crate::db::NewOutboxEvent::new(
        "refund.created",
        refund.scope,
        crate::db::EventObject::Refund(refund_id),
        refund.actor,
    );
    crate::db::enqueue_in(transaction, routes, &event, None).await?;
    Ok(refund_id)
}

fn refund_subject(refund_id: Uuid) -> String {
    format!(
        "refund:{}",
        crate::ids::format(crate::ids::REFUND, refund_id)
    )
}

/// The merchant's payment of a pending refund.
pub struct RefundPayment<'a> {
    /// The request's scope.
    pub scope: Scope,
    /// The refund it pays.
    pub refund_id: Uuid,
    /// The transaction that pays it.
    pub tx_hash: B256,
    /// The log of the paying transfer, when the merchant names it.
    pub receipt_log_index: Option<u64>,
    /// A candidate that may have replaced `tx_hash`.
    pub replacement: Option<B256>,
    /// The sender and nonce recovered from the signed original.
    pub original_origin: Option<(EvmAddress, u64)>,
    /// Audit actor.
    pub actor: &'a Actor,
}

/// Attaches the merchant's refund transaction to a pending refund; the verification worker checks
/// it at finality. Repeating the same transaction is a no-op; another one is
/// `refund_unexpected_state`, since only the verification outcome ends a refund with a
/// transaction attached. An optional replacement candidate does not change the attachment or
/// consume quota; only the worker's positive finalized proof ends the refund with it. Audited, and
/// announced as `refund.updated`.
pub async fn mark_refund_paid<'c>(
    db: impl Acquire<'c, Database = Postgres>,
    state: &AppState,
    payment: &RefundPayment<'_>,
) -> Result<(), ApiError> {
    let mut transaction = db.begin().await?;
    let result = mark_refund_paid_in(&mut transaction, state, payment).await;
    crate::db::settle(transaction, result).await
}

async fn mark_refund_paid_in(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    state: &AppState,
    payment: &RefundPayment<'_>,
) -> Result<(), ApiError> {
    let &RefundPayment {
        scope,
        refund_id,
        actor,
        ..
    } = payment;
    let clear = crate::refunds::lock_refund_deposit(transaction, scope, refund_id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if !clear {
        return Err(ApiError::deposit_not_refundable());
    }
    let (status, current_hash, current_log, replaced_hash) =
        locked_refund(transaction, scope, refund_id)
            .await?
            .ok_or_else(ApiError::not_found)?;
    let tx_hash = format!("{:#x}", payment.tx_hash);
    let receipt_log_index = payment
        .receipt_log_index
        .map(|index| {
            i64::try_from(index).map_err(|_| {
                ApiError::invalid_param("receipt_log_index", "receipt_log_index is too large")
            })
        })
        .transpose()?;
    if let Some(current) = current_hash {
        // The finalized replacement that paid the refund took its transaction's place: repeating
        // the attachment of the original, with or without that replacement, is still a no-op.
        if status == "succeeded"
            && replaced_hash.as_ref() == Some(&tx_hash)
            && payment
                .replacement
                .is_none_or(|replacement| format!("{replacement:#x}") == current)
        {
            return Ok(());
        }
        let same =
            current == tx_hash && receipt_log_index.is_none_or(|index| current_log == Some(index));
        if same && status != "canceled" {
            if let Some(replacement) = payment.replacement {
                return attach_replacement(
                    transaction,
                    &state.routes,
                    payment,
                    &tx_hash,
                    &status,
                    replacement,
                )
                .await;
            }
            return Ok(());
        }
        return Err(ApiError::refund_unexpected_state(if status == "pending" {
            "already marked paid with another transaction".to_owned()
        } else {
            status
        }));
    }
    if status != "pending" {
        return Err(ApiError::refund_unexpected_state(status));
    }
    if payment.replacement.is_some() {
        return Err(ApiError::invalid_param(
            "replacement_transaction_hash",
            "attach the original transaction first",
        ));
    }
    // Serialize admission across this environment. Idempotent attachments returned above do
    // not claim quota. Count after acquiring the lock so competing transactions see commits.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('refund-attachment-budget', 0))")
        .execute(&mut **transaction)
        .await?;
    let (pending, recent, account_pending): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'pending' AND tx_hash IS NOT NULL), \
         count(*) FILTER (WHERE paid_at > statement_timestamp() - interval '24 hours'), \
         count(*) FILTER (WHERE status='pending' AND tx_hash IS NOT NULL AND account_id=$1) FROM refunds",
    )
    .bind(scope.account_id())
    .fetch_one(&mut **transaction)
    .await?;
    if account_pending >= i64::from(state.max_attached_pending_refunds_per_account.get()) {
        return Err(ApiError::refund_attachment_limit_exceeded(
            "the account's attached-pending refund limit is reached; contact the operator",
        ));
    }
    if pending >= i64::from(state.max_attached_pending_refunds.get()) {
        return Err(ApiError::refund_attachment_limit_exceeded(
            "the environment's attached-pending refund limit is reached; contact the operator",
        ));
    }
    if recent >= i64::from(state.max_refund_attachments_per_day) {
        return Err(ApiError::refund_attachment_limit_exceeded(
            "the environment's rolling 24-hour refund attachment limit is reached; contact the operator",
        ));
    }
    let object = crate::db::EventObject::Refund(refund_id);
    let before = crate::db::render(transaction, &state.routes, scope, object).await?;
    let updated = sqlx::query(
        r#"
        UPDATE refunds
        SET tx_hash = $2, receipt_log_index = $3, paid_at = clock_timestamp(), next_check_at = now(),
            updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(refund_id)
    .bind(&tx_hash)
    .bind(receipt_log_index)
    .execute(&mut **transaction)
    .await;
    match updated {
        Ok(_) => {}
        Err(sqlx::Error::Database(error))
            if error.constraint() == Some("refunds_transfer_unique") =>
        {
            return Err(ApiError::transfer_already_used());
        }
        Err(error) => return Err(error.into()),
    }
    insert_audit_tx_with_reason(
        transaction,
        Some(scope.account_id()),
        actor,
        "refund.mark_paid",
        &refund_subject(refund_id),
        &tx_hash,
    )
    .await?;
    let event = crate::db::NewOutboxEvent::new("refund.updated", scope, object, actor);
    crate::db::enqueue_in(transaction, &state.routes, &event, Some(&before)).await?;
    Ok(())
}

/// Stores one candidate without changing the attachment, reservation, or quota accounting.
async fn attach_replacement(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    routes: &RouteSet,
    payment: &RefundPayment<'_>,
    original: &str,
    status: &str,
    replacement: B256,
) -> Result<(), ApiError> {
    let &RefundPayment {
        scope,
        refund_id,
        actor,
        ..
    } = payment;
    let replacement = format!("{replacement:#x}");
    if replacement == original {
        return Err(ApiError::invalid_param(
            "replacement_transaction_hash",
            "replacement must differ from the original",
        ));
    }
    let (existing, attempts, can_renew): (Option<String>, i16, bool) = sqlx::query_as(
        "SELECT replacement_hash, replacement_attempts, \
         COALESCE(replacement_started_at <= statement_timestamp() - interval '24 hours',false) \
         FROM refunds WHERE id=$1",
    )
    .bind(refund_id)
    .fetch_one(&mut **transaction)
    .await?;
    if status == "pending"
        && let Some((sender, nonce)) = payment.original_origin
    {
        let updated = sqlx::query("UPDATE refunds SET tx_from=$2,tx_nonce=$3::text::numeric,updated_at=now() WHERE id=$1 AND tx_from IS NULL")
            .bind(refund_id).bind(format!("{sender:#x}")).bind(nonce.to_string())
            .execute(&mut **transaction).await?;
        if updated.rows_affected() == 1 {
            insert_audit_tx_with_reason(
                transaction,
                Some(scope.account_id()),
                actor,
                "refund.record_signed_origin",
                &refund_subject(refund_id),
                original,
            )
            .await?;
        }
    }
    if existing.as_deref() == Some(replacement.as_str()) {
        // Repeats never interrupt an active epoch or silently create another before 24 h.
        if status != "pending" || attempts < crate::refunds::MAX_REPLACEMENT_ATTEMPTS || !can_renew
        {
            return Ok(());
        }
    } else if existing.is_some()
        && (attempts < crate::refunds::MAX_REPLACEMENT_ATTEMPTS || !can_renew)
    {
        return Err(ApiError::refund_unexpected_state(
            "the replacement candidate's recovery epoch has not exhausted or is less than 24 hours old".to_owned(),
        ));
    }
    if status != "pending" {
        return Err(ApiError::refund_unexpected_state(status.to_owned()));
    }
    let object = crate::db::EventObject::Refund(refund_id);
    let before = crate::db::render(transaction, routes, scope, object).await?;
    sqlx::query("UPDATE refunds SET replacement_hash=$2, replacement_attempts=0, replacement_started_at=clock_timestamp(), observed_block=NULL, next_check_at=now(), updated_at=now() WHERE id=$1")
        .bind(refund_id).bind(&replacement).execute(&mut **transaction).await?;
    insert_audit_tx_with_reason(
        transaction,
        Some(scope.account_id()),
        actor,
        "refund.attach_replacement",
        &refund_subject(refund_id),
        &replacement,
    )
    .await?;
    let event = crate::db::NewOutboxEvent::new("refund.updated", scope, object, actor);
    crate::db::enqueue_in(transaction, routes, &event, Some(&before)).await?;
    Ok(())
}

/// Cancels a pending refund without a transaction attached, releasing its reservation; canceling a
/// canceled refund is a no-op. Once `mark_paid` attached a transaction, the refund stays reserved
/// until verification ends it, so that the merchant cannot pay the deposit back twice. Audited,
/// and announced as `refund.updated`.
pub async fn cancel_refund<'c>(
    db: impl Acquire<'c, Database = Postgres>,
    routes: &RouteSet,
    scope: Scope,
    refund_id: Uuid,
    actor: &Actor,
) -> Result<(), ApiError> {
    let mut transaction = db.begin().await?;
    let result = cancel_refund_in(&mut transaction, routes, scope, refund_id, actor).await;
    crate::db::settle(transaction, result).await
}

async fn cancel_refund_in(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    routes: &RouteSet,
    scope: Scope,
    refund_id: Uuid,
    actor: &Actor,
) -> Result<(), ApiError> {
    let (status, tx_hash, ..) = locked_refund(transaction, scope, refund_id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    match status.as_str() {
        "canceled" => return Ok(()),
        "pending" if tx_hash.is_some() => {
            return Err(ApiError::refund_unexpected_state(
                "marked paid: its reservation remains until finalized verification resolves it",
            ));
        }
        "pending" => {}
        _ => return Err(ApiError::refund_unexpected_state(status)),
    }
    let object = crate::db::EventObject::Refund(refund_id);
    let before = crate::db::render(transaction, routes, scope, object).await?;
    sqlx::query("UPDATE refunds SET status = 'canceled', updated_at = now() WHERE id = $1")
        .bind(refund_id)
        .execute(&mut **transaction)
        .await?;
    insert_audit_tx(
        transaction,
        Some(scope.account_id()),
        actor,
        "refund.cancel",
        &refund_subject(refund_id),
    )
    .await?;
    let event = crate::db::NewOutboxEvent::new("refund.updated", scope, object, actor);
    crate::db::enqueue_in(transaction, routes, &event, Some(&before)).await?;
    Ok(())
}

/// A refund's status, transaction, log, and the original transaction a finalized replacement ended.
type LockedRefund = (String, Option<String>, Option<i64>, Option<String>);

/// The scope's refund `refund_id`, locked.
async fn locked_refund(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    scope: Scope,
    refund_id: Uuid,
) -> Result<Option<LockedRefund>, ApiError> {
    Ok(sqlx::query_as(
        r#"
        SELECT status, tx_hash, receipt_log_index,
               confirmation_evidence ->> 'original_transaction_hash'
        FROM refunds
        WHERE id = $1 AND account_id = $2 AND livemode = $3
        FOR UPDATE
        "#,
    )
    .bind(refund_id)
    .bind(scope.account_id())
    .bind(scope.livemode())
    .fetch_optional(&mut **transaction)
    .await?)
}

fn parse_atomic(value: String) -> Result<U256, ApiError> {
    U256::from_str(&value).map_err(|_| ApiError::internal())
}

fn refund_deposit_from_row(
    row: &PgRow,
    min_refund: AtomicAmount,
) -> Result<RefundDeposit, ApiError> {
    let state: String = row.try_get("state")?;
    let reason: Option<String> = row.try_get("reason")?;
    Ok(RefundDeposit {
        state: crate::db::parse_state(&state).map_err(|_| ApiError::internal())?,
        reason: crate::db::parse_reason(reason.as_deref()).map_err(|_| ApiError::internal())?,
        amount: AtomicAmount::new(parse_atomic(row.try_get("amount_atomic")?)?),
        min_refund,
    })
}
