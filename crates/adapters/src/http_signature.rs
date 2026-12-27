//! RFC 9421 HTTP Message Signatures: the one signing and verification profile.
//!
//! The service authenticates product and admin requests with [`verify`]. Every header
//! value is serialized or parsed as an RFC 8941 Structured Field, so a verifier accepts any
//! signature label, any parameter order, and an optional `alg="ed25519"` parameter.
//!
//! A verifier reconstructs `@target-uri` (RFC 9421 section 2.2.2) from its own configured
//! [`PublicOrigin`] and the request's path and query, never from `Host` or `X-Forwarded-*`
//! headers: behind a TLS-terminating gateway those describe the internal hop, not the URI the
//! signer addressed.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use sfv::{BareItem, Dictionary, FieldType as _, List, ListEntry, Parser, Version};
use sha2::{Digest, Sha256};

/// Components every signature must cover, in order.
const REQUIRED_COMPONENTS: [&str; 3] = ["@method", "@target-uri", "content-digest"];
/// Optional fourth component, required whenever the request carries the header.
const IDEMPOTENCY_COMPONENT: &str = "idempotency-key";
/// Maximum distance between `created` and the verifier's clock.
pub const MAX_CLOCK_SKEW_SECONDS: u64 = 300;

/// The scheme and authority a verifier is publicly reachable at, such as
/// `https://topup.example`.
///
/// Parsing accepts `http` and `https` with a host and optional port, and rejects user
/// information, a path other than `/`, a query, and a fragment. The scheme and host are
/// lowercased and a default port is dropped, matching the URI an HTTP client sends.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublicOrigin(String);

/// Why a configured public origin was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidPublicOrigin(&'static str);

impl PublicOrigin {
    /// Parses and normalizes a configured origin.
    pub fn parse(value: &str) -> Result<Self, InvalidPublicOrigin> {
        let url = url::Url::parse(value)
            .map_err(|_| InvalidPublicOrigin("public origin must be an absolute URL"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(InvalidPublicOrigin(
                "public origin scheme must be http or https",
            ));
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err(InvalidPublicOrigin("public origin must include a host"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(InvalidPublicOrigin(
                "public origin must not include user information",
            ));
        }
        if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return Err(InvalidPublicOrigin(
                "public origin must not include a path, query, or fragment",
            ));
        }
        Ok(Self(url.origin().ascii_serialization()))
    }

    /// Returns the `@target-uri` for a request whose target has `path_and_query`, the raw
    /// origin-form path and optional query as received.
    pub fn target_uri(&self, path_and_query: &str) -> String {
        format!("{}{path_and_query}", self.0)
    }
}

impl std::fmt::Display for PublicOrigin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A configured RFC 9421 ed25519 verification key of the admin API.
#[derive(Clone, Debug)]
pub struct VerificationKey {
    /// Key identifier required in `Signature-Input`.
    pub kid: String,
    /// The public key.
    pub key: VerifyingKey,
}

impl VerificationKey {
    /// Whether `other` has the same public key, whatever its identifier.
    #[must_use]
    pub fn same_public_key(&self, other: &Self) -> bool {
        self.key == other.key
    }

    /// Parses a standard-base64 raw ed25519 public key.
    pub fn from_base64(kid: String, encoded: &str) -> Result<Self, &'static str> {
        let decoded = STANDARD
            .decode(encoded)
            .map_err(|_| "public key must be standard base64")?;
        let bytes: [u8; 32] = decoded
            .try_into()
            .map_err(|_| "public key must contain 32 bytes")?;
        let key = VerifyingKey::from_bytes(&bytes)
            .map_err(|_| "public key is not a valid ed25519 key")?;
        Ok(Self { kid, key })
    }
}

/// The signed parts of one inbound HTTP request. `Content-Digest` stands for the body, which
/// [`verify_content_digest`] checks.
#[derive(Clone, Copy, Debug)]
pub struct SignedMessage<'a> {
    /// HTTP method, for example `POST`.
    pub method: &'a str,
    /// Absolute target URI as seen by the signer.
    pub target_uri: &'a str,
    /// Raw `Content-Digest` header value.
    pub content_digest: &'a str,
    /// Raw `Idempotency-Key` header value, when present.
    pub idempotency_key: Option<&'a str>,
    /// Raw `Signature-Input` header value.
    pub signature_input: &'a str,
    /// Raw `Signature` header value.
    pub signature: &'a str,
}

