//! Amounts in cents in JSON: at most [`MAX_CENTS`], whatever is stored.
//!
//! The API refuses a larger amount and computes none, but v0.15.0 could store one: a term of the
//! payment settings, an operator's cap, or an event recorded with a maximum of 2^64 - 1.

use serde::{Serialize, Serializer};
use serde_json::Value;
use topup_core::money::MAX_CENTS;

/// Writes an amount in cents, for `#[serde(serialize_with)]`.
#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes the field by reference.
pub(crate) fn serialize<S: Serializer>(cents: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64((*cents).min(MAX_CENTS))
}

/// [`serialize`] for an amount that may be absent.
#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes the field by reference.
pub(crate) fn serialize_option<S: Serializer>(
    cents: &Option<u64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    cents
        .map(|cents| cents.min(MAX_CENTS))
        .serialize(serializer)
}

/// Caps every integer of a stored object or response, which was rendered when it was stored. No
/// other integer of the API comes near [`MAX_CENTS`].
pub(crate) fn cap(stored: &mut Value) {
    match stored {
        Value::Number(number) if number.as_u64().is_some_and(|value| value > MAX_CENTS) => {
            *stored = MAX_CENTS.into();
        }
        Value::Array(items) => items.iter_mut().for_each(cap),
        Value::Object(fields) => fields.values_mut().for_each(cap),
        _ => {}
    }
}
