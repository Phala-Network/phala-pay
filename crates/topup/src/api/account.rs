//! The account of the request's API key (`GET /v1/account`), its webhook keys (design D11), and
//! the attestation that binds them (`GET /v1/attestation`).

use axum::Json;
use axum::extract::{Extension, State};
use axum::response::Response;
use chrono::Duration;
use sqlx::PgPool;

use crate::objects::find_account;
use crate::pause::PauseOwner;
use crate::tenancy::Scope;
use crate::webhook_keys::{self, WebhookKeyError, WebhookKeys};

use super::AppState;
use super::attestation::{AttestationError, AttestationRequest};
use super::auth::Merchant;
use super::error::{ApiError, ErrorResponse};
use super::extract::{ApiJson, ApiQuery};
use super::idempotency::Idempotent;
use super::models::{
    AccountObject, AccountSelfPauseRequest, AdminAttestationQuery, AttestationQuery,
    AttestationResponse, RollWebhookKeyRequest, WebhookKeyObject,
};

#[utoipa::path(
    get,
    path = "/v1/account",
    responses(
        (status = 200, description = "OK", body = AccountObject),
        (status = 401, description = "Unauthorized", body = ErrorResponse)
    ),
    security(("api_key" = [])),
    tag = "account"
)]
/// The account the API key belongs to, in the key's mode.
pub(crate) async fn get_account(
    State(state): State<AppState>,
    Extension(merchant): Extension<Merchant>,
) -> Result<Json<AccountObject>, ApiError> {
    current_account(&mut *state.pool.acquire().await?, merchant.scope).await
}

#[utoipa::path(
    post,
    path = "/v1/account/pause",
    params(
        (
            "Idempotency-Key" = Option<String>, Header,
            description = "Up to 255 characters; for 24 hours a repeat of the same request \
                           returns the first response, and of another request is \
                           `400 idempotency_error`."
        )
    ),
    request_body = AccountSelfPauseRequest,
    responses(
        (status = 200, description = "OK", body = AccountObject),
        (status = 400, description = "Bad Request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse)
    ),
    security(("api_key" = [])),
    tag = "account"
)]
/// Pauses the account's `quotes` in both modes, for an emergency such as a leaked key during a
/// treasury time-lock (design §12): no quote, deposit address, or network is issued until you
/// resume. Payments to existing addresses keep being credited. Announced as `account.updated`.
pub(crate) async fn pause_account(
    State(state): State<AppState>,
    Extension(merchant): Extension<Merchant>,
    idempotent: Idempotent,
    ApiJson(request): ApiJson<AccountSelfPauseRequest>,
) -> Result<Response, ApiError> {
    self_pause(&state, &merchant, &idempotent, &request, true).await
}

#[utoipa::path(
    post,
    path = "/v1/account/resume",
    params(
        (
            "Idempotency-Key" = Option<String>, Header,
            description = "Up to 255 characters; for 24 hours a repeat of the same request \
                           returns the first response, and of another request is \
                           `400 idempotency_error`."
        )
    ),
    request_body = AccountSelfPauseRequest,
    responses(
        (status = 200, description = "OK", body = AccountObject),
        (status = 400, description = "Bad Request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse)
    ),
    security(("api_key" = [])),
    tag = "account"
)]
/// Resumes the `quotes` you paused. A pause the operator set stays in `paused_scopes` until the
/// operator lifts it. Announced as `account.updated`.
pub(crate) async fn resume_account(
    State(state): State<AppState>,
    Extension(merchant): Extension<Merchant>,
    idempotent: Idempotent,
    ApiJson(request): ApiJson<AccountSelfPauseRequest>,
) -> Result<Response, ApiError> {
    self_pause(&state, &merchant, &idempotent, &request, false).await
}

