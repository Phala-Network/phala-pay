//! Stand-ins for the services outside the process, each with one fixed answer.

use alloy_primitives::Address;
use async_trait::async_trait;
use serde_json::{Value, json};
use topup::locks::QuoteProvider;
use topup::locks::pricing::ValidatedQuote;
use topup::refunds::{DestinationScreener, DestinationScreening};
use topup_adapters::pricing::{Observation, PriceError, PriceSource};
use topup_adapters::risk::SanctionsSource;
use topup_core::money::{PRICE_SCALE, ScaledPrice};
use topup_core::route::RouteFile;
use topup_core::screening::{SanctionsResult, SanctionsVerdict};

/// Quotes every token at this many hundred-millionths of a dollar.
pub struct FixedQuote(pub u64);

/// Quotes every token at $1.
pub const DOLLAR_QUOTE: FixedQuote = FixedQuote(100_000_000);

#[async_trait]
impl QuoteProvider for FixedQuote {
    async fn quote(
        &self,
        _route: &RouteFile,
        _deadline: tokio::time::Instant,
    ) -> Result<ValidatedQuote, Value> {
        Ok(ValidatedQuote {
            price: ScaledPrice::new(self.0, PRICE_SCALE).expect("fixed quote"),
            evidence: json!({"mode": "spot"}),
        })
    }
}

/// A price source that always observes this.
pub struct FixedPrice(pub Observation);

#[async_trait]
impl PriceSource for FixedPrice {
    async fn observe(&self) -> Result<Observation, PriceError> {
        Ok(self.0.clone())
    }
}

/// A sanctions source with this verdict on every address.
pub struct Sanctions(pub SanctionsVerdict);

#[async_trait]
impl SanctionsSource for Sanctions {
    async fn sanctions(&self, _address: Address, _block_number: u64) -> SanctionsResult {
        SanctionsResult::new(self.0)
    }
}

/// Screening that clears every address.
pub const CLEAR: Screening = Screening(DestinationScreening::Clear);

/// Screening of refund destinations and treasuries with this answer for every address.
pub struct Screening(pub DestinationScreening);

#[async_trait]
impl DestinationScreener for Screening {
    async fn screen(&self, _route: &RouteFile, _destination: Address) -> DestinationScreening {
        self.0
    }
}
