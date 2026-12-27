//! Anvil and PostgreSQL coverage for the display-only pending view (architecture §8, §12): the
//! head scan, reorg removal, the finalized hand-off, and the quote `payment` object. The head scan
//! writes no events.

use crate::support::api::{self, Api, Merchant};
use crate::support::atomic;
use crate::support::client_quote;
use crate::support::fakes::DOLLAR_QUOTE;
use crate::support::routes;
use crate::support::sql;
use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use topup::api::AppState;
use topup::db::NewPendingTransfer;
use topup::scanner::{chain_routes, coverage_once, fast_once};
use topup_adapters::chain::evm::{EvmClient, FinalizedReader};
use uuid::Uuid;

use crate::support::chain::{ANVIL_PRIVATE_KEY, Anvil, CHAIN_ID, forge_create, run_checked};
use crate::support::seed::{self, NewAccount, NewAddress};
use crate::support::{TestDatabase, with_database};

const ANVIL_DEPLOYER: &str = "0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266";
/// With 32-slot epochs anvil reports `finalized = latest - 64`.
const FINALITY_LAG: u64 = 64;

#[tokio::test]
async fn pending_transfers_are_display_only_until_final() -> Result<()> {
    with_database(async |database| {
        // 32-slot epochs keep transfers above `finalized` for 64 blocks.
        let Some(anvil) = Anvil::start_if_available(&["--slots-in-an-epoch", "32"]).await? else {
            return Ok(());
        };
        run_scenario(database, &anvil).await
    })
    .await
}