/// A signature which verified under the configured key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedSignature {
    /// Key identifier from the verified signature parameters.
    pub keyid: String,
    /// Unix `created` timestamp from the verified signature parameters.
    pub created: i64,
    /// SHA-256 of the signature bytes, used for single-use tracking.
    pub signature_hash: [u8; 32],
    /// Whether the verified signature covered `idempotency-key`.
    pub covers_idempotency_key: bool,
}

/// Opaque verification failure; callers answer `401` without detail.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("HTTP message signature verification failed")]
pub struct VerificationFailed;

/// The covered components of one request, as their header values were sent.
#[derive(Clone, Copy, Debug)]
struct Components<'a> {
    method: &'a str,
    target_uri: &'a str,
    content_digest: &'a str,
    idempotency_key: Option<&'a str>,
}

impl<'a> Components<'a> {
    /// Returns the covered `(identifier, value)` pairs in profile order.
    fn lines(&self) -> Vec<(&'static str, &'a str)> {
        let mut lines = REQUIRED_COMPONENTS
            .into_iter()
            .zip([self.method, self.target_uri, self.content_digest])
            .collect::<Vec<_>>();
        if let Some(idempotency_key) = self.idempotency_key {
            lines.push((IDEMPOTENCY_COMPONENT, idempotency_key));
        }
        lines
    }
}

/// Returns the `Content-Digest` header value of `body`.
#[must_use]
pub fn content_digest(body: &[u8]) -> String {
    format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(body)))
}

/// Verifies one request's signature against a pinned `(keyid, public key)` pair at Unix time `now`,
/// from its headers alone, so that a verifier need not read the body of an unsigned request. The
/// request is authentic only once [`verify_content_digest`] accepts its body too.
///
/// Every dictionary member of `Signature-Input` is tried; the first entry which covers exactly
/// the profile components, names `keyid`, is fresh, and verifies returns success. When the
/// request carries `Idempotency-Key`, the verified signature must cover it.
pub fn verify(
    message: &SignedMessage<'_>,
    keyid: &str,
    key: &VerifyingKey,
    now: i64,
) -> Result<VerifiedSignature, VerificationFailed> {
    parse_content_digest(message.content_digest)?;
    let signature_inputs = parse_dictionary(message.signature_input)?;
    let signatures = parse_dictionary(message.signature)?;
    let idempotency_key = message.idempotency_key.map(str::trim);

    for (label, entry) in &signature_inputs {
        let Ok(parsed) = parse_signature_input_entry(entry) else {
            continue;
        };
        if parsed.covers_idempotency_key != idempotency_key.is_some() {
            continue;
        }
        if parsed.keyid != keyid || now.abs_diff(parsed.created) > MAX_CLOCK_SKEW_SECONDS {
            continue;
        }
        let Some(signature_bytes) = signature_bytes(signatures.get(label.as_str())) else {
            continue;
        };
        let Ok(signature) = Signature::from_slice(signature_bytes) else {
            continue;
        };
        let components = Components {
            method: message.method,
            target_uri: message.target_uri,
            content_digest: message.content_digest.trim(),
            idempotency_key,
        };
        let base = signature_base(&components.lines(), &parsed.parameters);
        if key.verify_strict(base.as_bytes(), &signature).is_ok() {
            return Ok(VerifiedSignature {
                keyid: parsed.keyid,
                created: parsed.created,
                signature_hash: Sha256::digest(signature_bytes).into(),
                covers_idempotency_key: parsed.covers_idempotency_key,
            });
        }
    }
    Err(VerificationFailed)
}

/// Returns the key ids named by the well-formed profile entries of `Signature-Input`, in order,
/// so a verifier can choose the key to verify with. Nothing here is verified.
#[must_use]
pub fn signature_keyids(signature_input: &str) -> Vec<String> {
    parse_dictionary(signature_input)
        .map(|entries| {
            entries
                .values()
                .filter_map(|entry| parse_signature_input_entry(entry).ok())
                .map(|parsed| parsed.keyid)
                .collect()
        })
        .unwrap_or_default()
}

/// Checks the exact request body bytes against the raw `Content-Digest` header value.
pub fn verify_content_digest(value: &str, body: &[u8]) -> Result<(), VerificationFailed> {
    let expected: [u8; 32] = Sha256::digest(body).into();
    if parse_content_digest(value)? == expected {
        Ok(())
    } else {
        Err(VerificationFailed)
    }
}

