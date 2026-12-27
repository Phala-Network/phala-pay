//! Accounts, as the operator creates, reads, and changes them.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::api::error::ApiError;
use crate::api::keys;
use crate::api_keys::{self, IssuedKey};
use crate::audit::{self, Actor};
use crate::routes::RouteSet;
use crate::tenancy::Scope;

/// An account as the admin API shows it.
#[derive(FromRow)]
pub struct AdminAccount {
    /// Account id.
    pub id: Uuid,
    /// `acct_…`.
    pub public_id: String,
    /// Display name.
    pub name: String,
    /// `{name, email}`.
    pub contact: Value,
    /// `{reference, reviewed_at, reviewed_by}`.
    pub due_diligence: Value,
    /// Live mode.
    pub charges_enabled: bool,
    /// Restricted for review.
    pub restricted: bool,
    /// Account-level pause scopes.
    pub paused_scopes: Vec<String>,
    /// Cap, in cents and per mode, on the credit of deposits credited before they are final.
    pub max_unfinalized_credit: i64,
    /// Creation time.
    pub created_at: DateTime<Utc>,
}

/// The columns of [`AdminAccount`].
macro_rules! admin_account_columns {
    () => {
        "id, public_id, name, contact, due_diligence, charges_enabled, restricted, \
         paused_scopes, max_unfinalized_credit, created_at"
    };
}

/// An account with the keys the admin request issued, each with its secret.
pub struct IssuedAccount {
    /// The account.
    pub account: AdminAccount,
    /// Its effective caps, test mode's then live mode's.
    pub limits: [crate::limits::Limits; 2],
    /// Keys issued by the request.
    pub api_keys: Vec<IssuedKey>,
}

/// A new account's values (design D8).
pub struct NewAccount<'a> {
    /// Display name.
    pub name: &'a str,
    /// `{name, email}`.
    pub contact: Value,
    /// `{reference, reviewed_at, reviewed_by}`.
    pub due_diligence: Value,
    /// Live mode.
    pub charges_enabled: bool,
}

/// Creates an account with the first secret key of test mode and, with `charges_enabled`, of
/// live mode, and the audit rows and `api_key.created` events, in one transaction. The merchant
/// registers its webhook endpoints itself (`/v1/webhook_endpoints`).
pub async fn create_account(
    pool: &PgPool,
    account: &NewAccount<'_>,
    actor: &Actor,
    reason: &str,
) -> Result<IssuedAccount, ApiError> {
    let mut transaction = pool.begin().await?;
    let created = sqlx::query_as::<_, AdminAccount>(concat!(
        "INSERT INTO accounts (id, name, contact, due_diligence, charges_enabled) \
         VALUES ($1, $2, $3, $4, $5) RETURNING ",
        admin_account_columns!()
    ))
    .bind(Uuid::new_v4())
    .bind(account.name)
    .bind(&account.contact)
    .bind(&account.due_diligence)
    .bind(account.charges_enabled)
    .fetch_one(&mut *transaction)
    .await?;
    audit::insert(
        &mut *transaction,
        &audit::Entry {
            account_id: Some(created.id),
            actor,
            action: "account.create",
            subject: &format!("account:{}", created.public_id),
            reason: &serde_json::json!({
                "reason": reason,
                "charges_enabled": account.charges_enabled,
                "due_diligence": account.due_diligence,
            })
            .to_string(),
        },
    )
    .await?;
    let modes: &[bool] = if account.charges_enabled {
        &[false, true]
    } else {
        &[false]
    };
    let mut issued = Vec::with_capacity(modes.len());
    for &livemode in modes {
        issued.push(
            api_keys::create_in(
                &mut transaction,
                Scope::new(created.id, livemode),
                "",
                actor,
                "the account's first key",
            )
            .await
            .map_err(keys::map_error)?,
        );
    }
    let limits = account_limits(&mut transaction, created.id).await?;
    transaction.commit().await?;
    Ok(IssuedAccount {
        account: created,
        limits,
        api_keys: issued,
    })
}

/// An account and its effective caps, for the operator's `GET /v1/admin/accounts/{account}`.
pub async fn admin_account(pool: &PgPool, account_id: Uuid) -> Result<IssuedAccount, ApiError> {
    let mut connection = pool.acquire().await?;
    let account = sqlx::query_as::<_, AdminAccount>(concat!(
        "SELECT ",
        admin_account_columns!(),
        " FROM accounts WHERE id = $1"
    ))
    .bind(account_id)
    .fetch_optional(&mut *connection)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let limits = account_limits(&mut connection, account_id).await?;
    Ok(IssuedAccount {
        account,
        limits,
        api_keys: Vec::new(),
    })
}

/// An admin update of an account; absent fields stay.
pub struct AccountChanges {
    /// Live mode.
    pub charges_enabled: Option<bool>,
    /// Restricted for review.
    pub restricted: Option<bool>,
    /// `{name, email}`.
    pub contact: Option<Value>,
    /// Cap on unfinalized credit, in cents.
    pub max_unfinalized_credit: Option<i64>,
    /// A change to the caps of one mode.
    pub limits: Option<(bool, crate::limits::LimitsChange)>,
}