async fn run_scenario(database: &TestDatabase, anvil: &Anvil) -> Result<()> {
    let pool = &database.app_pool;
    // Keep block time independent of host speed; each quote below sets its payment time.
    rpc(anvil, "anvil_setBlockTimestampInterval", &["0"])?;
    let token = forge_create(&anvil.rpc_url, MOCK_ERC20, &[])?;
    let other_token = forge_create(&anvil.rpc_url, MOCK_ERC20, &[])?;
    anvil.mine(FINALITY_LAG + 2)?;

    let route = routes::in_cents(routes::test_mode(CHAIN_ID, token));
    let route_set = api::route_set(vec![route.clone()]);
    let chain_routes = chain_routes(&route_set)
        .into_iter()
        .next()
        .context("one chain")?;
    let api = Checkout {
        merchant: Api::new(AppState {
            rate_lock_quotes: Arc::new(DOLLAR_QUOTE),
            ..api::state(pool, Arc::clone(&route_set))
        })
        .merchant(&seed_account(pool).await?),
        quotes: Mutex::default(),
    };
    let reader = FinalizedReader::new(Arc::new(EvmClient::new(&anvil.rpc_url)?));
    topup::checkpoint::advance(pool, CHAIN_ID, &reader, &reader).await?;
    coverage_once(pool, &reader, &reader, &chain_routes).await?;

    let lock_address = api.lock("checkout-1", anvil).await?;
    ensure!(
        api.payment("checkout-1").await?.is_null(),
        "unpaid quote has a payment"
    );
    ensure!(api.client_progress("checkout-1").await? == ("none".to_owned(), None));
    let other_quote = api.lock("checkout-0", anvil).await?;
    let before = Ledger::read(pool).await?;

    let snapshot = snapshot(anvil)?;
    transfer(&anvil.rpc_url, token, lock_address, 100)?;
    transfer(&anvil.rpc_url, other_token, other_quote, 5)?;
    transfer(&anvil.rpc_url, token, other_quote, 7)?;
    transfer(&anvil.rpc_url, token, other_quote, 0)?;

    fast_once(pool, &reader, &chain_routes, Default::default()).await?;
    // Only non-zero transfers of the routed token are requested and stored.
    ensure!(pending_rows(pool).await? == 2);
    ensure!(
        outbox_rows(pool).await? == 0,
        "the head scan wrote an event"
    );
    ensure!(
        Ledger::read(pool).await? == before,
        "a pending transfer changed deposits, locks, exposure, or transitions"
    );

    let lock = api.quote("checkout-1").await?;
    ensure!(
        lock["status"] == "open",
        "pending payment consumed the lock"
    );
    let payment = &lock["payment"];
    ensure!(payment["status"] == "seen", "unexpected payment {payment}");
    ensure!(payment["amount_atomic"] == "100");
    ensure!(payment["matches_quote"] == true);
    ensure!(
        payment["deposit"]
            .as_str()
            .is_some_and(|deposit| deposit.starts_with("dep_")),
        "{payment}"
    );
    ensure!(
        payment["confirmations"]
            .as_u64()
            .is_some_and(|value| value >= 1)
    );
    let (progress, confirmations) = api.client_progress("checkout-1").await?;
    ensure!(progress == "seen" && confirmations == payment["confirmations"].as_u64());
    let block_time = pending_block_time(pool, payment["tx_hash"].as_str().context("hash")?).await?;
    ensure!(
        payment["estimated_final_at"].as_i64()
            == Some((block_time + chrono::TimeDelta::minutes(15)).timestamp()),
        "estimated_final_at is not block time plus 15 minutes: {payment}"
    );

    // The routed token's non-zero transfer is shown, not matching its quote; the other token
    // and the zero transfer are not seen at all.
    let other = api.payment("checkout-0").await?;
    ensure!(
        other["amount_atomic"] == "7" && other["matches_quote"] == false,
        "{other}"
    );

    let _again = fast_once(pool, &reader, &chain_routes, Default::default()).await?;
    ensure!(pending_rows(pool).await? == 2);

    // A reorg that drops the transfers removes them from the pending view.
    revert(anvil, &snapshot)?;
    anvil.mine(8)?;
    let reorged = fast_once(pool, &reader, &chain_routes, Default::default()).await?;
    ensure!(
        pending_rows(pool).await? == 0,
        "unexpected reorg scan {reorged:?}"
    );
    ensure!(pending_rows(pool).await? == 0);
    ensure!(
        api.payment("checkout-1").await?.is_null(),
        "reorged payment still shown"
    );

    // Once final, the finalized scanner records the deposit and clears its pending row in the same
    // transaction, and the lock shows the finalized payment.
    next_block_after(
        anvil,
        api.quote("checkout-1").await?["window_start"]
            .as_i64()
            .context("window start")?,
    )?;
    transfer(&anvil.rpc_url, token, lock_address, 100)?;
    fast_once(pool, &reader, &chain_routes, Default::default()).await?;
    ensure!(pending_rows(pool).await? == 1);
    ensure!(
        outbox_rows(pool).await? == 0,
        "the head scan wrote an event"
    );
    anvil.mine(FINALITY_LAG)?;
    topup::checkpoint::advance(pool, CHAIN_ID, &reader, &reader).await?;
    let finalized = coverage_once(pool, &reader, &reader, &chain_routes).await?;
    ensure!(
        finalized.inserted == 1,
        "unexpected finalized scan {finalized:?}"
    );
    ensure!(pending_rows(pool).await? == 0, "finalized row was kept");
    let payment = api.payment("checkout-1").await?;
    ensure!(payment["status"] == "recorded", "unexpected {payment}");
    ensure!(payment["confirmations"].is_null());
    // Final but not yet valued and screened.
    ensure!(api.client_progress("checkout-1").await? == ("confirming".to_owned(), None));
    // A deposit reversed before finality is no payment; the page says it was reversed rather
    // than asking for a payment again.
    sql::execute_for(
        pool,
        "UPDATE deposits SET state = 'reversed' WHERE address_id = $1",
        api.address_id(pool, "checkout-1").await?,
    )
    .await?;
    ensure!(api.client_progress("checkout-1").await? == ("reversed".to_owned(), None));
    // Other assets and transfers outside this quote's window must not mark it reversed.
    let address_id = api.address_id(pool, "checkout-1").await?;
    let (window_start, expires_at): (DateTime<Utc>, DateTime<Utc>) = sql::row_for(
        pool,
        "SELECT window_start, expires_at FROM quotes WHERE address_id=$1",
        address_id,
    )
    .await?;
    let canonical_time: DateTime<Utc> = sql::value_for(
        pool,
        "SELECT block_time FROM deposits WHERE address_id=$1",
        address_id,
    )
    .await?;
    for (asset, block_time) in [
        (Address::repeat_byte(0xee), canonical_time),
        (token, window_start),
        (token, expires_at + chrono::Duration::seconds(1)),
        (token, canonical_time),
    ] {
        sqlx::query("UPDATE deposits SET asset_contract=$2, block_time=$3 WHERE address_id=$1")
            .bind(address_id)
            .bind(format!("{asset:#x}"))
            .bind(block_time)
            .execute(pool)
            .await?;
        let expected = if asset == token && block_time == canonical_time {
            "reversed"
        } else {
            "none"
        };
        ensure!(api.client_progress("checkout-1").await? == (expected.to_owned(), None));
    }

    // Underpay, then pay in full: the finalized underpayment does not consume the lock, so the
    // later exact payment is the one shown while it is still pending.
    let underpaid = api.lock("checkout-2", anvil).await?;
    transfer(&anvil.rpc_url, token, underpaid, 50)?;
    anvil.mine(FINALITY_LAG)?;
    topup::checkpoint::advance(pool, CHAIN_ID, &reader, &reader).await?;
    coverage_once(pool, &reader, &reader, &chain_routes).await?;
    transfer(&anvil.rpc_url, token, underpaid, 100)?;
    // Dust first, then the exact amount, both still pending.
    let dusted = api.lock("checkout-3", anvil).await?;
    transfer(&anvil.rpc_url, token, dusted, 1)?;
    transfer(&anvil.rpc_url, token, dusted, 100)?;
    fast_once(pool, &reader, &chain_routes, Default::default()).await?;
    for lock_ref in ["checkout-2", "checkout-3"] {
        let quote = api.quote(lock_ref).await?;
        let payment = &quote["payment"];
        ensure!(
            payment["status"] == "seen"
                && payment["amount_atomic"] == "100"
                && payment["matches_quote"] == true,
            "{lock_ref} does not show the payment that consumes it: {payment}; window=({}, \
                {}]; pending block times={:?}",
            quote["window_start"],
            quote["expires_at"],
            sqlx::query_scalar::<_, DateTime<Utc>>(
                "SELECT block_time FROM pending_transfers WHERE address_id=$1 ORDER BY \
                    block_number",
            )
            .bind(api.address_id(pool, lock_ref).await?)
            .fetch_all(pool)
            .await?
        );
    }

    // Once a deposit consumed the lock, that deposit is shown, whatever else arrived. The
    // underpayment is marked as the consumer by hand: an artificial state (the pump would consume
    // with the exact payment) used only to show the consuming deposit wins over the first
    // qualifying one.
    anvil.mine(FINALITY_LAG)?;
    topup::checkpoint::advance(pool, CHAIN_ID, &reader, &reader).await?;
    coverage_once(pool, &reader, &reader, &chain_routes).await?;
    let underpayment: Uuid = sql::value_for(
        pool,
        "SELECT id FROM deposits WHERE address_id = $1 AND amount_atomic = 50",
        api.address_id(pool, "checkout-2").await?,
    )
    .await?;
    let quote_id =
        topup::ids::parse(topup::ids::QUOTE, &api.id("checkout-2")?).context("quote id")?;
    sqlx::query(
        "UPDATE quotes SET status='consumed',consumed_by=$1,exposure_reserved=false,\
        closed_at=now() WHERE id=$2",
    )
    .bind(underpayment)
    .bind(quote_id)
    .execute(pool)
    .await?;
    sqlx::query("UPDATE deposits SET quote_id=$2 WHERE id=$1")
        .bind(underpayment)
        .bind(quote_id)
        .execute(pool)
        .await?;
    let payment = api.payment("checkout-2").await?;
    ensure!(
        payment["status"] == "recorded"
            && payment["deposit"] == topup::ids::format(topup::ids::DEPOSIT, underpayment),
        "consumed lock does not show its consuming deposit: {payment}"
    );
    // Each side expands the other.
    let deposit_id = topup::ids::format(topup::ids::DEPOSIT, underpayment);
    let quote_id = api.id("checkout-2")?;
    let quote = api
        .merchant
        .get(&format!("/v1/quotes/{quote_id}?expand[]=deposit"))
        .await?
        .ok()?;
    ensure!(quote["status"] == "complete", "{quote}");
    ensure!(
        quote["deposit"]["id"] == deposit_id && quote["deposit"]["quote"] == quote_id,
        "{quote}"
    );
    let deposit = api
        .merchant
        .get(&format!("/v1/deposits/{deposit_id}?expand[]=quote"))
        .await?
        .ok()?;
    ensure!(
        deposit["quote"]["id"] == quote_id && deposit["quote"]["deposit"] == deposit_id,
        "{deposit}"
    );
    ensure!(deposit["client_reference_id"] == "checkout-2" && deposit["asset"] == "pha");

    // A cancelled lock credits every payment at spot, so none is in time or within tolerance.
    let cancelled = api.lock("checkout-4", anvil).await?;
    let id = api.id("checkout-4")?;
    api.merchant
        .post(&format!("/v1/quotes/{id}/cancel"), &Value::Null)
        .await?
        .ok()?;
    next_block_after(
        anvil,
        api.quote("checkout-4").await?["expires_at"]
            .as_i64()
            .context("cancelled window end")?,
    )?;
    transfer(&anvil.rpc_url, token, cancelled, 100)?;
    anvil.mine(FINALITY_LAG)?;
    topup::checkpoint::advance(pool, CHAIN_ID, &reader, &reader).await?;
    coverage_once(pool, &reader, &reader, &chain_routes).await?;
    topup::locks::expire_once(pool, &route_set).await?;
    let lock = api.quote("checkout-4").await?;
    ensure!(lock["status"] == "canceled", "unexpected {lock}");
    ensure!(
        lock["payment"].is_null(),
        "out-of-window payment leaked onto canceled quote: {lock}"
    );
    Ok(())
}

