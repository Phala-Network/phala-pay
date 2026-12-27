//! Object-scoped transaction submissions. Admitted responses disclose no validation or chain result.

use std::sync::Arc;

use alloy_primitives::{Address, B256};
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Extension, MatchedPath, RawQuery, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use utoipa::ToSchema;
use uuid::Uuid;

use super::{
    AppState,
    auth::Merchant,
    error::ApiError,
    extract::{ApiJson, ApiPath, query_pairs},
};
use crate::{db, hints::Hint, ids, tenancy::Scope};

/// A quote's chain is derived from its stored terms.
#[derive(Deserialize, ToSchema)]
pub struct SubmitQuoteTransactionRequest {
    /// Transaction hash, exactly 32 hexadecimal bytes prefixed by `0x`.
    #[schema(pattern = "^0x[0-9a-fA-F]{64}$")]
    pub transaction_hash: String,
}
/// The deposit address must already have a network for this chain.
#[derive(Deserialize, ToSchema)]
pub struct SubmitDepositAddressTransactionRequest {
    /// Transaction hash, exactly 32 hexadecimal bytes prefixed by `0x`.
    #[schema(pattern = "^0x[0-9a-fA-F]{64}$")]
    pub transaction_hash: String,
    /// One of this object's issued network identifiers.
    pub chain_id: u64,
}
/// Constant submission object discriminator.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransactionSubmissionObject {
    /// Transaction-submission acknowledgement.
    TransactionSubmission,
}
/// Received acknowledges submission only, never detection or verification.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransactionSubmissionStatus {
    /// Received without a processing result.
    Received,
}
/// A quiet acknowledgement, including for ignored hints.
#[derive(Serialize, ToSchema)]
pub struct TransactionSubmission {
    /// Object discriminator.
    pub object: TransactionSubmissionObject,
    /// Hash echoed from the submission.
    pub transaction_hash: String,
    /// Acknowledgement only; poll the original object for payment status.
    pub status: TransactionSubmissionStatus,
}

fn acknowledgement(hash: String) -> Response {
    let mut response = (
        StatusCode::ACCEPTED,
        Json(TransactionSubmission {
            object: TransactionSubmissionObject::TransactionSubmission,
            transaction_hash: hash,
            status: TransactionSubmissionStatus::Received,
        }),
    )
        .into_response();
    super::allow_cross_origin(&mut response);
    response
}

/// True for hint submissions and their CORS preflight requests.
pub(super) fn is_submission(request: &Request) -> bool {
    matches!(*request.method(), Method::POST | Method::OPTIONS)
        && request
            .extensions()
            .get::<MatchedPath>()
            .is_some_and(|path| {
                matches!(
                    path.as_str(),
                    "/v1/quotes/{id}/transactions"
                        | "/v1/deposit_addresses/{id}/transactions"
                        | "/v1/quotes/{id}/check"
                )
            })
}

#[derive(Clone)]
struct SubmissionHash(String);

#[derive(Clone)]
struct UnreadSubmission;

/// Hint bodies read at once, before authentication: a quarter of the global concurrency gate, so
/// slow senders leave the rest to merchant and admin requests.
pub(super) const MAX_BODY_READS: usize = 64;

/// Read a bounded hint body only after the global concurrency gate has admitted it. Past
/// [`MAX_BODY_READS`] the hint is shed like any request over that gate.
pub(super) async fn read_body(
    State(reads): State<Arc<Semaphore>>,
    mut request: Request,
    next: Next,
) -> Response {
    if !is_submission(&request) || request.method() != Method::POST {
        return next.run(request).await;
    }
    let Ok(reading) = reads.try_acquire() else {
        return ApiError::database_busy().into_response();
    };
    let body = std::mem::replace(request.body_mut(), Body::empty());
    let bytes =
        match tokio::time::timeout(super::client_limit::READ_TIMEOUT, to_bytes(body, 4096)).await {
            Ok(Ok(bytes)) => bytes,
            _ => {
                drop(reading);
                request.extensions_mut().insert(UnreadSubmission);
                return next.run(request).await;
            }
        };
    drop(reading);
    let hash = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|value| {
            value
                .get("transaction_hash")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    *request.body_mut() = Body::from(bytes);
    request.extensions_mut().insert(SubmissionHash(hash));
    next.run(request).await
}

/// Normalize admitted submission outcomes, including auth, input and processing failures.
/// Global overload is returned outside this conversion, before any body is read.
pub(super) async fn received(request: Request, next: Next) -> Response {
    if !is_submission(&request) {
        return next.run(request).await;
    }
    if request.method() == Method::OPTIONS {
        let mut response = StatusCode::NO_CONTENT.into_response();
        super::allow_cross_origin(&mut response);
        response.headers_mut().insert(
            "access-control-allow-methods",
            axum::http::HeaderValue::from_static("POST, OPTIONS"),
        );
        response.headers_mut().insert(
            "access-control-allow-headers",
            axum::http::HeaderValue::from_static("Content-Type"),
        );
        response.headers_mut().insert(
            "access-control-max-age",
            axum::http::HeaderValue::from_static("600"),
        );
        return response;
    }
    let checking = request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|path| path.as_str() == "/v1/quotes/{id}/check");
    let hash = request
        .extensions()
        .get::<SubmissionHash>()
        .map(|hash| hash.0.clone())
        .unwrap_or_default();
    if request.extensions().get::<super::ReadOnly>().is_none()
        && request.extensions().get::<UnreadSubmission>().is_none()
    {
        let _ = next.run(request).await;
    }
    if checking {
        let mut response = (
            StatusCode::ACCEPTED,
            Json(QuoteCheck {
                object: QuoteCheckObject::QuoteCheck,
                status: TransactionSubmissionStatus::Received,
            }),
        )
            .into_response();
        super::allow_cross_origin(&mut response);
        response
    } else {
        acknowledgement(hash)
    }
}

