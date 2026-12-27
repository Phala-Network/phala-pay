//! Quotes created below the API, for tests of what follows a quote.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;
use topup::client_secret::ClientSecretKey;
use topup::db::{Account, Customer};
use topup::locks::{self, Creation, QuoteProvider, RateLock, RateLockError};
use topup_core::money::MinorAmount;
use topup_core::route::RouteFile;

/// Prices and creates a quote of `cents` on `route` for `customer` of `account`, as `POST
/// /v1/quotes` does.
pub async fn create(
    pool: &PgPool,
    prices: &Arc<dyn QuoteProvider>,
    account: &Account,
    customer: &Customer,
    route: &RouteFile,
    cents: u64,
    metadata: &BTreeMap<String, String>,
) -> Result<RateLock, RateLockError> {
    // Later than the budget `price` keeps to by itself.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let credit = MinorAmount::new(cents);
    let priced = locks::price(pool, prices, account, customer, route, credit, deadline).await?;
    let mut transaction = pool.begin().await?;
    let creation = Creation {
        route,
        max_issued_addresses: 1000,
        priced: &priced,
        metadata,
    };
    let secrets = ClientSecretKey::ephemeral();
    let (quote, _) =
        locks::create_in(&mut transaction, &secrets, account, customer, creation).await?;
    transaction.commit().await?;
    Ok(quote)
}