#[tokio::test]
async fn a_lagging_head_leaves_pending_rows_above_it() -> Result<()> {
    with_database(async |database| run_lagging_head_scenario(&database.app_pool).await).await
}

async fn run_lagging_head_scenario(pool: &sqlx::PgPool) -> Result<()> {
    let (account, customer) =
        seed::create_account_and_customer(pool, &NewAccount::named("watch").in_test_mode(), "ws-0")
            .await?;
    seed::accept_assets(pool, account.id, false, CHAIN_ID, &["pha"]).await?;
    let address_id = Uuid::new_v4();
    seed::insert_address(
        pool,
        &NewAddress {
            id: address_id,
            chain_id: CHAIN_ID,
            route: "r".to_owned(),
            salt: B256::ZERO,
            address: Address::ZERO,
            ..NewAddress::of(customer.id, 0)
        },
    )
    .await?;

    // A head scan from a provider that lags behind a stored row leaves the row alone; the next
    // scan whose range covers it and does not see it removes it.
    let row = NewPendingTransfer {
        chain_id: CHAIN_ID,
        tx_hash: B256::repeat_byte(0x51),
        log_index: 0,
        receipt_log_index: 0,
        block_number: 50,
        block_hash: B256::repeat_byte(0x52),
        block_time: Utc::now(),
        address_id,
        asset_contract: Address::repeat_byte(0x53),
        from_address: Address::repeat_byte(0x54),
        amount_atomic: atomic(1),
    };
    topup::db::commit_head_scan(pool, CHAIN_ID, 10, 60, std::slice::from_ref(&row)).await?;
    let lagging = topup::db::commit_head_scan(pool, CHAIN_ID, 10, 40, &[]).await?;
    ensure!(
        lagging.removed == 0,
        "a lagging head deleted a row above it"
    );
    let covering = topup::db::commit_head_scan(pool, CHAIN_ID, 10, 60, &[]).await?;
    ensure!(covering.removed == 1, "an unseen row in range was kept");
    Ok(())
}

