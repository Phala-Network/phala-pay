//! The balance (`GET /v1/balance`), the sweeps (`GET /v1/sweeps`), and the forwarders
//! (`GET /v1/forwarders`) of docs/design/multi-tenant.md D4 and §13: balances come from deposits
//! not reversed minus finalized `Flushed` events, a sweep is such an event, a deposit is `swept`
//! once a sweep after it moved its forwarder's balance, and `sweepable` never lists a forwarder
//! holding a sanctioned or unscreened deposit or paying a sanctioned treasury. The operator's
//! deposit view is the merchant's with `admin` internals.

use crate::support::atomic;
use crate::support::fakes::Screening;
use crate::support::sql;
use std::sync::Arc;

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use axum::http::{Method, StatusCode};
use chrono::Utc;
use serde_json::{Value, json};
use topup::api::AppState;
use topup::db::NewDeposit;
use topup::refunds::DestinationScreening;
use topup_core::deposit::{DepositState, RejectReason};
use topup_core::route::RouteFile;
use uuid::Uuid;

use crate::support::api::{self, ADMIN_KID, Answer, Api};
use crate::support::routes;
use crate::support::seed::{self, NewAccount, NewAddress};
use crate::support::{
    SignatureOptions, SignatureParameter, signed_request_with_options, with_database,
};

#[tokio::test]
async fn balance_sweeps_and_sweepable_forwarders_follow_final_deposits_and_flushes() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let token = format!("{:#x}", fixture.route.asset.contract);
        // a: 100 final, 30 swept. b: 50 final, 20 not final yet. c: 10 final beside a
        // sanctioned deposit of 5. d: reversed.
        let a = fixture.address(1).await?;
        let b = fixture.address(2).await?;
        let c = fixture.address(3).await?;
        let d = fixture.address(4).await?;
        fixture.credited(&a, 1, 100).await?;
        fixture.flushed(&a, 30).await?;
        fixture.credited(&b, 2, 50).await?;
        fixture
            .deposit(&b, 3, 20, DepositState::Credited, None, false)
            .await?;
        fixture.credited(&c, 4, 10).await?;
        fixture
            .deposit(
                &c,
                5,
                5,
                DepositState::Rejected,
                Some(RejectReason::Sanctioned),
                true,
            )
            .await?;
        fixture
            .deposit(&d, 6, 40, DepositState::Reversed, None, true)
            .await?;

        let balance = fixture.get("/v1/balance").await?.ok()?;
        ensure!(
            balance
                == json!({
                    "object": "balance", "livemode": true,
                    "unswept": [{
                        "chain_id": 1, "token": token, "asset": "pha",
                        "amount_atomic": "155", "final_amount_atomic": "135",
                    }],
                }),
            "{balance}"
        );
        let test_mode = fixture
            .api()
            .merchant(&fixture.test_key)
            .get("/v1/balance")
            .await?
            .ok()?;
        ensure!(test_mode["unswept"] == json!([]));

        // The sweep is the finalized Flushed event, and it marks the deposit before it swept.
        let sweeps = fixture.get("/v1/sweeps").await?.ok()?;
        let sweep = &sweeps["data"][0];
        ensure!(
            sweeps["data"].as_array().map(Vec::len) == Some(1),
            "{sweeps}"
        );
        ensure!(sweep["object"] == "sweep" && sweep["amount_atomic"] == "30");
        ensure!(sweep["id"].as_str().is_some_and(|id| id.starts_with("sw_")));
        ensure!(sweep["forwarder"] == format!("fwd_{}", a.id.simple()));
        ensure!(sweep["address"] == format!("{:#x}", a.address));
        ensure!(sweep["token"] == token && sweep["asset"] == "pha");
        ensure!(sweep["treasury"] == format!("{:#x}", seed::FIXTURE_TREASURY));
        for (path, count) in [
            (format!("/v1/sweeps?forwarder=fwd_{}", b.id.simple()), 0),
            ("/v1/sweeps?chain_id=10".to_owned(), 0),
            (format!("/v1/sweeps?token={token}"), 1),
        ] {
            let page = fixture.get(&path).await?.ok()?;
            ensure!(
                page["data"].as_array().map(Vec::len) == Some(count),
                "{path}"
            );
        }
        let deposits = fixture.get("/v1/deposits").await?.ok()?;
        for deposit in deposits["data"].as_array().context("data")? {
            let swept = deposit["address"] == format!("{:#x}", a.address);
            ensure!(deposit["swept"] == swept, "{deposit}");
        }

        // Sweepable forwarders: final unswept, never sanctioned, only to a clear treasury.
        let sweepable = format!("/v1/forwarders?sweepable={token}");
        let page = fixture.get(&sweepable).await?.ok()?;
        let mut listed: Vec<&str> = page["data"]
            .as_array()
            .context("data")?
            .iter()
            .filter_map(|forwarder| forwarder["id"].as_str())
            .collect();
        listed.sort_unstable();
        let mut expected = vec![
            format!("fwd_{}", a.id.simple()),
            format!("fwd_{}", b.id.simple()),
        ];
        expected.sort();
        ensure!(listed == expected, "{page}");
        let sanctioned = fixture
            .screened(DestinationScreening::Sanctioned)
            .merchant(&fixture.live_key)
            .get(&sweepable)
            .await?
            .ok()?;
        ensure!(sanctioned["data"] == json!([]));
        let _ = fixture
            .screened(DestinationScreening::Unavailable)
            .merchant(&fixture.live_key)
            .get(&sweepable)
            .await?
            .expect(StatusCode::SERVICE_UNAVAILABLE)?
            .body;
        fixture
            .get("/v1/forwarders?sweepable=nope")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        Ok(())
    })
    .await
}

