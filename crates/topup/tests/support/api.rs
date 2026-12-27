//! The HTTP API as tests call it: in process, through its router, without a socket.

use std::panic::Location;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{Context, Result, ensure};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode};
use chrono::Utc;
use ed25519_dalek::SigningKey;
use serde_json::Value;
use sqlx::PgPool;
use topup::api::{AppState, PublicOrigin, VerificationKey};
use topup::routes::RouteSet;
use topup_adapters::attestation::DstackAttestor;
use topup_core::route::RouteFile;
use tower::ServiceExt as _;

use super::{TEST_ORIGIN, merchant_request, public_key_base64, signed_request};

pub const ADMIN_KID: &str = "admin/v1";

/// The operator's key of [`state`], which [`Api::admin`] signs with.
pub fn admin_key() -> SigningKey {
    SigningKey::from_bytes(&[9; 32])
}

/// The key `kid` as the API verifies its signatures.
#[track_caller]
pub fn verification_key(kid: &str, key: &SigningKey) -> VerificationKey {
    VerificationKey::from_base64(kid.to_owned(), &public_key_base64(key))
        .expect("test keys are valid")
}

/// The routes the service loads, which must be valid.
#[track_caller]
pub fn route_set(routes: Vec<RouteFile>) -> Arc<RouteSet> {
    Arc::new(RouteSet::new(routes).expect("test routes load"))
}

/// The API's state with every outside service (prices, screening, contract signatures)
/// unavailable. A test replaces the parts it is about: `AppState { screening, ..state(..) }`.
pub fn state(pool: &PgPool, routes: Arc<RouteSet>) -> AppState {
    let two = std::num::NonZeroU32::new(2).expect("two is positive");
    AppState {
        pool: pool.clone(),
        routes,
        max_attached_pending_refunds_per_account: two,
        max_attached_pending_refunds: two,
        max_refund_attachments_per_day: 1,
        admin_key: verification_key(ADMIN_KID, &admin_key()),
        maintenance_keys: Vec::new(),
        public_origin: PublicOrigin::parse(TEST_ORIGIN).expect("the test origin is valid"),
        attestor: Arc::new(DstackAttestor::new()),
        rate_lock_quotes: Arc::new(topup::locks::UnavailableQuoteProvider),
        client_reads: Arc::default(),
        rate_limits: Arc::default(),
        hint_limits: Arc::default(),
        transaction_hints: Arc::default(),
        screening: Arc::new(topup::refunds::UnavailableDestinationScreener),
        sanctions_rescreen: Arc::default(),
        contract_signatures: Arc::new(topup::treasuries::UnavailableContractSignatures),
    }
}

/// A caller of the API.
#[derive(Clone)]
pub struct Api {
    pub router: Router,
    /// Admin signatures are single-use, so each admin request is signed at a distinct second.
    signed_at: Arc<AtomicI64>,
}

impl Api {
    pub fn new(state: AppState) -> Self {
        Self::of(topup::api::router(state).0)
    }

    /// A caller of `router`, such as the read-only one.
    pub fn of(router: Router) -> Self {
        Self {
            router,
            signed_at: Arc::new(AtomicI64::new(Utc::now().timestamp())),
        }
    }

    /// A caller of `router` on the same database: the two never repeat an admin signature.
    pub fn beside(&self, router: Router) -> Self {
        Self {
            router,
            signed_at: Arc::clone(&self.signed_at),
        }
    }

    /// Sends `request` as it is.
    #[track_caller]
    pub fn send(&self, request: Request<Body>) -> impl Future<Output = Result<Answer>> + use<> {
        let at = Location::caller();
        let request_line = format!("{} {}", request.method(), request.uri());
        let path = request.uri().path().to_owned();
        let response = self.router.clone().oneshot(request);
        async move {
            Answer::read(response.await?, request_line, &path)
                .await
                .with_context(|| format!("the request sent at {at}"))
        }
    }