/// Decodes the one supported form, `sha-256=:<base64 of 32 bytes>:`.
fn parse_content_digest(value: &str) -> Result<[u8; 32], VerificationFailed> {
    let encoded = value
        .trim()
        .strip_prefix("sha-256=:")
        .and_then(|value| value.strip_suffix(':'))
        .ok_or(VerificationFailed)?;
    STANDARD
        .decode(encoded)
        .map_err(|_| VerificationFailed)?
        .try_into()
        .map_err(|_| VerificationFailed)
}

struct ParsedSignatureInput {
    created: i64,
    keyid: String,
    parameters: String,
    covers_idempotency_key: bool,
}

fn parse_dictionary(value: &str) -> Result<Dictionary, VerificationFailed> {
    Parser::new(value.trim())
        .with_version(Version::Rfc8941)
        .parse()
        .map_err(|_| VerificationFailed)
}

fn parse_signature_input_entry(
    entry: &ListEntry,
) -> Result<ParsedSignatureInput, VerificationFailed> {
    let ListEntry::InnerList(inner_list) = entry else {
        return Err(VerificationFailed);
    };
    let covers_idempotency_key = match inner_list.items.len() {
        3 => false,
        4 => true,
        _ => return Err(VerificationFailed),
    };
    let expected = REQUIRED_COMPONENTS
        .iter()
        .chain(covers_idempotency_key.then_some(&IDEMPOTENCY_COMPONENT));
    for (item, expected) in inner_list.items.iter().zip(expected) {
        if !item.params.is_empty() {
            return Err(VerificationFailed);
        }
        let BareItem::String(component) = &item.bare_item else {
            return Err(VerificationFailed);
        };
        if component.as_str() != *expected {
            return Err(VerificationFailed);
        }
    }

    let created = match inner_list.params.get("created") {
        Some(BareItem::Integer(created)) => (*created).into(),
        _ => return Err(VerificationFailed),
    };
    let keyid = match inner_list.params.get("keyid") {
        Some(BareItem::String(keyid)) if !keyid.as_str().is_empty() => keyid.as_str().to_owned(),
        _ => return Err(VerificationFailed),
    };
    match inner_list.params.get("alg") {
        None => {}
        Some(BareItem::String(algorithm)) if algorithm.as_str() == "ed25519" => {}
        Some(_) => return Err(VerificationFailed),
    }

    let parameters = List::from([entry.clone()])
        .serialize()
        .ok_or(VerificationFailed)?;
    Ok(ParsedSignatureInput {
        created,
        keyid,
        parameters,
        covers_idempotency_key,
    })
}

fn signature_bytes(entry: Option<&ListEntry>) -> Option<&[u8]> {
    let ListEntry::Item(item) = entry? else {
        return None;
    };
    if !item.params.is_empty() {
        return None;
    }
    let BareItem::ByteSequence(bytes) = &item.bare_item else {
        return None;
    };
    Some(bytes)
}

/// Formats the RFC 9421 section 2.5 signature base; signing and verification both use it.
fn signature_base(components: &[(&str, &str)], parameters: &str) -> String {
    let mut base = String::new();
    for (identifier, value) in components {
        base.push('"');
        base.push_str(identifier);
        base.push_str("\": ");
        base.push_str(value);
        base.push('\n');
    }
    base.push_str("\"@signature-params\": ");
    base.push_str(parameters);
    base
}

#[cfg(test)]
mod tests {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ed25519_dalek::{Signer as _, SigningKey};

    use super::*;

    #[test]
    fn public_origin_is_normalized_and_validated() {
        for (input, expected) in [
            ("https://topup.example", "https://topup.example"),
            ("https://Topup.Example/", "https://topup.example"),
            ("https://topup.example:443", "https://topup.example"),
            ("http://127.0.0.1:18080", "http://127.0.0.1:18080"),
            ("https://topup.example:8443", "https://topup.example:8443"),
        ] {
            assert_eq!(
                PublicOrigin::parse(input).map(|origin| origin.to_string()),
                Ok(expected.to_owned()),
                "{input}"
            );
        }
        for input in [
            "",
            "topup.example",
            "/v1",
            "ftp://topup.example",
            "https://user@topup.example",
            "https://topup.example/api",
            "https://topup.example/?a=1",
            "https://topup.example/#top",
        ] {
            assert!(PublicOrigin::parse(input).is_err(), "{input}");
        }
        assert_eq!(
            PublicOrigin::parse("https://topup.example")
                .map(|origin| origin.target_uri("/v1/products/acme/accounts?x=1")),
            Ok("https://topup.example/v1/products/acme/accounts?x=1".to_owned())
        );
    }

