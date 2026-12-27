//! The account as the API returns it (`GET /v1/account`).

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgConnection;
use utoipa::ToSchema;

use super::ObjectError;
use crate::tenancy::Scope;
use crate::webhook_keys;

/// The account of the request's API key (`GET /v1/account`), in the key's mode.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct AccountObject {
    /// Account id, `acct_…`.
    pub id: String,
    /// Always `account`.
    pub object: String,
    /// The mode of the key that reads it.
    pub livemode: bool,
    /// Display name.
    pub name: String,
    /// Whether the operator enabled live mode.
    pub charges_enabled: bool,
    /// Active account-level pause scopes, the operator's and your own (`POST /v1/account/pause`):
    /// while `quotes` is listed, no quote, deposit address, or network is issued. Your resume
    /// lifts only your own pause.
    pub paused_scopes: Vec<String>,
    /// The keys that sign this mode's webhooks: the current one first, then any previous one
    /// still signing during a rotation. Their public keys come from `GET /v1/attestation`.
    pub webhook_keys: Vec<WebhookKeyVersion>,
    /// Creation time, Unix seconds.
    pub created: i64,
}

/// One version of an account's webhook signing key; its public key comes from
/// `GET /v1/attestation`.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct WebhookKeyVersion {
    /// Key version, from 1.
    pub version: u32,
    /// When a rolled key stops signing, Unix seconds; `null` for the current key.
    pub expires_at: Option<i64>,
}

/// The API representation of the scope's account: its webhook keys, and the operator's and its
/// own pauses.
pub(crate) async fn find_account(
    connection: &mut PgConnection,
    scope: Scope,
) -> Result<Option<AccountObject>, ObjectError> {
    let row = sqlx::query_as::<_, (String, String, bool, Vec<String>, DateTime<Utc>)>(
        "SELECT public_id, name, charges_enabled, \
                ARRAY(SELECT DISTINCT scope FROM unnest(paused_scopes || self_paused_scopes) \
                      AS scope ORDER BY scope), \
                created_at \
         FROM accounts WHERE id = $1",
    )
    .bind(scope.account_id())
    .fetch_optional(&mut *connection)
    .await?;
    let Some((id, name, charges_enabled, paused_scopes, created)) = row else {
        return Ok(None);
    };
    let webhook_keys = webhook_keys::active(&mut *connection, scope)
        .await?
        .map(|keys| {
            keys.versions
                .iter()
                .map(|key| WebhookKeyVersion {
                    version: key.version,
                    expires_at: key.expires_at.map(|time| time.timestamp()),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(AccountObject {
        id,
        object: "account".to_owned(),
        livemode: scope.livemode(),
        name,
        charges_enabled,
        paused_scopes,
        webhook_keys,
        created: created.timestamp(),
    }))
}
