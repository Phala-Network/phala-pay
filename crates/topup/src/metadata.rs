//! Stripe's `metadata` (<https://docs.stripe.com/api/metadata>,
//! <https://docs.stripe.com/metadata>) on quotes, deposits, and refunds: up to 50 string key/value
//! pairs, keys of up to 40 characters without square brackets, values of up to 500 characters.
//! Deposit addresses carry it too; a deposit starts with a copy of its quote's or its deposit
//! address's.
//!
//! A request's `metadata` is merged into the object's: a key with a value sets it, a key whose
//! value is `""` unsets it, and `metadata: ""` unsets every key. The service never reads metadata.

use std::collections::BTreeMap;

use serde_json::Value;

/// An object's metadata as stored and returned: never an empty value.
pub type Metadata = BTreeMap<String, String>;

const MAX_KEYS: usize = 50;
const MAX_KEY_CHARS: usize = 40;
const MAX_VALUE_CHARS: usize = 500;

/// Metadata over a limit or of the wrong type: the request parameter it is about, and why.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct InvalidMetadata {
    /// `metadata`, or `metadata[key]`.
    pub param: String,
    /// What is wrong with it.
    pub message: String,
}

impl InvalidMetadata {
    fn new(param: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            param: param.into(),
            message: message.into(),
        }
    }
}

/// A request's `metadata` parameter, validated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataUpdate {
    /// `metadata: ""`: unset every key.
    Clear,
    /// Set each key with `Some`, unset each with `None` (a `""` value).
    Merge(BTreeMap<String, Option<String>>),
}

impl MetadataUpdate {
    /// Parses a request's `metadata`: an object of strings, or `""`.
    pub fn parse(value: &Value) -> Result<Self, InvalidMetadata> {
        let object = match value {
            Value::String(text) if text.is_empty() => return Ok(Self::Clear),
            Value::Object(object) => object,
            _ => {
                return Err(InvalidMetadata::new(
                    "metadata",
                    "metadata must be an object of string values, or \"\" to unset every key",
                ));
            }
        };
        let mut pairs = BTreeMap::new();
        for (key, value) in object {
            let param = || format!("metadata[{key}]");
            if key.is_empty() || key.chars().count() > MAX_KEY_CHARS {
                return Err(InvalidMetadata::new(
                    param(),
                    format!("metadata keys must contain 1 to {MAX_KEY_CHARS} characters"),
                ));
            }
            if key.contains(['[', ']']) {
                return Err(InvalidMetadata::new(
                    param(),
                    "metadata keys cannot contain square brackets",
                ));
            }
            let Value::String(value) = value else {
                return Err(InvalidMetadata::new(
                    param(),
                    "metadata values must be strings",
                ));
            };
            if value.chars().count() > MAX_VALUE_CHARS {
                return Err(InvalidMetadata::new(
                    param(),
                    format!("metadata values can contain up to {MAX_VALUE_CHARS} characters"),
                ));
            }
            pairs.insert(key.clone(), (!value.is_empty()).then(|| value.clone()));
        }
        Ok(Self::Merge(pairs))
    }

    /// The metadata an object holds after the update: `current` merged with it.
    pub fn apply(&self, mut current: Metadata) -> Result<Metadata, InvalidMetadata> {
        match self {
            Self::Clear => current.clear(),
            Self::Merge(pairs) => {
                for (key, value) in pairs {
                    match value {
                        Some(value) => current.insert(key.clone(), value.clone()),
                        None => current.remove(key),
                    };
                }
            }
        }
        if current.len() > MAX_KEYS {
            return Err(InvalidMetadata::new(
                "metadata",
                format!("metadata can have up to {MAX_KEYS} keys"),
            ));
        }
        Ok(current)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn param(value: &Value) -> Option<String> {
        match MetadataUpdate::parse(value).and_then(|update| update.apply(Metadata::new())) {
            Ok(_) => None,
            Err(error) => Some(error.param),
        }
    }

    #[test]
    fn limits_follow_stripe() {
        let fifty: serde_json::Map<String, Value> =
            (0..50).map(|n| (format!("k{n}"), json!("v"))).collect();
        assert_eq!(param(&Value::Object(fifty.clone())), None);
        let mut fifty_one = fifty;
        fifty_one.insert("k50".to_owned(), json!("v"));
        assert_eq!(
            param(&Value::Object(fifty_one)),
            Some("metadata".to_owned())
        );

        assert_eq!(param(&json!({ "k".repeat(40): "v" })), None);
        let long_key = "k".repeat(41);
        assert_eq!(
            param(&json!({ long_key.clone(): "v" })),
            Some(format!("metadata[{long_key}]"))
        );
        // Characters, not bytes.
        assert_eq!(param(&json!({ "é".repeat(40): "é".repeat(500) })), None);
        assert_eq!(
            param(&json!({ "order": "v".repeat(501) })),
            Some("metadata[order]".to_owned())
        );
        for key in ["a[b]", "a[", "]", ""] {
            assert_eq!(
                param(&json!({ key: "v" })),
                Some(format!("metadata[{key}]"))
            );
        }
        for value in [json!(1), json!(true), json!(null), json!({}), json!(["v"])] {
            assert_eq!(
                param(&json!({ "order": value })),
                Some("metadata[order]".to_owned())
            );
        }
        for metadata in [json!(null), json!("x"), json!(1), json!(["v"])] {
            assert_eq!(param(&metadata), Some("metadata".to_owned()));
        }
    }

    #[test]
    fn empty_values_unset_and_an_empty_string_unsets_everything() {
        let current = Metadata::from([
            ("a".to_owned(), "1".to_owned()),
            ("b".to_owned(), "2".to_owned()),
        ]);
        let merged = MetadataUpdate::parse(&json!({ "a": "", "c": "3" }))
            .and_then(|update| update.apply(current.clone()))
            .ok();
        assert_eq!(
            merged,
            Some(Metadata::from([
                ("b".to_owned(), "2".to_owned()),
                ("c".to_owned(), "3".to_owned()),
            ]))
        );
        let cleared = MetadataUpdate::parse(&json!(""))
            .and_then(|update| update.apply(current.clone()))
            .ok();
        assert_eq!(cleared, Some(Metadata::new()));
        // An empty object merges nothing.
        let unchanged = MetadataUpdate::parse(&json!({}))
            .and_then(|update| update.apply(current.clone()))
            .ok();
        assert_eq!(unchanged, Some(current));
        // The key limit applies to the merged result, so an update may replace keys at the limit.
        let full: Metadata = (0..50).map(|n| (format!("k{n}"), "v".to_owned())).collect();
        let swapped = MetadataUpdate::parse(&json!({ "k0": "", "new": "v" }))
            .and_then(|update| update.apply(full.clone()));
        assert!(swapped.is_ok());
        let over =
            MetadataUpdate::parse(&json!({ "new": "v" })).and_then(|update| update.apply(full));
        assert!(over.is_err());
    }
}