    const NOW: i64 = 1_800_000_000;
    const URI: &str = "https://product.example/settlements";
    const KEY: &str = "\"deposit:abc\"";
    const BODY: &[u8] = b"{\"version\":1}";

    fn digest() -> String {
        format!("sha-256=:{}:", STANDARD.encode(Sha256::digest(BODY)))
    }

    struct Signed {
        input: String,
        signature: String,
    }

    /// Signs `components` with parameters serialized exactly as `parameters`.
    fn sign(label: &str, components: &str, parameters: &str, idempotency: bool) -> Signed {
        let key = SigningKey::from_bytes(&[5; 32]);
        let signature_params = format!("({components}){parameters}");
        let digest = digest();
        let components = Components {
            method: "POST",
            target_uri: URI,
            content_digest: &digest,
            idempotency_key: idempotency.then_some(KEY),
        };
        let base = signature_base(&components.lines(), &signature_params);
        let signature = STANDARD.encode(key.sign(base.as_bytes()).to_bytes());
        Signed {
            input: format!("{label}={signature_params}"),
            signature: format!("{label}=:{signature}:"),
        }
    }

    fn check(signed: &Signed, idempotency: bool) -> Result<VerifiedSignature, VerificationFailed> {
        let digest = digest();
        verify(
            &SignedMessage {
                method: "POST",
                target_uri: URI,
                content_digest: &digest,
                idempotency_key: idempotency.then_some(KEY),
                signature_input: &signed.input,
                signature: &signed.signature,
            },
            "settlement/v1",
            &SigningKey::from_bytes(&[5; 32]).verifying_key(),
            NOW,
        )
    }

    const SETTLEMENT_COMPONENTS: &str =
        "\"@method\" \"@target-uri\" \"content-digest\" \"idempotency-key\"";

    #[test]
    fn signature_input_requires_the_exact_covered_components() {
        let parse = |input: &str| {
            let dictionary = parse_dictionary(input).expect("valid structured field");
            let entry = dictionary.get("sig1").expect("sig1 member");
            parse_signature_input_entry(entry).map(|parsed| parsed.covers_idempotency_key)
        };
        let parameters = ";created=1;keyid=\"product/v1\"";
        assert_eq!(
            parse(&format!(
                "sig1=(\"@method\" \"@target-uri\" \"content-digest\"){parameters}"
            )),
            Ok(false)
        );
        assert_eq!(
            parse(&format!("sig1=({SETTLEMENT_COMPONENTS}){parameters}")),
            Ok(true)
        );
        for rejected in [
            "(\"@method\" \"@target-uri\")",
            "(\"@method\" \"@target-uri\" \"content-digest\" \"x-extra\")",
            "(\"@method\";req \"@target-uri\" \"content-digest\")",
            "(\"@method\" \"@target-uri\" \"content-digest\";sf \"idempotency-key\")",
        ] {
            assert_eq!(
                parse(&format!("sig1={rejected}{parameters}")),
                Err(VerificationFailed),
                "{rejected} must be rejected"
            );
        }
    }

    #[test]
    fn accepts_the_profile_covering_idempotency_key() {
        let signed = sign(
            "sig1",
            SETTLEMENT_COMPONENTS,
            &format!(";created={NOW};keyid=\"settlement/v1\""),
            true,
        );
        let verified = check(&signed, true).expect("profile verifies");
        assert!(verified.covers_idempotency_key);
        assert_eq!(verified.created, NOW);
    }

    #[test]
    fn accepts_any_label_reordered_parameters_and_optional_alg() {
        for (label, parameters) in [
            ("product", format!(";created={NOW};keyid=\"settlement/v1\"")),
            ("x", format!(";keyid=\"settlement/v1\";created={NOW}")),
            (
                "sig2",
                format!(";alg=\"ed25519\";keyid=\"settlement/v1\";created={NOW}"),
            ),
            (
                "sig1",
                format!(";created={NOW};keyid=\"settlement/v1\";alg=\"ed25519\""),
            ),
        ] {
            let signed = sign(label, SETTLEMENT_COMPONENTS, &parameters, true);
            assert!(
                check(&signed, true).is_ok(),
                "{label} with {parameters} must verify"
            );
        }
    }

