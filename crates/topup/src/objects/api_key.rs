//! API keys as the API returns them (`GET /v1/api_keys/{id}`).

use chrono::Utc;
use serde::Serialize;
use utoipa::ToSchema;

use crate::api_keys::{ApiKey, KeyKind};

/// An API key (design D7). `secret` is present only in the response that created it.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct ApiKeyObject {
    /// Key id, `key_…`.
    pub id: String,
    /// Always `api_key`.
    pub object: String,
    /// The key's mode.
    pub livemode: bool,
    /// `secret`, holding every permission, or `restricted`, holding only `permissions`.
    #[serde(rename = "type")]
    pub key_type: String,
    /// The key's label.
    pub name: String,
    /// A restricted key's permissions, such as `quotes.write`; `null` for a secret key.
    pub permissions: Option<Vec<String>>,
    /// The whole key, `ppay_sk_…` or `ppay_rk_…`, shown once. Store it in a secret manager.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// The key's prefix and last four characters, such as `ppay_sk_test_…a1B2`.
    pub redacted: String,
    /// `active`; `expiring` for a rolled key that still works until `expires_at`; `expired`;
    /// `revoked`.
    pub status: String,
    /// Creation time, Unix seconds.
    pub created: i64,
    /// When a rolled key stops working, Unix seconds.
    pub expires_at: Option<i64>,
    /// Last use, Unix seconds, to the minute.
    pub last_used: Option<i64>,
}

/// The API representation of `key`.
pub(crate) fn api_key_object(key: &ApiKey, secret: Option<String>) -> ApiKeyObject {
    let now = Utc::now();
    let status = if key.revoked_at.is_some() {
        "revoked"
    } else {
        match key.expires_at {
            None => "active",
            Some(expires_at) if expires_at > now => "expiring",
            Some(_) => "expired",
        }
    };
    ApiKeyObject {
        id: key.public_id(),
        object: "api_key".to_owned(),
        livemode: key.livemode,
        key_type: match key.kind {
            KeyKind::Secret => "secret",
            KeyKind::Restricted => "restricted",
        }
        .to_owned(),
        name: key.name.clone(),
        permissions: key.permissions.as_ref().map(|permissions| {
            permissions
                .iter()
                .map(|permission| permission.code().to_owned())
                .collect()
        }),
        secret,
        redacted: format!("{}…{}", key.prefix, key.last4),
        status: status.to_owned(),
        created: key.created_at.timestamp(),
        expires_at: key.expires_at.map(|time| time.timestamp()),
        last_used: key.last_used_at.map(|time| time.timestamp()),
    }
}
