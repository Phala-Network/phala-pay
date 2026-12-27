//! Reads and changes of an object's [`metadata`](crate::metadata) by a request.

use serde::{Deserialize, Deserializer};
use serde_json::Value;
use sqlx::types::Json;
use sqlx::{Acquire, Postgres};
use uuid::Uuid;

use crate::metadata::{Metadata, MetadataUpdate};
use crate::tenancy::Scope;

use super::error::ApiError;

/// A create request's metadata: the parameter applied to none.
pub fn on_create(value: Option<&Value>) -> Result<Metadata, ApiError> {
    value.map_or_else(
        || Ok(Metadata::new()),
        |value| Ok(MetadataUpdate::parse(value)?.apply(Metadata::new())?),
    )
}

/// An object that carries metadata.
#[derive(Clone, Copy, Debug)]
pub enum Object {
    /// A `quotes` row.
    Quote,
    /// A `deposits` row.
    Deposit,
    /// A `refunds` row.
    Refund,
    /// A `deposit_addresses` row.
    DepositAddress,
}

macro_rules! statements {
    ($table:literal) => {
        (
            concat!(
                "SELECT metadata FROM ",
                $table,
                " WHERE id = $1 AND account_id = $2 AND livemode = $3 FOR UPDATE"
            ),
            concat!("UPDATE ", $table, " SET metadata = $2 WHERE id = $1"),
        )
    };
}

impl Object {
    /// The `*.updated` event a change of the object is announced as, for the objects that have
    /// one.
    const fn updated_event(self, id: Uuid) -> Option<(&'static str, crate::db::EventObject)> {
        match self {
            Self::Refund => Some(("refund.updated", crate::db::EventObject::Refund(id))),
            Self::Quote | Self::Deposit | Self::DepositAddress => None,
        }
    }
}

/// Applies a `POST /v1/{object}/{id}` update's `metadata` to the scope's object `id`, and returns
/// whether the object exists in the scope. Without `metadata` nothing changes. A change of an
/// object with a `*.updated` event (a refund) is announced by it, caused by `actor`.
pub async fn update<'c>(
    db: impl Acquire<'c, Database = Postgres>,
    routes: &crate::routes::RouteSet,
    object: Object,
    scope: Scope,
    id: Uuid,
    metadata: Option<&Value>,
    actor: &crate::audit::Actor,
) -> Result<bool, ApiError> {
    let update = metadata.map(MetadataUpdate::parse).transpose()?;
    let (select, write) = match object {
        Object::Quote => statements!("quotes"),
        Object::Deposit => statements!("deposits"),
        Object::Refund => statements!("refunds"),
        Object::DepositAddress => statements!("deposit_addresses"),
    };
    let mut transaction = db.begin().await?;
    let Some(Json(current)) = sqlx::query_scalar::<_, Json<Metadata>>(select)
        .bind(id)
        .bind(scope.account_id())
        .bind(scope.livemode())
        .fetch_optional(&mut *transaction)
        .await?
    else {
        transaction.rollback().await?;
        return Ok(false);
    };
    if let Some(update) = update {
        let merged = match update.apply(current.clone()) {
            Ok(merged) => merged,
            Err(error) => {
                // Awaited, so the object is unlocked before the refusal is answered.
                transaction.rollback().await?;
                return Err(error.into());
            }
        };
        if merged != current {
            let announced = match object.updated_event(id) {
                Some((event_type, event_object)) => {
                    let before =
                        crate::db::render(&mut transaction, routes, scope, event_object).await?;
                    Some((event_type, event_object, before))
                }
                None => None,
            };
            sqlx::query(write)
                .bind(id)
                .bind(Json(&merged))
                .execute(&mut *transaction)
                .await?;
            if let Some((event_type, event_object, before)) = announced {
                let event = crate::db::NewOutboxEvent::new(event_type, scope, event_object, actor);
                crate::db::enqueue_in(&mut transaction, routes, &event, Some(&before)).await?;
            }
        }
    }
    transaction.commit().await?;
    Ok(true)
}

/// Deserializes a present `metadata` as `Some`, including `null`, so that [`MetadataUpdate::parse`]
/// rejects `null` instead of reading it as absent.
pub fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_create_without_metadata_has_none() {
        assert_eq!(on_create(None).ok(), Some(Metadata::new()));
        assert_eq!(
            on_create(Some(&json!({ "order": "6735", "gone": "" }))).ok(),
            Some(Metadata::from([("order".to_owned(), "6735".to_owned())]))
        );
    }
}