async fn self_pause(
    state: &AppState,
    merchant: &Merchant,
    idempotent: &Idempotent,
    request: &AccountSelfPauseRequest,
    pause: bool,
) -> Result<Response, ApiError> {
    if request.scopes.is_empty() || request.scopes.iter().any(|scope| scope != "quotes") {
        return Err(ApiError::invalid_param(
            "scopes",
            "scopes must be [\"quotes\"], the one scope an account pauses itself",
        ));
    }
    let mut transaction = idempotent.begin(&state.pool).await?;
    crate::pause::mutate_account_scopes_in(
        &mut transaction,
        &state.routes,
        merchant.scope.account_id(),
        PauseOwner::Merchant,
        &["quotes"],
        pause,
        &merchant.actor(),
        if pause {
            "paused through the API"
        } else {
            "resumed through the API"
        },
    )
    .await?
    .ok_or_else(ApiError::internal)?;
    let account = current_account(&mut transaction, merchant.scope).await?;
    idempotent.commit(transaction, account).await
}

#[utoipa::path(
    post,
    path = "/v1/account/webhook_keys/roll",
    params(
        (
            "Idempotency-Key" = Option<String>, Header,
            description = "Up to 255 characters. A retry with the same key and request within 24 hours \
                           returns the first response, and of another request is \
                           `400 idempotency_error`."
        )
    ),
    request_body = RollWebhookKeyRequest,
    responses(
        (status = 200, description = "OK: the account with its new webhook key version", body = AccountObject),
        (status = 400, description = "Bad Request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Forbidden", body = ErrorResponse)
    ),
    security(("api_key" = [])),
    tag = "account"
)]
/// Rolls the webhook signing key of the key's mode: the next version signs every delivery from
/// now on, and the current one keeps signing beside it for `expires_in` seconds, so every
/// delivery carries one `v1a` signature per key until then. The overlap is 48 hours (the default,
/// the treasury time-lock) to 7 days in live mode, so a leaked key cannot cut off the key you
/// pinned; test mode also accepts `0`, which stops it at once. The roll is announced as
/// `account.updated`, signed by the retiring key as well even after its overlap. Fetch and verify
/// the new public key with `GET /v1/attestation`, pin it next to the old one, and drop the old one
/// when it expires.
pub(crate) async fn roll_webhook_key(
    State(state): State<AppState>,
    Extension(merchant): Extension<Merchant>,
    idempotent: Idempotent,
    ApiJson(request): ApiJson<RollWebhookKeyRequest>,
) -> Result<Response, ApiError> {
    let mut transaction = idempotent.begin(&state.pool).await?;
    webhook_keys::roll(
        &mut *transaction,
        &state.routes,
        merchant.scope,
        Duration::seconds(i64::from(request.expires_in)),
        &merchant.actor(),
    )
    .await
    .map_err(|error| match error {
        WebhookKeyError::InvalidExpiry => {
            let (min, max) = webhook_keys::overlap_range(merchant.scope.livemode());
            ApiError::invalid_param(
                "expires_in",
                format!(
                    "expires_in must be between {} and {} seconds in this mode",
                    min.num_seconds(),
                    max.num_seconds()
                ),
            )
        }
        WebhookKeyError::NotFound | WebhookKeyError::VersionExhausted => ApiError::internal(),
        WebhookKeyError::Database(error) => error.into(),
    })?;
    let account = current_account(&mut transaction, merchant.scope).await?;
    idempotent.commit(transaction, account).await
}

#[utoipa::path(
    get,
    path = "/v1/attestation",
    params(AttestationQuery),
    responses(
        (status = 200, description = "OK", body = AttestationResponse),
        (status = 400, description = "Bad Request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 503, description = "Service Unavailable", body = ErrorResponse)
    ),
    security(("api_key" = [])),
    tag = "attestation"
)]
/// TDX evidence binding a fresh `nonce` to the webhook public keys of the key's account and mode
/// (design D11). Verify the quote once with the dstack verifier, check that its report data is
/// `report_data` zero-padded to 64 bytes and that `report_data` binds your nonce, account, mode,
/// and the listed keys, then pin the public keys: they are stable across releases.
pub(crate) async fn get_attestation(
    State(state): State<AppState>,
    Extension(merchant): Extension<Merchant>,
    ApiQuery(query): ApiQuery<AttestationQuery>,
) -> Result<Json<AttestationResponse>, ApiError> {
    attestation(&state, merchant.scope, &query.nonce)
        .await?
        .map(Json)
        .ok_or_else(ApiError::internal)
}

