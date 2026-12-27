//! The routes tests pay, all derived from `fixtures/phala-cloud-pha.yaml`.

use alloy_primitives::{Address, U256};
use topup_core::money::{AtomicAmount, Bps};
use topup_core::route::{Bounded, RouteFile};

/// The fixture itself: PHA on Ethereum, live, credited at `finalized`.
pub fn pha() -> RouteFile {
    let route: RouteFile = serde_saphyr::from_str(include_str!("../fixtures/phala-cloud-pha.yaml"))
        .expect("route fixture parses");
    route.validate().expect("route fixture validates");
    route
}

/// The fixture in test mode for the token `token` of the test chain `chain_id`.
pub fn test_mode(chain_id: u64, token: Address) -> RouteFile {
    let mut route = pha();
    route.livemode = false;
    route.chain.chain_id = chain_id;
    route.asset.contract = token;
    route
}

/// The fixture's token as the route `name` of another chain.
pub fn named(name: &str, chain_id: u64, livemode: bool) -> RouteFile {
    let mut route = pha();
    name.clone_into(&mut route.route);
    route.livemode = livemode;
    route.chain.chain_id = chain_id;
    route
}

/// `route` for a token of two decimals, quoted without a spread and accepting any amount, so at
/// $1 a token one atomic unit is one cent.
pub fn in_cents(mut route: RouteFile) -> RouteFile {
    route.asset.decimals = 2;
    route.asset.quote_amount_decimals = 2;
    route.merchant.quote_spread_bps = Bounded::at(Bps::new(0).expect("zero bps"));
    route.merchant.min_amount = Bounded::at(1);
    route.merchant.min_deposit_atomic = Bounded::at(AtomicAmount::new(U256::ONE));
    route.merchant.max_deposit_atomic = Bounded::at(AtomicAmount::new(U256::from(1_000_000)));
    route
}