#[utoipa::path(post, path = "/v1/quotes/{id}/transactions", tag = "quotes", operation_id = "submit_quote_transaction",
    params(("id" = String, Path, description = "Quote identifier"), ("client_secret" = Option<String>, Query, description = "Object's browser client secret; omit with a merchant key")),
    request_body = SubmitQuoteTransactionRequest,
    responses((status = 202, description = "Received, including ignored hints. No payment result is disclosed.", body = TransactionSubmission)),
    security(("api_key" = []), ()))]
/// Submit a quote transaction hint. The stored quote selects the chain and recipient.
pub(crate) async fn submit_quote_transaction(
    State(state): State<AppState>,
    merchant: Option<Extension<Merchant>>,
    ApiPath(id): ApiPath<String>,
    RawQuery(query): RawQuery,
    ApiJson(body): ApiJson<SubmitQuoteTransactionRequest>,
) -> Result<StatusCode, ApiError> {
    submit(
        &state,
        merchant.map(|value| value.0),
        &id,
        query.as_deref(),
        &body.transaction_hash,
        None,
        true,
    )
    .await?;
    Ok(StatusCode::ACCEPTED)
}

#[utoipa::path(post, path = "/v1/deposit_addresses/{id}/transactions", tag = "deposit_addresses", operation_id = "submit_deposit_address_transaction",
    params(("id" = String, Path, description = "Deposit-address identifier"), ("client_secret" = Option<String>, Query, description = "Object's browser client secret; omit with a merchant key")),
    request_body = SubmitDepositAddressTransactionRequest,
    responses((status = 202, description = "Received, including ignored hints. No payment result is disclosed.", body = TransactionSubmission)),
    security(("api_key" = []), ()))]
/// Submit a deposit-address transaction hint on one of its issued networks.
pub(crate) async fn submit_deposit_address_transaction(
    State(state): State<AppState>,
    merchant: Option<Extension<Merchant>>,
    ApiPath(id): ApiPath<String>,
    RawQuery(query): RawQuery,
    ApiJson(body): ApiJson<SubmitDepositAddressTransactionRequest>,
) -> Result<StatusCode, ApiError> {
    submit(
        &state,
        merchant.map(|value| value.0),
        &id,
        query.as_deref(),
        &body.transaction_hash,
        Some(body.chain_id),
        false,
    )
    .await?;
    Ok(StatusCode::ACCEPTED)
}

async fn submit(
    state: &AppState,
    merchant: Option<Merchant>,
    id: &str,
    query: Option<&str>,
    hash: &str,
    chain: Option<u64>,
    quote: bool,
) -> Result<(), ApiError> {
    if hash.len() != 66 || !hash.starts_with("0x") {
        return Ok(());
    }
    let Ok(tx) = hash.parse::<B256>() else {
        return Ok(());
    };
    let Some(object) = ids::parse(
        if quote {
            ids::QUOTE
        } else {
            ids::DEPOSIT_ADDRESS
        },
        id,
    ) else {
        return Ok(());
    };
    // Hold browser admission through all object and address queries, as client GETs do.
    let Some((scope, _client_slot)) =
        object_scope(state, merchant, id, query, object, quote).await?
    else {
        return Ok(());
    };
    // Quotes keep their issued network through rotation; address hints use the current network.
    let address: Option<(Uuid, i64, String, i64)> = sqlx::query_as(
        "SELECT id,chain_id,address,created_block FROM addresses WHERE account_id=$1 AND livemode=$2 \
         AND (($3 AND id=(SELECT address_id FROM quotes WHERE id=$4)) OR (NOT $3 AND deposit_address_id=$4 AND chain_id=$5 AND superseded_at IS NULL)) \
         LIMIT 1")
        .bind(scope.account_id()).bind(scope.livemode()).bind(quote).bind(object)
        .bind(chain.and_then(|chain| i64::try_from(chain).ok())).fetch_optional(&state.pool).await?;
    let Some((id, chain, recipient, created)) = address else {
        return Ok(());
    };
    if !state.hint_limits.allow_object(object, quote) {
        return Ok(());
    }
    let chain = u64::try_from(chain).map_err(|_| ApiError::internal())?;
    let recipient = recipient
        .parse::<Address>()
        .map_err(|_| ApiError::internal())?;
    let created_block = u64::try_from(created).map_err(|_| ApiError::internal())?;
    state.transaction_hints.enqueue(Hint {
        chain,
        tx,
        object,
        address: db::ScanAddress {
            id,
            address: recipient,
            created_block,
            backfilled: false,
            backfilled_through: None,
        },
    });
    Ok(())
}

