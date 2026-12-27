//! API-specific PostgreSQL queries.
//!
//! Merchant queries take the request's [`Scope`] and filter every tenant table on its account and
//! mode, so another tenant's row answers like a missing one. The admin functions below them act
//! for the operator across accounts and are reachable only through the admin-key router.

pub mod accounts;
pub mod daily_report;
pub mod refunds;

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres};
use topup_adapters::http_signature::MAX_CLOCK_SKEW_SECONDS;
use uuid::Uuid;

use crate::audit::{self, Actor};
use crate::db::Customer;
use crate::routes::RouteSet;
use crate::tenancy::Scope;

use super::auth::VerifiedSignature;
use super::error::ApiError;
use super::models::{
    DepositAdmin, DepositEventDelivery, DepositTransition, NudgeResponse,
    ReconciliationBlockLiftResponse, ReconciliationBlockReport,
};

/// Records a verified request signature exactly once within the acceptance window. The window is
/// checked again here, by the database clock, since reading the body took time. Records outlive it
/// by five minutes, far longer than a request may run, so no cleanup can remove the record of a
/// signature that an insert still accepts.
pub async fn record_signature(
    pool: &PgPool,
    signature: &VerifiedSignature,
) -> Result<(), ApiError> {
    let mut transaction = pool.begin().await?;
    sqlx::query("DELETE FROM seen_signatures WHERE created < now() - interval '10 minutes'")
        .execute(&mut *transaction)
        .await?;
    // `clock_timestamp()`, not the transaction's start: the cleanup above may have waited.
    let (fresh, inserted): (bool, bool) = sqlx::query_as(
        r#"
        WITH freshness AS MATERIALIZED (
            SELECT abs(floor(extract(epoch FROM clock_timestamp()))
                       - extract(epoch FROM $3::timestamptz)) <= $4 AS fresh
        ), inserted AS (
            INSERT INTO seen_signatures (kid, signature_hash, created)
            SELECT $1, $2, $3 FROM freshness WHERE fresh
            ON CONFLICT DO NOTHING
            RETURNING 1
        )
        SELECT fresh, EXISTS (SELECT 1 FROM inserted) FROM freshness
        "#,
    )
    .bind(&signature.kid)
    .bind(signature.signature_hash.as_slice())
    .bind(signature.created)
    .bind(i64::try_from(MAX_CLOCK_SKEW_SECONDS).map_err(|_| ApiError::internal())?)
    .fetch_one(&mut *transaction)
    .await?;
    if !fresh {
        return Err(ApiError::unauthorized());
    }
    if !inserted {
        return Err(ApiError::signature_replayed());
    }
    transaction.commit().await?;
    Ok(())
}