/// The effective caps of `account_id`, test mode's then live mode's.
async fn account_limits(
    connection: &mut sqlx::PgConnection,
    account_id: Uuid,
) -> Result<[crate::limits::Limits; 2], ApiError> {
    let mut limits = [crate::limits::DEFAULT_TEST, crate::limits::DEFAULT_LIVE];
    for (livemode, slot) in [false, true].into_iter().zip(limits.iter_mut()) {
        *slot = crate::limits::load(connection, Scope::new(account_id, livemode))
            .await
            .map_err(limits_error)?;
    }
    Ok(limits)
}

fn limits_error(error: crate::limits::LimitsError) -> ApiError {
    match error {
        crate::limits::LimitsError::OutOfRange(field) => ApiError::invalid_param(
            format!("limits.{field}"),
            format!("{field} is out of range"),
        ),
        crate::limits::LimitsError::Invalid => {
            tracing::error!("account_limits holds an invalid value");
            ApiError::internal()
        }
        crate::limits::LimitsError::Database(error) => ApiError::from(error),
    }
}

/// Applies `changes`, with an audit row and an `account.updated` event per enabled mode, in one
/// transaction; an update that changes nothing writes nothing. Enabling live mode for an account
/// without a live key issues its first live key.
pub async fn update_account(
    pool: &PgPool,
    routes: &RouteSet,
    account_id: Uuid,
    changes: &AccountChanges,
    actor: &Actor,
    reason: &str,
) -> Result<IssuedAccount, ApiError> {
    let mut transaction = pool.begin().await?;
    let before = sqlx::query_as::<_, AdminAccount>(concat!(
        "SELECT ",
        admin_account_columns!(),
        " FROM accounts WHERE id = $1 FOR UPDATE"
    ))
    .bind(account_id)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let object = crate::db::EventObject::Account(account_id);
    let mut previous = Vec::with_capacity(2);
    for livemode in [false, true] {
        let scope = Scope::new(account_id, livemode);
        previous.push(crate::db::render(&mut transaction, routes, scope, object).await?);
    }
    let after = sqlx::query_as::<_, AdminAccount>(concat!(
        "UPDATE accounts SET charges_enabled = COALESCE($2, charges_enabled), \
         restricted = COALESCE($3, restricted), contact = COALESCE($4, contact), \
         max_unfinalized_credit = COALESCE($5, max_unfinalized_credit) \
         WHERE id = $1 RETURNING ",
        admin_account_columns!()
    ))
    .bind(account_id)
    .bind(changes.charges_enabled)
    .bind(changes.restricted)
    .bind(&changes.contact)
    .bind(changes.max_unfinalized_credit)
    .fetch_one(&mut *transaction)
    .await?;
    let limits_before = account_limits(&mut transaction, account_id).await?;
    if let Some((livemode, change)) = &changes.limits {
        crate::limits::update(&mut transaction, Scope::new(account_id, *livemode), change)
            .await
            .map_err(limits_error)?;
    }
    let limits = account_limits(&mut transaction, account_id).await?;
    let unchanged = after.charges_enabled == before.charges_enabled
        && after.restricted == before.restricted
        && after.contact == before.contact
        && after.max_unfinalized_credit == before.max_unfinalized_credit
        && limits == limits_before;
    if unchanged {
        // Nothing an operator reads changed; a row the update created holds the defaults.
        transaction.commit().await?;
        return Ok(IssuedAccount {
            account: after,
            limits,
            api_keys: Vec::new(),
        });
    }
    let modes: &[bool] = if after.charges_enabled {
        &[false, true]
    } else {
        &[false]
    };
    let mut issued = Vec::new();
    if after.charges_enabled && !before.charges_enabled {
        let has_live_key: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM api_keys \
             WHERE account_id = $1 AND livemode AND revoked_at IS NULL)",
        )
        .bind(account_id)
        .fetch_one(&mut *transaction)
        .await?;
        if !has_live_key {
            issued.push(
                api_keys::create_in(
                    &mut transaction,
                    Scope::new(account_id, true),
                    "",
                    actor,
                    "the account's first live key",
                )
                .await
                .map_err(keys::map_error)?,
            );
        }
    }
    audit::insert(
        &mut *transaction,
        &audit::Entry {
            account_id: Some(account_id),
            actor,
            action: "account.update",
            subject: &format!("account:{}", after.public_id),
            reason: &serde_json::json!({
                "reason": reason,
                "replaced": {
                    "charges_enabled": before.charges_enabled,
                    "restricted": before.restricted,
                    "contact": before.contact,
                    "max_unfinalized_credit": before.max_unfinalized_credit,
                    "limits": {"test": limits_before[0], "live": limits_before[1]},
                },
            })
            .to_string(),
        },
    )
    .await?;
    for &livemode in modes {
        let scope = Scope::new(account_id, livemode);
        let event = crate::db::NewOutboxEvent::new("account.updated", scope, object, actor);
        let before = &previous[usize::from(livemode)];
        crate::db::enqueue_in(&mut transaction, routes, &event, Some(before)).await?;
    }
    transaction.commit().await?;
    Ok(IssuedAccount {
        account: after,
        limits,
        api_keys: issued,
    })
}