async fn object_scope<'a>(
    state: &'a AppState,
    merchant: Option<Merchant>,
    id: &str,
    query: Option<&str>,
    object: Uuid,
    quote: bool,
) -> Result<Option<(Scope, Option<tokio::sync::SemaphorePermit<'a>>)>, ApiError> {
    let admitted = if let Some(merchant) = merchant {
        (merchant.scope, None)
    } else {
        let pairs = query_pairs(query);
        let Some((_, secret)) = pairs.iter().find(|(name, _)| name == "client_secret") else {
            return Ok(None);
        };
        let slot = state.client_reads.admit(id, object, secret).await?;
        if crate::restore_mode::is_frozen(&state.pool).await? {
            return Ok(None);
        }
        let digest = Sha256::digest(secret.as_bytes());
        let owner: Option<(Uuid, bool)> = if quote {
            sqlx::query_as(
                "SELECT account_id,livemode FROM quotes WHERE client_secret_hash=$1 AND id=$2",
            )
            .bind(digest.as_slice())
            .bind(object)
            .fetch_optional(&state.pool)
            .await?
        } else {
            sqlx::query_as("SELECT d.account_id,d.livemode FROM deposit_address_client_secrets s JOIN deposit_addresses d ON d.id=s.deposit_address_id WHERE s.secret_hash=$1 AND d.id=$2")
                .bind(digest.as_slice()).bind(object).fetch_optional(&state.pool).await?
        };
        let Some((account, livemode)) = owner else {
            return Ok(None);
        };
        (Scope::new(account, livemode), Some(slot))
    };
    Ok(Some(admitted))
}

/// Constant quote-check acknowledgement discriminator.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuoteCheckObject {
    /// Quote-check request acknowledgement.
    QuoteCheck,
}
/// Quiet receipt of a check request; poll the quote for actual payment status.
#[derive(Serialize, ToSchema)]
pub struct QuoteCheck {
    /// Object discriminator.
    pub object: QuoteCheckObject,
    /// Receipt only; limits and processing outcomes are deliberately not disclosed.
    pub status: TransactionSubmissionStatus,
}

#[utoipa::path(post, path = "/v1/quotes/{id}/check", tag = "quotes", operation_id = "check_quote",
    params(("id" = String, Path, description = "Quote identifier"), ("client_secret" = Option<String>, Query, description = "Object's browser client secret; omit with a merchant key")),
    responses((status = 202, description = "Received, including ignored checks. Poll the quote for payment status.", body = QuoteCheck)),
    security(("api_key" = []), ()))]
/// Request immediate read-only discovery for an open, unexpired quote's issued address.
pub(crate) async fn check_quote(
    State(state): State<AppState>,
    merchant: Option<Extension<Merchant>>,
    ApiPath(id): ApiPath<String>,
    RawQuery(query): RawQuery,
) -> Result<StatusCode, ApiError> {
    let Some(quote) = ids::parse(ids::QUOTE, &id) else {
        return Ok(StatusCode::ACCEPTED);
    };
    let Some((scope, _slot)) = object_scope(
        &state,
        merchant.map(|m| m.0),
        &id,
        query.as_deref(),
        quote,
        true,
    )
    .await?
    else {
        return Ok(StatusCode::ACCEPTED);
    };
    let address: Option<(Uuid,i64)> = sqlx::query_as(
        "SELECT a.id,a.chain_id FROM quotes q JOIN addresses a ON a.id=q.address_id          WHERE q.id=$1 AND q.account_id=$2 AND q.livemode=$3 AND q.status='open' AND q.expires_at > now()")
        .bind(quote).bind(scope.account_id()).bind(scope.livemode()).fetch_optional(&state.pool).await?;
    if let Some((address, chain)) = address {
        let chain = u64::try_from(chain).map_err(|_| ApiError::internal())?;
        state
            .transaction_hints
            .checks
            .enqueue(crate::quote_checks::Check {
                quote,
                address,
                chain,
            });
    }
    Ok(StatusCode::ACCEPTED)
}