/// Finds or creates the customer `client_reference_id` of `scope`.
pub async fn ensure_customer(
    pool: &PgPool,
    scope: Scope,
    client_reference_id: &str,
) -> Result<Customer, ApiError> {
    sqlx::query(
        r#"
        INSERT INTO customers (id, account_id, livemode, client_reference_id)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (account_id, livemode, client_reference_id) DO NOTHING
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(scope.account_id())
    .bind(scope.livemode())
    .bind(client_reference_id)
    .execute(pool)
    .await?;
    find_customer(pool, scope, client_reference_id)
        .await?
        .ok_or_else(ApiError::internal)
}

/// Finds the customer `client_reference_id` of `scope`.
pub async fn find_customer(
    pool: &PgPool,
    scope: Scope,
    client_reference_id: &str,
) -> Result<Option<Customer>, ApiError> {
    let row = sqlx::query_as::<_, CustomerRow>(
        r#"
        SELECT id, account_id, livemode, client_reference_id, paused_scopes
        FROM customers
        WHERE account_id = $1 AND livemode = $2 AND client_reference_id = $3
        "#,
    )
    .bind(scope.account_id())
    .bind(scope.livemode())
    .bind(client_reference_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(Into::into))
}

/// A deposit's account, mode, and internals with its transitions and events, for the operator:
/// `None` for an unknown deposit.
pub async fn admin_deposit(
    pool: &PgPool,
    deposit_id: Uuid,
) -> Result<Option<(Scope, DepositAdmin)>, ApiError> {
    let row = sqlx::query_as::<_, DepositAdminRow>(
        r#"
        SELECT deposit.account_id, deposit.livemode, account.public_id AS account,
               deposit.state, deposit.route, deposit.route_version, deposit.receipt_log_index,
               deposit.block_time, deposit.final_at, deposit.price_scaled::text AS price_scaled,
               deposit.updated_at, deposit.settings_revision_id, deposit.settings_hold_id
        FROM deposits AS deposit
        JOIN accounts AS account ON account.id = deposit.account_id
        WHERE deposit.id = $1
        "#,
    )
    .bind(deposit_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let transitions = sqlx::query_as::<_, DepositTransitionRow>(
        r#"
        SELECT id, from_state, to_state, attempt, evidence, created_at
        FROM transitions
        WHERE deposit_id = $1
        ORDER BY created_at, id
        "#,
    )
    .bind(deposit_id)
    .fetch_all(pool)
    .await?;
    let events = sqlx::query_as::<_, DepositEventRow>(
        r#"
        SELECT event.id, event.type AS event_type, event.created AS created_at,
               (SELECT CASE WHEN bool_and(delivery.delivered_at IS NOT NULL)
                            THEN max(delivery.delivered_at) END
                FROM webhook_deliveries AS delivery
                WHERE delivery.event_id = event.id) AS delivered_at
        FROM events AS event
        WHERE event.object_type = 'deposit' AND event.object_id = $1
        ORDER BY event.created, event.id
        "#,
    )
    .bind(deposit_id)
    .fetch_all(pool)
    .await?;
    let admin = DepositAdmin {
        account: row.account,
        state: row.state,
        route: row.route,
        route_version: row
            .route_version
            .map(u64::try_from)
            .transpose()
            .map_err(|_| ApiError::internal())?,
        settings_revision: row
            .settings_revision_id
            .map(|id| crate::ids::format("psrev_", id)),
        settings_hold: row.settings_hold_id,
        receipt_log_index: u64::try_from(row.receipt_log_index)
            .map_err(|_| ApiError::internal())?,
        block_time: row.block_time,
        final_at: row.final_at,
        price_scaled: row.price_scaled,
        updated_at: row.updated_at,
        transitions: transitions.into_iter().map(Into::into).collect(),
        events: events.into_iter().map(Into::into).collect(),
    };
    Ok(Some((Scope::new(row.account_id, row.livemode), admin)))
}

/// Makes a deposit the pump processes (`detected` or `confirmed`) immediately claimable without
/// changing its state; any other state is `400 deposit_unexpected_state`, since the pump never
/// claims it.
pub async fn nudge_deposit(
    pool: &PgPool,
    deposit_id: Uuid,
    actor: &Actor,
) -> Result<NudgeResponse, ApiError> {
    let mut transaction = pool.begin().await?;
    let state: String = sqlx::query_scalar("SELECT state FROM deposits WHERE id = $1 FOR UPDATE")
        .bind(deposit_id)
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if !matches!(state.as_str(), "detected" | "confirmed") {
        // Awaited, so the deposit is unlocked before the refusal is answered.
        transaction.rollback().await?;
        return Err(ApiError::deposit_unexpected_state(&state));
    }
    let (next_attempt_at, account_id) = sqlx::query_as::<_, (DateTime<Utc>, Uuid)>(
        r#"
        UPDATE deposits SET next_attempt_at = now() WHERE id = $1
        RETURNING next_attempt_at, account_id
        "#,
    )
    .bind(deposit_id)
    .fetch_one(&mut *transaction)
    .await?;
    insert_audit_tx(
        &mut transaction,
        Some(account_id),
        actor,
        "deposit_nudged",
        &format!(
            "deposit:{}",
            crate::ids::format(crate::ids::DEPOSIT, deposit_id)
        ),
    )
    .await?;
    transaction.commit().await?;
    Ok(NudgeResponse {
        deposit_id: crate::ids::format(crate::ids::DEPOSIT, deposit_id),
        next_attempt_at,
    })
}

/// Lifts a reconciliation block and appends an audit row, carrying the block, in the same
/// transaction.
///
/// Chain lifts require a fresh passing dual contract check before the audited lift. A repeated
/// lift of a lifted block returns the first lift without another audit row.
pub async fn lift_reconciliation_block(
    pool: &PgPool,
    routes: &RouteSet,
    block_key: &str,
    actor: &Actor,
    reason: &str,
) -> Result<ReconciliationBlockLiftResponse, ApiError> {
    let mut transaction = pool.begin().await?;
    let subject = format!("reconciliation_block:{block_key}");
    crate::db::rpc::lock_reconciliation_in(&mut transaction, block_key).await?;
    let block=sqlx::query_as::<_,ReconciliationBlockRow>("SELECT block_key,scope,chain_id,address_id,check_name,reason,created_at FROM reconciliation_blocks WHERE block_key=$1")
        .bind(block_key).fetch_optional(&mut *transaction).await?;
    if let Some(block) = block
        && block.scope == "chain"
    {
        let chain = u64::try_from(block.chain_id).map_err(|_| ApiError::chain_frozen())?;
        let a = routes
            .provider(chain, 0)
            .map_err(|_| ApiError::chain_frozen())?;
        let b = routes
            .provider(chain, 1)
            .map_err(|_| ApiError::chain_frozen())?;
        let checked = crate::contracts::check_pair(a, b, chain, routes.routes()).await;
        let passed = matches!(checked, Ok(crate::contracts::ContractCheck::Pass));
        a.contract_checked(passed);
        b.contract_checked(passed);
        if !passed {
            return Err(ApiError::chain_frozen());
        }
    }
    let lifted = sqlx::query_as::<_, ReconciliationBlockRow>(
        r#"
        DELETE FROM reconciliation_blocks
        WHERE block_key = $1
        RETURNING block_key, scope, chain_id, address_id, check_name, reason, created_at
        "#,
    )
    .bind(block_key)
    .fetch_optional(&mut *transaction)
    .await?;
    if let Some(block) = lifted {
        let evidence = serde_json::json!({
            "reason": reason,
            "block": {
                "scope": block.scope,
                "chain_id": block.chain_id,
                "address_id": block.address_id,
                "check": block.check_name,
                "reason": block.reason,
                "created_at": block.created_at,
            },
        });
        insert_audit_tx_with_reason(
            &mut transaction,
            None,
            actor,
            "reconciliation_block.lift",
            &subject,
            &evidence.to_string(),
        )
        .await?;
    }
    let lifted_at = sqlx::query_scalar::<_, DateTime<Utc>>(
        r#"
        SELECT created_at FROM audit
        WHERE action = 'reconciliation_block.lift' AND subject = $1
        ORDER BY created_at DESC
        LIMIT 1
        "#,
    )
    .bind(&subject)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or_else(ApiError::not_found)?;
    transaction.commit().await?;
    Ok(ReconciliationBlockLiftResponse {
        block_key: block_key.to_owned(),
        lifted_at,
    })
}

/// Adds or removes a customer's pause scopes and appends an audit row in the same transaction.
pub async fn mutate_customer_scopes(
    pool: &PgPool,
    customer: &Customer,
    requested: &[String],
    pause: bool,
    actor: &Actor,
) -> Result<Vec<String>, ApiError> {
    let mut transaction = pool.begin().await?;
    let current: Vec<String> =
        sqlx::query_scalar("SELECT paused_scopes FROM customers WHERE id = $1 FOR UPDATE")
            .bind(customer.id)
            .fetch_one(&mut *transaction)
            .await?;
    let updated = updated_scopes(current, requested, pause);
    sqlx::query("UPDATE customers SET paused_scopes = $2 WHERE id = $1")
        .bind(customer.id)
        .bind(&updated)
        .execute(&mut *transaction)
        .await?;
    insert_audit_tx(
        &mut transaction,
        Some(customer.account_id),
        actor,
        if pause { "pause" } else { "resume" },
        &format!("customer:{}", customer.id),
    )
    .await?;
    transaction.commit().await?;
    Ok(updated)
}

/// Adds or removes route pause scopes and appends the required administrative audit row.
pub async fn mutate_route_scopes(
    pool: &PgPool,
    route: &str,
    requested: &[String],
    pause: bool,
    actor: &Actor,
) -> Result<Vec<String>, ApiError> {
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "INSERT INTO route_pauses (route, paused_scopes) VALUES ($1, '{}') ON CONFLICT DO NOTHING",
    )
    .bind(route)
    .execute(&mut *transaction)
    .await?;
    let current: Vec<String> =
        sqlx::query_scalar("SELECT paused_scopes FROM route_pauses WHERE route = $1 FOR UPDATE")
            .bind(route)
            .fetch_one(&mut *transaction)
            .await?;
    let updated = updated_scopes(current, requested, pause);
    sqlx::query("UPDATE route_pauses SET paused_scopes = $2 WHERE route = $1")
        .bind(route)
        .bind(&updated)
        .execute(&mut *transaction)
        .await?;
    insert_audit_tx(
        &mut transaction,
        None,
        actor,
        if pause { "pause" } else { "resume" },
        &format!("route:{route}"),
    )
    .await?;
    transaction.commit().await?;
    Ok(updated)
}

/// Returns active pause scopes for a route, or an empty set when it has no pause row.
pub async fn route_paused_scopes(pool: &PgPool, route: &str) -> Result<Vec<String>, ApiError> {
    Ok(
        sqlx::query_scalar("SELECT paused_scopes FROM route_pauses WHERE route = $1")
            .bind(route)
            .fetch_optional(pool)
            .await?
            .unwrap_or_default(),
    )
}

#[derive(FromRow)]
struct CustomerRow {
    id: Uuid,
    account_id: Uuid,
    livemode: bool,
    client_reference_id: String,
    paused_scopes: Vec<String>,
}

impl From<CustomerRow> for Customer {
    fn from(row: CustomerRow) -> Self {
        Self {
            id: row.id,
            account_id: row.account_id,
            livemode: row.livemode,
            client_reference_id: row.client_reference_id,
            paused_scopes: row.paused_scopes,
        }
    }
}

#[derive(FromRow)]
struct DepositAdminRow {
    account_id: Uuid,
    livemode: bool,
    account: String,
    state: String,
    route: Option<String>,
    route_version: Option<i64>,
    receipt_log_index: i64,
    block_time: DateTime<Utc>,
    final_at: Option<DateTime<Utc>>,
    price_scaled: Option<String>,
    updated_at: DateTime<Utc>,
    settings_revision_id: Option<Uuid>,
    settings_hold_id: Option<Uuid>,
}

#[derive(FromRow)]
struct DepositTransitionRow {
    id: Uuid,
    from_state: String,
    to_state: String,
    attempt: i32,
    evidence: Value,
    created_at: DateTime<Utc>,
}

impl From<DepositTransitionRow> for DepositTransition {
    fn from(row: DepositTransitionRow) -> Self {
        Self {
            id: row.id,
            from_state: row.from_state,
            to_state: row.to_state,
            attempt: row.attempt,
            evidence: row.evidence,
            created_at: row.created_at,
        }
    }
}

#[derive(FromRow)]
struct DepositEventRow {
    id: Uuid,
    event_type: String,
    created_at: DateTime<Utc>,
    delivered_at: Option<DateTime<Utc>>,
}

impl From<DepositEventRow> for DepositEventDelivery {
    fn from(row: DepositEventRow) -> Self {
        Self {
            id: crate::outbox::webhook_id(row.id),
            event_type: row.event_type,
            created_at: row.created_at,
            delivered_at: row.delivered_at,
        }
    }
}

#[derive(FromRow)]
struct ReconciliationBlockRow {
    block_key: String,
    scope: String,
    chain_id: i64,
    address_id: Option<Uuid>,
    check_name: String,
    reason: String,
    created_at: DateTime<Utc>,
}

impl TryFrom<ReconciliationBlockRow> for ReconciliationBlockReport {
    type Error = ApiError;

    fn try_from(row: ReconciliationBlockRow) -> Result<Self, Self::Error> {
        Ok(Self {
            block_key: row.block_key,
            scope: row.scope,
            chain_id: count_u64(row.chain_id)?,
            address_id: row.address_id,
            check: row.check_name,
            reason: row.reason,
            created_at: row.created_at,
        })
    }
}

fn count_u64(value: i64) -> Result<u64, ApiError> {
    u64::try_from(value).map_err(|_| ApiError::internal())
}

fn updated_scopes(current: Vec<String>, requested: &[String], pause: bool) -> Vec<String> {
    let mut scopes = current.into_iter().collect::<BTreeSet<_>>();
    for scope in requested {
        if pause {
            scopes.insert(scope.clone());
        } else {
            scopes.remove(scope);
        }
    }
    scopes.into_iter().collect()
}

async fn insert_audit_tx(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    account_id: Option<Uuid>,
    actor: &Actor,
    action: &str,
    subject: &str,
) -> Result<(), ApiError> {
    insert_audit_tx_with_reason(
        transaction,
        account_id,
        actor,
        action,
        subject,
        "signed API request",
    )
    .await
}

async fn insert_audit_tx_with_reason(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    account_id: Option<Uuid>,
    actor: &Actor,
    action: &str,
    subject: &str,
    reason: &str,
) -> Result<(), ApiError> {
    audit::insert(
        &mut **transaction,
        &audit::Entry {
            account_id,
            actor,
            action,
            subject,
            reason,
        },
    )
    .await?;
    Ok(())
}
