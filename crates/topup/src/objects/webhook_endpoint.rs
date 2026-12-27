//! Webhook endpoints as the API returns them (`GET /v1/webhook_endpoints/{id}`);
//! [`crate::webhook_endpoints`] renders them.

use serde::Serialize;
use utoipa::ToSchema;

/// A webhook endpoint (design D11): where the account's events of one mode are delivered, signed
/// with the account's webhook key of that mode.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct WebhookEndpointObject {
    /// Endpoint id, `we_…`.
    pub id: String,
    /// Always `webhook_endpoint`.
    pub object: String,
    /// The endpoint's mode.
    pub livemode: bool,
    /// Where events are delivered.
    pub url: String,
    /// The event types delivered, or `["*"]` for all. Account events (`account.*`, `api_key.*`,
    /// `treasury.*`, `webhook_endpoint.*`) are delivered to every enabled endpoint whatever this
    /// lists.
    pub enabled_events: Vec<String>,
    /// `enabled` or `disabled`.
    pub status: String,
    /// `gone` when Phala Pay disabled the endpoint because it answered `410 Gone`; `null`
    /// otherwise. Failing deliveries never disable an endpoint: they are retried until delivered.
    pub disabled_reason: Option<String>,
    /// Your description.
    pub description: Option<String>,
    /// Your key/value pairs ([metadata](https://docs.stripe.com/api/metadata)); `{}` when none.
    pub metadata: std::collections::BTreeMap<String, String>,
    /// Creation time, Unix seconds.
    pub created: i64,
    /// `true` in the `webhook_endpoint.deleted` event; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub deleted: Option<bool>,
    /// Deliveries to the endpoint not delivered yet. They are retried with backoff (capped at an
    /// hour) until delivered and are never given up on; a count that keeps growing means the
    /// endpoint is failing: fix it, then list what it missed with
    /// `GET /v1/events?delivery_success=false`.
    pub pending_deliveries: i64,
    /// Creation time of the oldest event not delivered to the endpoint yet, Unix seconds; `null`
    /// when none is pending.
    pub oldest_pending_at: Option<i64>,
    /// The latest delivery attempt to the endpoint; `null` before the first.
    pub last_attempt: Option<DeliveryAttempt>,
}

/// A delivery attempt to a webhook endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct DeliveryAttempt {
    /// When it was made, Unix seconds.
    pub at: i64,
    /// The endpoint's HTTP status; `null` when no response arrived (a timeout, a refused
    /// connection, or a URL the egress proxy refused).
    pub status_code: Option<u16>,
}