/// Every table a pending row must never touch.
#[derive(Debug, Eq, PartialEq)]
struct Ledger {
    deposits: i64,
    transitions: i64,
    locks: Vec<(String, Option<Uuid>, bool)>,
}

impl Ledger {
    async fn read(pool: &sqlx::PgPool) -> Result<Self> {
        Ok(Self {
            deposits: sql::value(pool, "SELECT count(*) FROM deposits").await?,
            transitions: sql::value(pool, "SELECT count(*) FROM transitions").await?,
            locks: sqlx::query_as(
                "SELECT status, consumed_by, exposure_reserved FROM quotes ORDER BY id",
            )
            .fetch_all(pool)
            .await?,
        })
    }
}

/// The payer-facing side of one merchant's quotes.
struct Checkout {
    merchant: Merchant,
    /// Quote ids and client secrets by the test's name for them.
    quotes: Mutex<BTreeMap<String, (String, String)>>,
}

impl Checkout {
    /// Creates a 100-cent quote for the named customer and returns its address.
    async fn lock(&self, name: &str, anvil: &Anvil) -> Result<Address> {
        let quote = self
            .merchant
            .post(
                "/v1/quotes",
                &json!({"client_reference_id": name, "amount": 100, "currency": "usd",
                       "chain_id": CHAIN_ID, "asset": "pha"}),
            )
            .await?
            .ok()?;
        let id = quote["id"].as_str().context("quote id")?.to_owned();
        let secret = quote["client_secret"]
            .as_str()
            .context("client secret")?
            .to_owned();
        self.quotes
            .lock()
            .map_err(|_| anyhow::anyhow!("quote map poisoned"))?
            .insert(name.to_owned(), (id, secret));
        next_block_after(
            anvil,
            quote["window_start"].as_i64().context("window start")?,
        )?;
        Ok(Address::from_str(
            quote["address"].as_str().context("quote address")?,
        )?)
    }

    fn id(&self, name: &str) -> Result<String> {
        Ok(self.quote_entry(name)?.0)
    }