#[utoipa::path(
    get,
    path = "/v1/admin/attestation",
    params(AdminAttestationQuery),
    responses(
        (status = 200, description = "OK", body = AttestationResponse),
        (status = 400, description = "Bad Request", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 404, description = "Not Found: no such account", body = ErrorResponse),
        (status = 503, description = "Service Unavailable", body = ErrorResponse)
    ),
    security(("http_message_signature" = [])),
    tag = "admin"
)]
/// `GET /v1/attestation` of any account and mode, for the operator: the same TDX evidence binding
/// `nonce` to the account's webhook public keys. It works while the service is frozen after a
/// restore, when merchant keys do not, so the operator can verify a restored instance's identity
/// (`deploy/RESTORE.md`).
pub(crate) async fn admin_get_attestation(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<AdminAttestationQuery>,
) -> Result<Json<AttestationResponse>, ApiError> {
    let account_id = super::handlers::parse_account_id(&query.account)?;
    attestation(&state, Scope::new(account_id, query.livemode), &query.nonce)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

/// The attestation of `scope`'s webhook keys bound to `nonce`; `None` without the account.
async fn attestation(
    state: &AppState,
    scope: Scope,
    nonce: &str,
) -> Result<Option<AttestationResponse>, ApiError> {
    let nonce = decode_nonce(nonce)?;
    let Some(keys) = active_keys(&state.pool, scope).await? else {
        return Ok(None);
    };
    let versions: Vec<u32> = keys.versions.iter().map(|key| key.version).collect();
    let evidence = state
        .attestor
        .attest(AttestationRequest {
            nonce: &nonce,
            account: &keys.account,
            livemode: keys.livemode,
            versions: &versions,
        })
        .await
        .map_err(|AttestationError::Unavailable| {
            ApiError::service_unavailable("attestation is unavailable")
        })?;
    let attested: Vec<u32> = evidence
        .webhook_keys
        .iter()
        .map(|key| key.version)
        .collect();
    if attested != versions {
        tracing::error!("the attestor returned other webhook key versions than requested");
        return Err(ApiError::internal());
    }
    Ok(Some(AttestationResponse {
        object: "attestation".to_owned(),
        account: keys.account,
        livemode: keys.livemode,
        webhook_keys: evidence
            .webhook_keys
            .iter()
            .zip(&keys.versions)
            .map(|(key, version)| WebhookKeyObject {
                version: key.version,
                public_key: webhook_keys::standard_webhooks_public_key(&key.public_key),
                expires_at: version.expires_at.map(|time| time.timestamp()),
            })
            .collect(),
        report_data: hex::encode(evidence.report_data),
        tdx_quote: hex::encode(evidence.quote),
    }))
}

fn decode_nonce(value: &str) -> Result<Vec<u8>, ApiError> {
    if value.is_empty() || value.len() > 64 {
        return Err(ApiError::bad_request(
            "nonce must be 1 to 32 bytes of hexadecimal",
        ));
    }
    hex::decode(value).map_err(|_| ApiError::bad_request("nonce must be valid hexadecimal"))
}

async fn active_keys(pool: &PgPool, scope: Scope) -> Result<Option<WebhookKeys>, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    webhook_keys::active(&mut connection, scope).await
}

/// The scope's account as `GET /v1/account` returns it.
async fn current_account(
    connection: &mut sqlx::PgConnection,
    scope: Scope,
) -> Result<Json<AccountObject>, ApiError> {
    find_account(connection, scope)
        .await?
        .map(Json)
        .ok_or_else(ApiError::internal)
}