    #[test]
    fn finds_the_matching_member_among_several_signatures() {
        let other = sign(
            "other",
            SETTLEMENT_COMPONENTS,
            &format!(";created={NOW};keyid=\"other/v1\""),
            true,
        );
        let ours = sign(
            "ours",
            SETTLEMENT_COMPONENTS,
            &format!(";created={NOW};keyid=\"settlement/v1\""),
            true,
        );
        let combined = Signed {
            input: format!("{}, {}", other.input, ours.input),
            signature: format!("{}, {}", other.signature, ours.signature),
        };
        assert!(check(&combined, true).is_ok());
    }

    #[test]
    fn signature_keyids_lists_well_formed_entries() {
        let input = format!(
            "a=(\"@method\" \"@target-uri\" \"content-digest\");created={NOW};keyid=\"acme/v1\", \
             b=(\"@method\");created={NOW};keyid=\"other/v1\""
        );
        assert_eq!(signature_keyids(&input), ["acme/v1"]);
        assert!(signature_keyids("not a dictionary(").is_empty());
    }

    #[test]
    fn rejects_wrong_alg_keyid_skew_and_idempotency_coverage() {
        let parameters = [
            format!(";created={NOW};keyid=\"settlement/v1\";alg=\"rsa-pss-sha512\""),
            format!(";created={NOW};keyid=\"settlement/v2\""),
            format!(";created={};keyid=\"settlement/v1\"", NOW - 301),
            ";keyid=\"settlement/v1\"".to_owned(),
        ];
        for parameters in parameters {
            let signed = sign("sig1", SETTLEMENT_COMPONENTS, &parameters, true);
            assert!(check(&signed, true).is_err(), "{parameters} must fail");
        }

        let uncovered = sign(
            "sig1",
            "\"@method\" \"@target-uri\" \"content-digest\"",
            &format!(";created={NOW};keyid=\"settlement/v1\""),
            false,
        );
        assert!(check(&uncovered, false).is_ok());
        assert!(
            check(&uncovered, true).is_err(),
            "a present Idempotency-Key must be covered"
        );

        let reordered_components = sign(
            "sig1",
            "\"@target-uri\" \"@method\" \"content-digest\" \"idempotency-key\"",
            &format!(";created={NOW};keyid=\"settlement/v1\""),
            true,
        );
        assert!(check(&reordered_components, true).is_err());
    }

    #[test]
    fn content_digest_rejects_a_tampered_body_and_a_malformed_value() {
        assert_eq!(verify_content_digest(&digest(), BODY), Ok(()));
        for (value, body) in [
            (digest(), b"{\"version\":2}".as_slice()),
            (digest().replace("sha-256", "sha-512"), BODY),
            ("sha-256=:not base64:".to_owned(), BODY),
            (String::new(), BODY),
        ] {
            assert_eq!(
                verify_content_digest(&value, body),
                Err(VerificationFailed),
                "{value}"
            );
        }
    }

    #[test]
    fn rfc_9421_ed25519_example_matches_base_and_signature() {
        let components = [
            ("date", "Tue, 20 Apr 2021 02:07:55 GMT"),
            ("@method", "POST"),
            ("@path", "/foo"),
            ("@authority", "example.com"),
            ("content-type", "application/json"),
            ("content-length", "18"),
        ];
        let parameters = concat!(
            "(\"date\" \"@method\" \"@path\" \"@authority\" ",
            "\"content-type\" \"content-length\");created=1618884473;",
            "keyid=\"test-key-ed25519\""
        );
        let base = signature_base(&components, parameters);
        let private = URL_SAFE_NO_PAD
            .decode("n4Ni-HpISpVObnQMW0wOhCKROaIKqKtW_2ZYb2p9KcU")
            .expect("RFC key is valid base64url");
        let private: [u8; 32] = private.try_into().expect("RFC key is 32 bytes");
        let key = SigningKey::from_bytes(&private);
        let signature = key.sign(base.as_bytes());
        assert_eq!(
            STANDARD.encode(signature.to_bytes()),
            concat!(
                "wqcAqbmYJ2ji2glfAMaRy4gruYYnx2nEFN2HN6jrnDnQCK1",
                "u02Gb04v9EDgwUPiu4A0w6vuQv5lIp5WPpBKRCw=="
            )
        );
        assert!(
            key.verifying_key()
                .verify_strict(base.as_bytes(), &signature)
                .is_ok()
        );
    }
}