/// A flush moves a forwarder's whole balance, so one holding a deposit not screened yet is not
/// sweepable, whatever else it holds and whether or not that deposit is final.
#[tokio::test]
async fn a_forwarder_holding_an_unscreened_deposit_is_not_sweepable() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool).await?;
        let clear = fixture.address(1).await?;
        fixture.credited(&clear, 1, 100).await?;
        let arriving = fixture.address(2).await?;
        fixture.credited(&arriving, 2, 100).await?;
        fixture
            .deposit(&arriving, 3, 5, DepositState::Detected, None, false)
            .await?;
        let held = fixture.address(3).await?;
        fixture
            .deposit(&held, 4, 100, DepositState::Confirmed, None, true)
            .await?;

        let token = format!("{:#x}", fixture.route.asset.contract);
        let page = fixture
            .get(&format!("/v1/forwarders?sweepable={token}"))
            .await?
            .ok()?;
        let listed: Vec<&Value> = page["data"]
            .as_array()
            .context("data")?
            .iter()
            .map(|forwarder| &forwarder["id"])
            .collect();
        ensure!(
            listed == [&json!(format!("fwd_{}", clear.id.simple()))],
            "{page}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn ignored_amounts_preserve_balances_and_sweep_selection_after_a_full_flush() -> Result<()> {
    for later_routed in [false, true] {
        with_database(async |database| {
            let pool = &database.app_pool;
            let mut fixture = Fixture::new(pool).await?;
            let address = fixture.address(1).await?;
            let token = if later_routed {
                Address::repeat_byte(0x82)
            } else {
                fixture.route.asset.contract
            };
            let token_text = format!("{token:#x}");
            sqlx::query(
                "INSERT INTO ignored_transfer_totals (id,chain_id,address_id,token,\
                block_number,block_hash,amount_atomic,event_count,evidence_hash,observed_day) \
                VALUES ($1,1,$2,$3,9,$4,30,30,'fixture',CURRENT_DATE)",
            )
            .bind(Uuid::new_v4())
            .bind(address.id)
            .bind(&token_text)
            .bind(format!("{:#x}", B256::repeat_byte(0x91)))
            .execute(pool)
            .await?;
            // Ignored-only balances must exist even without any merchant deposit row.
            let balance = fixture.get("/v1/balance").await?.ok()?;
            ensure!(
                balance["unswept"][0]["amount_atomic"] == "30"
                    && balance["unswept"][0]["final_amount_atomic"] == "30",
                "{balance}"
            );
            // Keep both reads at the same signing timestamp regardless of machine speed.
            let report_created = Utc::now().timestamp();
            let report = fixture.report(report_created).await?;
            let initial_key = if later_routed {
                format!("unrouted:1:{token_text}")
            } else {
                fixture.route.route.clone()
            };
            let initial = report["routes"]
                .as_array()
                .context("routes")?
                .iter()
                .find(|r| r["route"] == initial_key)
                .context("initial ignored report")?;
            ensure!(initial["unflushed_balance_atomic"] == "30", "{report}");
            if later_routed {
                fixture.route.asset.contract = token;
                fixture.route.route = "later-token".into();
            }
            fixture.credited(&address, 1, 100).await?;
            fixture.flushed(&address, 130).await?;
            let empty = fixture.get("/v1/balance").await?.ok()?;
            ensure!(
                empty["unswept"] == json!([]),
                "full flush left a balance: {empty}"
            );
            fixture.credited(&address, 2, 10).await?;
            sql::execute_for(
                pool,
                "UPDATE deposits SET block_number=12 WHERE tx_hash=$1",
                format!("{:#x}", B256::repeat_byte(0xd2)),
            )
            .await?;
            let balance = fixture.get("/v1/balance").await?.ok()?;
            ensure!(
                balance["unswept"][0]["amount_atomic"] == "10"
                    && balance["unswept"][0]["final_amount_atomic"] == "10",
                "{balance}"
            );
            let page = fixture
                .get(&format!("/v1/forwarders?sweepable={token_text}"))
                .await?
                .ok()?;
            ensure!(
                page["data"].as_array().map(Vec::len) == Some(1),
                "new final payment disappeared from sweep selection: {page}"
            );
            ensure!(page["data"][0]["id"] == format!("fwd_{}", address.id.simple()));
            let test_mode = fixture
                .api()
                .merchant(&fixture.test_key)
                .get("/v1/balance")
                .await?
                .ok()?;
            ensure!(
                test_mode["unswept"] == json!([]),
                "ignored funds leaked across mode"
            );
            let report = fixture.report(report_created).await?;
            let route = report["routes"]
                .as_array()
                .context("routes")?
                .iter()
                .find(|r| r["route"] == fixture.route.route)
                .context("routed balance report")?;
            ensure!(route["unflushed_balance_atomic"] == "10", "{report}");
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// An address funded before it was issued holds that amount too, and a sweep moves it with the
/// deposits: opening 100, deposit 10, sweep 110, deposit 20 leaves 20.
#[tokio::test]
async fn an_opening_balance_counts_until_it_is_swept() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let address = fixture.address(1).await?;
        let token = format!("{:#x}", fixture.route.asset.contract);
        // A sweep before the address was issued is already part of its opening.
        fixture.flushed(&address, 7).await?;
        for statement in [
            "UPDATE flushed SET block_number = 5 WHERE address_id = $1",
            "UPDATE addresses SET created_block = 6 WHERE id = $1",
        ] {
            sqlx::query(statement)
                .bind(address.id)
                .execute(&database.owner_pool)
                .await?;
        }
        // Without a recorded opening, what is recorded still shows.
        fixture.credited(&address, 1, 10).await?;
        ensure!(fixture.held().await? == json!(["10", "10"]));
        sqlx::query(
            "INSERT INTO custody_opening_balances \
                 (address_id, token, start_block, block_hash, amount_atomic) \
             SELECT id, $2, created_block, $3, 100 FROM addresses WHERE id = $1",
        )
        .bind(address.id)
        .bind(&token)
        .bind(format!("{:#x}", B256::repeat_byte(0x91)))
        .execute(pool)
        .await?;
        ensure!(fixture.held().await? == json!(["110", "110"]));
        fixture.flushed(&address, 110).await?;
        ensure!(fixture.held().await? == Value::Null);
        fixture.credited(&address, 2, 20).await?;
        ensure!(fixture.held().await? == json!(["20", "20"]));
        let page = fixture
            .get(&format!("/v1/forwarders?sweepable={token}"))
            .await?
            .ok()?;
        ensure!(
            page["data"][0]["address"] == format!("{:#x}", address.address),
            "{page}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_forwarder_export_names_every_derivation_and_pages() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let mut issued = Vec::new();
        for number in 1..=3 {
            issued.push(fixture.address(number).await?);
        }
        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let path = match &cursor {
                Some(id) => format!("/v1/forwarders?limit=2&starting_after={id}"),
                None => "/v1/forwarders?limit=2".to_owned(),
            };
            let page = fixture.get(&path).await?.ok()?;
            let data = page["data"].as_array().context("data")?;
            seen.extend(data.iter().cloned());
            cursor = data
                .last()
                .and_then(|last| last["id"].as_str())
                .map(str::to_owned);
            if page["has_more"] != true {
                break;
            }
        }
        ensure!(seen.len() == 3, "{seen:?}");
        let factory = format!("{:#x}", fixture.route.chain.contracts.forwarder_factory);
        for forwarder in &seen {
            let matching = issued
                .iter()
                .find(|issued| forwarder["id"] == format!("fwd_{}", issued.id.simple()))
                .context("an issued forwarder")?;
            ensure!(
                *forwarder
                    == json!({
                        "id": forwarder["id"], "object": "forwarder", "livemode": true,
                        "chain_id": 1, "address": format!("{:#x}", matching.address),
                        "factory": factory, "salt": format!("{:#x}", matching.salt),
                        "treasury": format!("{:#x}", seed::FIXTURE_TREASURY),
                        "quote": forwarder["quote"], "deposit_address": null,
                        "superseded_at": null,
                    }),
                "{forwarder}"
            );
            ensure!(
                forwarder["quote"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("qt_"))
            );
        }
        // Pages do not overlap, and a page before a cursor comes back in order.
        let mut ids: Vec<&str> = seen.iter().filter_map(|a| a["id"].as_str()).collect();
        let last = ids.last().copied().context("last")?.to_owned();
        ids.dedup();
        ensure!(ids.len() == 3);
        let before = fixture
            .get(&format!("/v1/forwarders?ending_before={last}"))
            .await?
            .ok()?;
        let before: Vec<&str> = before["data"]
            .as_array()
            .context("data")?
            .iter()
            .filter_map(|a| a["id"].as_str())
            .collect();
        ensure!(before == ids[..2], "{before:?}");
        let test_mode = fixture
            .api()
            .merchant(&fixture.test_key)
            .get("/v1/forwarders")
            .await?
            .ok()?;
        ensure!(test_mode["data"] == json!([]));
        fixture
            .get("/v1/forwarders?limit=0")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_operator_reads_a_deposit_as_its_account_does_with_admin_internals() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let a = fixture.address(1).await?;
        fixture
            .deposit(&a, 1, 100, DepositState::Detected, None, false)
            .await?;
        let deposits = fixture.get("/v1/deposits").await?.ok()?;
        let merchant = deposits["data"][0].clone();
        ensure!(merchant["status"] == "pending" && merchant.get("admin").is_none());
        let id = merchant["id"].as_str().context("id")?;
        let mut operator = fixture
            .api()
            .admin_get(&format!("/v1/admin/deposits/{id}"))
            .await?
            .ok()?;
        let admin = operator
            .as_object_mut()
            .and_then(|object| object.remove("admin"))
            .context("admin")?;
        ensure!(operator == merchant, "{operator} != {merchant}");
        ensure!(admin["state"] == "detected" && admin["route"] == fixture.route.route);
        ensure!(
            admin["account"]
                .as_str()
                .is_some_and(|id| id.starts_with("acct_"))
        );
        ensure!(admin["transitions"] == json!([]) && admin["events"] == json!([]));
        Ok(())
    })
    .await
}

struct Fixture {
    pool: sqlx::PgPool,
    route: RouteFile,
    customer: Uuid,
    live_key: String,
    test_key: String,
}

struct Issued {
    id: Uuid,
    address: Address,
    salt: B256,
}

impl Fixture {
    async fn new(pool: &sqlx::PgPool) -> Result<Self> {
        let (account, customer) =
            seed::create_account_and_customer(pool, &NewAccount::named("merchant"), "team-42")
                .await?;
        seed::set_treasury(pool, account.id, true, 1, seed::FIXTURE_TREASURY).await?;
        Ok(Self {
            pool: pool.clone(),
            route: routes::pha(),
            customer: customer.id,
            live_key: seed::create_api_key(pool, account.id, true).await?,
            test_key: seed::create_api_key(pool, account.id, false).await?,
        })
    }

    async fn address(&self, number: u8) -> Result<Issued> {
        let issued = Issued {
            id: Uuid::new_v4(),
            address: Address::repeat_byte(0x40 + number),
            salt: B256::repeat_byte(number),
        };
        seed::insert_address(
            &self.pool,
            &NewAddress {
                id: issued.id,
                salt: issued.salt,
                address: issued.address,
                route: self.route.route.clone(),
                ..NewAddress::of(self.customer, 0)
            },
        )
        .await?;
        Ok(issued)
    }

    /// A credited and final deposit.
    async fn credited(&self, address: &Issued, number: u8, amount: u64) -> Result<()> {
        self.deposit(address, number, amount, DepositState::Credited, None, true)
            .await
    }

    async fn deposit(
        &self,
        address: &Issued,
        number: u8,
        amount: u64,
        state: DepositState,
        reason: Option<RejectReason>,
        is_final: bool,
    ) -> Result<()> {
        seed::insert_deposit(
            &self.pool,
            &NewDeposit {
                block_number: 10,
                block_hash: B256::repeat_byte(0xbb),
                route: Some(self.route.route.clone()),
                asset_contract: self.route.asset.contract,
                amount_atomic: atomic(amount),
                state,
                reason,
                tx_nonce: u64::from(number),
                is_final,
                ..seed::new_deposit(address.id, 0xd0 + number)
            },
        )
        .await?;
        Ok(())
    }

    async fn flushed(&self, address: &Issued, amount: u64) -> Result<()> {
        sqlx::query(
            "INSERT INTO flushed (chain_id, tx_hash, log_index, address_id, token, treasury, \
             amount_atomic, block_number, block_hash) \
             VALUES (1, $1, 0, $2, $3, $4, $5::numeric, 11, $6)",
        )
        .bind(format!(
            "{:#x}",
            B256::left_padding_from(&amount.to_be_bytes())
        ))
        .bind(address.id)
        .bind(format!("{:#x}", self.route.asset.contract))
        .bind(format!("{:#x}", seed::FIXTURE_TREASURY))
        .bind(amount.to_string())
        .bind(format!("{:#x}", B256::repeat_byte(0xbc)))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The API, whose sanctions screening clears every address.
    fn api(&self) -> Api {
        self.screened(DestinationScreening::Clear)
    }

    fn screened(&self, answer: DestinationScreening) -> Api {
        Api::new(AppState {
            screening: Arc::new(Screening(answer)),
            ..api::state(&self.pool, api::route_set(vec![self.route.clone()]))
        })
    }

    /// Reads `path` with the live key.
    async fn get(&self, path: &str) -> Result<Answer> {
        self.api().merchant(&self.live_key).get(path).await
    }

    /// `[amount, final amount]` of the balance's first entry; null without one.
    async fn held(&self) -> Result<Value> {
        let balance = self.get("/v1/balance").await?.ok()?;
        let held = &balance["unswept"][0];
        Ok(match held {
            Value::Null => Value::Null,
            held => json!([held["amount_atomic"], held["final_amount_atomic"]]),
        })
    }

    async fn report(&self, created: i64) -> Result<Value> {
        let mut options = SignatureOptions::default();
        options
            .parameters
            .push(SignatureParameter::Nonce(Uuid::new_v4().to_string()));
        self.api()
            .send(signed_request_with_options(
                Method::GET,
                "/v1/admin/reports/daily",
                Vec::new(),
                ADMIN_KID,
                &api::admin_key(),
                created,
                &options,
            ))
            .await?
            .ok()
    }
}