    /// Sends the operator's request, signed with [`admin_key`]; a null `body` is an empty one.
    #[track_caller]
    pub fn admin(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> impl Future<Output = Result<Answer>> + use<> {
        let signed_at = self.signed_at.fetch_sub(1, Ordering::Relaxed);
        self.send(signed_request(
            method,
            path,
            body_bytes(body),
            ADMIN_KID,
            &admin_key(),
            signed_at,
        ))
    }

    #[track_caller]
    pub fn admin_get(&self, path: &str) -> impl Future<Output = Result<Answer>> + use<> {
        self.admin(Method::GET, path, &Value::Null)
    }

    #[track_caller]
    pub fn admin_post(
        &self,
        path: &str,
        body: &Value,
    ) -> impl Future<Output = Result<Answer>> + use<> {
        self.admin(Method::POST, path, body)
    }

    /// Sends a request without credentials, as a payer's browser does.
    #[track_caller]
    pub fn public_get(&self, path: &str) -> impl Future<Output = Result<Answer>> + use<> {
        self.send(
            Request::get(path)
                .body(Body::empty())
                .expect("test request must be valid"),
        )
    }

    /// The merchant that authenticates with the API key `key`.
    pub fn merchant(&self, key: &str) -> Merchant {
        Merchant {
            api: self.clone(),
            key: key.to_owned(),
        }
    }
}

/// A caller of the API that authenticates with an API key.
#[derive(Clone)]
pub struct Merchant {
    pub api: Api,
    pub key: String,
}

impl Merchant {
    /// Sends the request; a null `body` is an empty one.
    #[track_caller]
    pub fn call(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> impl Future<Output = Result<Answer>> + use<> {
        self.api
            .send(merchant_request(method, path, body_bytes(body), &self.key))
    }

    #[track_caller]
    pub fn get(&self, path: &str) -> impl Future<Output = Result<Answer>> + use<> {
        self.call(Method::GET, path, &Value::Null)
    }

    #[track_caller]
    pub fn post(&self, path: &str, body: &Value) -> impl Future<Output = Result<Answer>> + use<> {
        self.call(Method::POST, path, body)
    }

    /// Posts `body` with the `Idempotency-Key` `key`.
    #[track_caller]
    pub fn post_keyed(
        &self,
        path: &str,
        body: &Value,
        key: &str,
    ) -> impl Future<Output = Result<Answer>> + use<> {
        self.api.send(super::merchant_request_with_key(
            Method::POST,
            path,
            body_bytes(body),
            &self.key,
            key,
        ))
    }
}

fn body_bytes(body: &Value) -> Vec<u8> {
    if body.is_null() {
        Vec::new()
    } else {
        body.to_string().into_bytes()
    }
}

/// A response, read whole; one under `/v1` must forbid caches to store it. Its checks fail with the request, the response and the test's line.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    /// The JSON body; null when it is empty, and a string when it is plain text.
    pub body: Value,
    request_line: String,
}

impl Answer {
    async fn read(
        response: axum::response::Response,
        request_line: String,
        path: &str,
    ) -> Result<Self> {
        let (head, body) = response.into_parts();
        ensure!(
            !path.starts_with("/v1/")
                || head
                    .headers
                    .get("cache-control")
                    .is_some_and(|value| value == "no-store"),
            "{request_line}: caches may store the response: {:?}",
            head.headers
        );
        let bytes = to_bytes(body, 4 * 1_048_576).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else if head.headers.get("content-type").is_some_and(|kind| {
            kind.to_str()
                .is_ok_and(|kind| kind.starts_with("text/plain"))
        }) {
            Value::String(String::from_utf8(bytes.to_vec())?)
        } else {
            serde_json::from_slice(&bytes).with_context(|| {
                format!(
                    "{request_line}: {} is not JSON",
                    String::from_utf8_lossy(&bytes)
                )
            })?
        };
        Ok(Self {
            status: head.status,
            headers: head.headers,
            body,
            request_line,
        })
    }

    /// The answer, which must have `status`.
    #[track_caller]
    pub fn expect(self, status: StatusCode) -> Result<Self> {
        ensure!(
            self.status == status,
            "{}: {} answered {}, not {status}: {}",
            Location::caller(),
            self.request_line,
            self.status,
            self.body
        );
        Ok(self)
    }

    /// The body of a `200`.
    #[track_caller]
    pub fn ok(self) -> Result<Value> {
        Ok(self.expect(StatusCode::OK)?.body)
    }

    /// The `error` object of a refusal with `status` and the error code `code`.
    #[track_caller]
    pub fn refused(self, status: StatusCode, code: &str) -> Result<Value> {
        let answer = self.expect(status)?;
        ensure!(
            answer.body["error"]["code"] == code,
            "{}: {} was not refused with {code}: {}",
            Location::caller(),
            answer.request_line,
            answer.body
        );
        Ok(answer.body["error"].clone())
    }

    /// The header `name`, when the response has it.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// Whether this is the saved response of an earlier request with the same idempotency key.
    pub fn replayed(&self) -> bool {
        self.header("idempotent-replayed") == Some("true")
    }

    /// Whether the response has no replay header at all, not even a false one.
    pub fn fresh(&self) -> bool {
        !self.headers.contains_key("idempotent-replayed")
    }
}