    fn quote_entry(&self, name: &str) -> Result<(String, String)> {
        self.quotes
            .lock()
            .map_err(|_| anyhow::anyhow!("quote map poisoned"))?
            .get(name)
            .cloned()
            .context("unknown quote")
    }

    /// The payment progress the payer's page reads with the client secret.
    async fn client_progress(&self, name: &str) -> Result<(String, Option<u64>)> {
        let (_, secret) = self.quote_entry(name)?;
        let quote = client_quote(&self.merchant.api, &secret).await?;
        Ok((
            quote["payment_status"]
                .as_str()
                .context("payment_status")?
                .to_owned(),
            quote["confirmations"].as_u64(),
        ))
    }

    async fn address_id(&self, pool: &sqlx::PgPool, name: &str) -> Result<Uuid> {
        let quote = topup::ids::parse(topup::ids::QUOTE, &self.id(name)?).context("quote id")?;
        Ok(sql::value_for(pool, "SELECT address_id FROM quotes WHERE id = $1", quote).await?)
    }

    async fn quote(&self, name: &str) -> Result<Value> {
        let id = self.id(name)?;
        self.merchant.get(&format!("/v1/quotes/{id}")).await?.ok()
    }

    async fn payment(&self, name: &str) -> Result<Value> {
        Ok(self.quote(name).await?["payment"].clone())
    }
}

async fn pending_rows(pool: &sqlx::PgPool) -> Result<i64> {
    Ok(sql::value(pool, "SELECT count(*) FROM pending_transfers").await?)
}

async fn outbox_rows(pool: &sqlx::PgPool) -> Result<i64> {
    Ok(sql::value(pool, "SELECT count(*) FROM events").await?)
}

async fn pending_block_time(pool: &sqlx::PgPool, tx_hash: &str) -> Result<DateTime<Utc>> {
    Ok(sql::value_for(
        pool,
        "SELECT block_time FROM pending_transfers WHERE tx_hash = $1",
        tx_hash,
    )
    .await?)
}

/// Seeds a test-mode account and its customer `ws-pending`; returns the account's test key.
async fn seed_account(pool: &sqlx::PgPool) -> Result<String> {
    let (account, _) = seed::create_account_and_customer(
        pool,
        &NewAccount::named("phala-cloud")
            .in_test_mode()
            .with_webhook("https://product.test/webhooks"),
        "ws-pending",
    )
    .await?;
    seed::set_treasury(pool, account.id, false, CHAIN_ID, seed::FIXTURE_TREASURY).await?;
    seed::accept_assets(pool, account.id, false, CHAIN_ID, &["pha"]).await?;
    Ok(seed::create_api_key(pool, account.id, false).await?)
}

const MOCK_ERC20: &str = "test/mocks/MockTokens.sol:MockERC20";

fn rpc(anvil: &Anvil, method: &str, params: &[&str]) -> Result<String> {
    let mut arguments = vec!["rpc", "--rpc-url", &anvil.rpc_url, method];
    arguments.extend_from_slice(params);
    let output = run_checked("cast", &arguments, None)?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn next_block_after(anvil: &Anvil, boundary: i64) -> Result<()> {
    let head: Value =
        serde_json::from_str(&rpc(anvil, "eth_getBlockByNumber", &["latest", "false"])?)?;
    let timestamp = i64::from_str_radix(
        head["timestamp"]
            .as_str()
            .context("head timestamp")?
            .trim_start_matches("0x"),
        16,
    )?;
    let next = timestamp
        .max(boundary)
        .checked_add(1)
        .context("next block timestamp")?;
    rpc(anvil, "evm_setNextBlockTimestamp", &[&next.to_string()])?;
    Ok(())
}

fn snapshot(anvil: &Anvil) -> Result<String> {
    Ok(rpc(anvil, "evm_snapshot", &[])?
        .trim_matches('"')
        .to_owned())
}

fn revert(anvil: &Anvil, snapshot: &str) -> Result<()> {
    ensure!(
        rpc(anvil, "evm_revert", &[snapshot])? == "true",
        "revert failed"
    );
    Ok(())
}

fn transfer(rpc_url: &str, token: Address, recipient: Address, amount: u64) -> Result<()> {
    for (signature, target) in [
        ("mint(address,uint256)", ANVIL_DEPLOYER.to_owned()),
        ("transfer(address,uint256)", format!("{recipient:#x}")),
    ] {
        run_checked(
            "cast",
            &[
                "send",
                "--rpc-url",
                rpc_url,
                "--private-key",
                ANVIL_PRIVATE_KEY,
                &format!("{token:#x}"),
                signature,
                &target,
                &amount.to_string(),
            ],
            None,
        )?;
    }
    Ok(())
}
