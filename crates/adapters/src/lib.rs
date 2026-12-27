//! External-system adapters for the Phala Pay service.

#![cfg_attr(
    test,
    allow(
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        clippy::expect_used,
        clippy::float_arithmetic,
        clippy::indexing_slicing,
        clippy::panic,
        clippy::unwrap_used
    )
)]

pub mod attestation;
pub mod chain;
pub mod http_signature;
pub mod pricing;
pub mod redaction;
pub mod risk;
pub mod signer;
