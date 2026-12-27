//! Deposit addresses on PostgreSQL (docs/design/multi-tenant.md "Deposit addresses"): one
//! address per customer and mode for every supported token on every supported chain; creation is
//! idempotent; rotation retires and issues on every chain; a chain whose treasury differs has its
//! own address; the address is the one the merchant recomputes; caps, the rotation limit, and
//! tenancy hold; a deposit to one names it.

use crate::support::api::{self, Answer, Api, Merchant};
use crate::support::atomic;
use crate::support::routes;
use crate::support::sql;

use alloy_primitives::{Address, B256};
use anyhow::{Context, Result, ensure};
use axum::http::{Method, StatusCode};
use chrono::Utc;
use serde_json::{Value, json};
use topup::db::{self, NewDeposit};
use topup::deposit_addresses::MAX_ROTATIONS_PER_HOUR;
use topup::payment_config::{AssetChoice, ChainChoice, Document};
use topup_core::address::{deposit_address_salt, forwarder_address};
use topup_core::deposit::{DepositState, RejectReason};
use topup_core::identity::deposit_id;
use topup_core::route::{Confirmations, RouteFile};
use uuid::Uuid;

use crate::support::seed::{self, NewAccount};
use crate::support::with_database;

const TEST_CHAIN: u64 = 11_155_111;
/// A second live chain (OP Mainnet) beside Ethereum's chain 1.
const OTHER_CHAIN: u64 = 10;
const USDC: &str = "0x00000000000000000000000000000000000000c1";

#[tokio::test]
async fn one_address_for_every_asset_and_chain_is_idempotent_per_customer_and_mode() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        sql::execute(
            pool,
            "UPDATE chain_checkpoints SET block_number=100 WHERE chain_id IN (1,10)",
        )
        .await?;
        let first = create(&fixture.live, "team-42").await?;
        let boundaries: Vec<(i64, Option<i64>, bool, Option<i64>)> = sqlx::query_as(
            "SELECT created_block,dual_covered_through,backfilled,backfilled_through FROM \
                    addresses ORDER BY chain_id",
        )
        .fetch_all(pool)
        .await?;
        ensure!(
            boundaries
                == [
                    (101, Some(100), true, Some(100)),
                    (101, Some(100), true, Some(100))
                ],
            "{boundaries:?}"
        );
        ensure!(
            sql::count(pool, "SELECT count(*) FROM custody_opening_balances").await? == 0,
            "quote path must not perform synchronous opening reads"
        );
        ensure!(first["object"] == "deposit_address" && first["status"] == "active");
        ensure!(first["livemode"] == true && first["client_reference_id"] == "team-42");
        ensure!(first["version"] == 1 && first["retired_at"].is_null());
        let id = first["id"].as_str().context("id")?;
        ensure!(id.starts_with("da_") && id.len() == 35);
        // The same address on both live chains, whose treasury is the same.
        let address = first["address"].as_str().context("shared address")?;
        ensure!(chain_ids(&first) == vec![1, OTHER_CHAIN], "{first}");
        for network in networks(&first)? {
            ensure!(network["address"] == address);
            ensure!(network["treasury"] == format!("{:#x}", seed::FIXTURE_TREASURY));
        }
        // Chain 1 takes both of its tokens, each with an EIP-681 URI without an amount.
        let ethereum = &networks(&first)?[0];
        let assets = ethereum["assets"].as_array().context("assets")?;
        ensure!(assets.len() == 2, "{ethereum}");
        let pha = assets
            .iter()
            .find(|asset| asset["asset"] == "pha")
            .context("pha")?;
        ensure!(pha["contract"] == format!("{:#x}", fixture.live_route.asset.contract));
        ensure!(pha["decimals"] == 18);
        ensure!(
            pha["payment_uri"]
                == format!(
                    "ethereum:{:#x}@1/transfer?address={address}",
                    fixture.live_route.asset.contract
                )
        );
        let usdc = assets
            .iter()
            .find(|asset| asset["asset"] == "usdc")
            .context("usdc")?;
        ensure!(usdc["payment_uri"] == format!("ethereum:{USDC}@1/transfer?address={address}"));
        ensure!(networks(&first)?[1]["assets"].as_array().map(Vec::len) == Some(1));

        // The same request returns the same address, without an idempotency key.
        let again = create(&fixture.live, "team-42").await?;
        ensure!(again == first, "{again} != {first}");
        // Another customer, and the same customer in test mode, get their own.
        let other = create(&fixture.live, "team-43").await?;
        ensure!(other["address"] != first["address"]);
        let test = create(&fixture.test, "team-42").await?;
        ensure!(test["livemode"] == false && test["address"] != first["address"]);
        // Test mode lists only the test chain.
        ensure!(chain_ids(&test) == vec![TEST_CHAIN], "{test}");
        // The request names no chain or asset.
        fixture
            .live
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-42", "chain_id": 1, "asset": "pha"}),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        let body = fixture
            .live
            .post("/v1/deposit_addresses", &json!({"client_reference_id": ""}))
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(body["error"]["param"] == "client_reference_id");

        let count = sql::count(pool, "SELECT count(*) FROM deposit_addresses").await?;
        ensure!(count == 3);
        // One forwarder row per address and chain, in that chain's issued-address set.
        let owners: i64 = sql::value(
            pool,
            "SELECT count(*) FROM addresses \
                 WHERE deposit_address_id IS NOT NULL AND quote_id IS NULL",
        )
        .await?;
        ensure!(owners == 5);
        for chain_id in [1, OTHER_CHAIN] {
            let watched = db::list_scan_addresses(pool, chain_id).await?;
            ensure!(
                watched
                    .iter()
                    .any(|watched| format!("{:#x}", watched.address) == address)
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn the_address_is_the_one_the_merchant_recomputes() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool).await?;
        let created = create(&fixture.live, "客户 42").await?;
        let rotated = rotate(&fixture.live, &created).await?;
        for (object, version) in [(&created, 1), (&rotated, 2)] {
            ensure!(object["version"] == version);
            let salt = deposit_address_salt(&fixture.account.public_id, true, "客户 42", version);
            ensure!(object["salt"] == format!("{salt:#x}"));
            let contracts = &fixture.live_route.chain.contracts;
            let address = forwarder_address(
                contracts.forwarder_factory,
                contracts.implementation,
                seed::FIXTURE_TREASURY,
                salt,
            );
            ensure!(object["address"] == format!("{address:#x}"));
            for network in networks(object)? {
                ensure!(network["address"] == format!("{address:#x}"));
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn rotate_retires_the_address_and_issues_the_next_version_on_every_chain() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let first = create(&fixture.live, "team-42").await?;
        let first_id = first["id"].as_str().context("id")?;
        let second = rotate(&fixture.live, &first).await?;
        ensure!(second["status"] == "active" && second["version"] == 2);
        ensure!(second["id"] != first["id"] && second["address"] != first["address"]);
        ensure!(chain_ids(&second) == chain_ids(&first));
        for (old, new) in networks(&first)?.iter().zip(networks(&second)?) {
            ensure!(old["address"] != new["address"]);
        }

        let retired = fixture
            .live
            .get(&format!("/v1/deposit_addresses/{first_id}"))
            .await?
            .ok()?;
        ensure!(retired["status"] == "retired" && retired["retired_at"].is_i64());
        ensure!(retired["networks"] == first["networks"]);
        // Retired addresses stay in every chain's issued-address set, which the scanner reads.
        for chain_id in [1, OTHER_CHAIN] {
            let watched = db::list_scan_addresses(pool, chain_id).await?;
            for object in [&first, &second] {
                ensure!(watched.iter().any(|watched| {
                    Some(format!("{:#x}", watched.address).as_str()) == object["address"].as_str()
                }));
            }
        }
        // Creation now returns the new address.
        ensure!(create(&fixture.live, "team-42").await? == second);
        // A retired address cannot be rotated again.
        fixture
            .live
            .post(
                &format!("/v1/deposit_addresses/{first_id}/rotate"),
                &Value::Null,
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "deposit_address_retired")?;
        let audited: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM audit WHERE action = 'deposit_address.rotate' \
                 AND subject = $1",
            format!("deposit_address:{first_id}"),
        )
        .await?;
        ensure!(audited == 1);

        // Lists filter by customer and status, newest first.
        create(&fixture.live, "team-43").await?;
        let list = fixture
            .live
            .get("/v1/deposit_addresses?client_reference_id=team-42")
            .await?
            .ok()?;
        ensure!(list["object"] == "list" && list["has_more"] == false);
        let data = list["data"].as_array().context("data")?;
        ensure!(data.len() == 2 && data[0]["id"] == second["id"], "{list}");
        ensure!(data[1]["networks"] == first["networks"], "{list}");
        let list = fixture
            .live
            .get("/v1/deposit_addresses?status=active&limit=1")
            .await?
            .ok()?;
        ensure!(list["has_more"] == true && list["data"][0]["client_reference_id"] == "team-43");
        let after = list["data"][0]["id"].as_str().context("id")?;
        let list = fixture
            .live
            .get(&format!(
                "/v1/deposit_addresses?status=active&starting_after={after}"
            ))
            .await?
            .ok()?;
        ensure!(list["has_more"] == false && list["data"][0]["id"] == second["id"]);
        fixture
            .live
            .get("/v1/deposit_addresses?status=open")
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn other_accounts_and_modes_see_no_deposit_address() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let created = create(&fixture.live, "team-42").await?;
        let id = created["id"].as_str().context("id")?;
        let (_, stranger_key) =
            seed::merchant(pool, &NewAccount::named("stranger"), &fixture.live_route).await?;
        let stranger = fixture.api.merchant(&stranger_key);
        for merchant in [&stranger, &fixture.test] {
            for (method, path) in [
                (Method::GET, format!("/v1/deposit_addresses/{id}")),
                (Method::POST, format!("/v1/deposit_addresses/{id}/rotate")),
            ] {
                merchant
                    .call(method, &path, &Value::Null)
                    .await?
                    .expect(StatusCode::NOT_FOUND)?;
            }
            let list = merchant.get("/v1/deposit_addresses").await?.ok()?;
            ensure!(list["data"] == json!([]), "{list}");
            merchant
                .get(&format!("/v1/deposit_addresses?starting_after={id}"))
                .await?
                .expect(StatusCode::BAD_REQUEST)?;
        }
        // The same client_reference_id at another account is another customer.
        let theirs = create(&stranger, "team-42").await?;
        ensure!(theirs["address"] != created["address"]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn caps_rotation_limit_and_pauses_bound_issuance() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        sql::execute_for(
            pool,
            "INSERT INTO account_limits (account_id, livemode, max_open_quotes, \
                 max_open_minor_account, max_open_minor_customer, max_active_deposit_addresses) \
                 VALUES ($1, true, 1000, 0, 0, 2)",
            fixture.account.id,
        )
        .await?;
        let first = create(&fixture.live, "team-1").await?;
        create(&fixture.live, "team-2").await?;
        fixture
            .live
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-3"}),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "deposit_address_cap_exceeded")?;
        // At the cap, existing addresses are still returned and rotated: rotation keeps the
        // count of active addresses.
        ensure!(create(&fixture.live, "team-1").await? == first);
        // Test mode has its own default cap.
        create(&fixture.test, "team-3").await?;

        let mut current = first;
        for _ in 0..MAX_ROTATIONS_PER_HOUR {
            current = rotate(&fixture.live, &current).await?;
        }
        let id = current["id"].as_str().context("id")?;
        fixture
            .live
            .post(&format!("/v1/deposit_addresses/{id}/rotate"), &Value::Null)
            .await?
            .refused(StatusCode::TOO_MANY_REQUESTS, "customer_rate_limit")?;
        // Another customer's rotations are not limited by this one's.
        let second = create(&fixture.live, "team-2").await?;
        rotate(&fixture.live, &second).await?;

        // A `quotes` pause stops new addresses; reads keep working.
        seed::set_account_paused_scopes(pool, fixture.account.id, &["quotes".to_owned()]).await?;
        fixture
            .live
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-1"}),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "paused")?;
        fixture
            .live
            .get(&format!("/v1/deposit_addresses/{id}"))
            .await?
            .ok()?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_frozen_chain_gets_no_new_network() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let existing = create(&fixture.live, "team-1").await?;
        freeze(pool, OTHER_CHAIN).await?;
        // An existing address keeps its network on the frozen chain.
        ensure!(create(&fixture.live, "team-1").await? == existing);
        // A new one, or a rotation, is issued on the other chains only.
        let new = create(&fixture.live, "team-2").await?;
        ensure!(chain_ids(&new) == vec![1], "{new}");
        let rotated = rotate(&fixture.live, &existing).await?;
        ensure!(chain_ids(&rotated) == vec![1], "{rotated}");
        // With every chain frozen, nothing new is issued.
        freeze(pool, 1).await?;
        fixture
            .live
            .post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-3"}),
            )
            .await?
            .refused(StatusCode::BAD_REQUEST, "chain_frozen")?;
        ensure!(create(&fixture.live, "team-2").await? == new);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn metadata_is_set_merged_carried_by_rotation_and_scoped() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let create_with = |metadata: Value| {
            fixture.live.post(
                "/v1/deposit_addresses",
                &json!({"client_reference_id": "team-42", "metadata": metadata}),
            )
        };
        let first = create_with(json!({"team": "42", "plan": "pro"}))
            .await?
            .ok()?;
        ensure!(first["metadata"] == json!({"team": "42", "plan": "pro"}));
        // Creation returns the active address with the request's metadata merged in.
        let again = create_with(json!({"plan": "", "region": "eu"}))
            .await?
            .ok()?;
        ensure!(again["id"] == first["id"]);
        ensure!(
            again["metadata"] == json!({"team": "42", "region": "eu"}),
            "{again}"
        );
        let body = create_with(json!({"bad[key]": "x"}))
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(body["error"]["param"] == "metadata[bad[key]]");

        let id = first["id"].as_str().context("id")?;
        let updated = fixture
            .live
            .post(
                &format!("/v1/deposit_addresses/{id}"),
                &json!({"metadata": {"region": "", "tier": "1"}}),
            )
            .await?
            .ok()?;
        ensure!(updated["metadata"] == json!({"team": "42", "tier": "1"}));
        // Rotation carries the metadata to the next version.
        let rotated = rotate(&fixture.live, &updated).await?;
        ensure!(rotated["metadata"] == updated["metadata"]);
        // A retired address is still updatable; `""` unsets every key.
        let cleared = fixture
            .live
            .post(
                &format!("/v1/deposit_addresses/{id}"),
                &json!({"metadata": ""}),
            )
            .await?
            .ok()?;
        ensure!(cleared["metadata"] == json!({}), "{cleared}");
        ensure!(cleared["status"] == "retired");
        // Another mode or account cannot update it.
        fixture
            .test
            .post(
                &format!("/v1/deposit_addresses/{id}"),
                &json!({"metadata": {"x": "y"}}),
            )
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_changed_treasury_on_one_chain_changes_only_that_chains_address() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let old = create(&fixture.live, "team-42").await?;
        let shared = old["address"]
            .as_str()
            .context("shared address")?
            .to_owned();
        // A treasury change that applied without replacing the networks (as if its
        // replacement had been missed) is repaired by the next creation.
        let new_treasury = Address::repeat_byte(0x7e);
        seed::set_treasury(pool, fixture.account.id, true, OTHER_CHAIN, new_treasury).await?;
        let new = create(&fixture.live, "team-42").await?;
        // The same deposit address and version; only chain 10's network changed.
        ensure!(new["id"] == old["id"] && new["version"] == 1);
        ensure!(new["address"].is_null(), "{new}");
        let [ethereum, optimism] = networks(&new)? else {
            anyhow::bail!("two networks: {new}");
        };
        ensure!(ethereum["address"] == shared.as_str());
        ensure!(optimism["address"] != shared.as_str());
        ensure!(optimism["treasury"] == format!("{new_treasury:#x}"));
        let salt = deposit_address_salt(&fixture.account.public_id, true, "team-42", 1);
        let contracts = &fixture.other_route.chain.contracts;
        let expected = forwarder_address(
            contracts.forwarder_factory,
            contracts.implementation,
            new_treasury,
            salt,
        );
        ensure!(optimism["address"] == format!("{expected:#x}"));
        // The old chain-10 forwarder is superseded, still watched, and still pays the old
        // treasury.
        let superseded: (String, bool) = sqlx::query_as(
            "SELECT treasury, superseded_at IS NOT NULL FROM addresses \
                 WHERE chain_id = $1 AND address = $2",
        )
        .bind(i64::try_from(OTHER_CHAIN)?)
        .bind(&shared)
        .fetch_one(pool)
        .await?;
        ensure!(superseded == (format!("{:#x}", seed::FIXTURE_TREASURY), true));
        let watched = db::list_scan_addresses(pool, OTHER_CHAIN).await?;
        ensure!(watched.len() == 2, "{watched:?}");
        // Changing the treasury back makes the first forwarder current again.
        seed::set_treasury(
            pool,
            fixture.account.id,
            true,
            OTHER_CHAIN,
            seed::FIXTURE_TREASURY,
        )
        .await?;
        let back = create(&fixture.live, "team-42").await?;
        ensure!(back == old, "{back} != {old}");
        Ok(())
    })
    .await
}

/// The public view states each network's typical credit time at the confirmation its payments
/// wait for, as `GET /v1/config` does: two blocks on Ethereum and three 2-second blocks on Base,
/// then finality on Base alone once the account's policy requires it there.
#[tokio::test]
async fn the_public_view_states_each_networks_credit_time() -> Result<()> {
    with_database(async |database| {
        const BASE: u64 = 8_453;
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        seed::set_treasury(pool, fixture.account.id, true, BASE, seed::FIXTURE_TREASURY).await?;
        let mut ethereum = fixture.live_route.clone();
        ethereum.chain.confirmations = Confirmations::Depth(2);
        let mut base = fixture.other_route.clone();
        base.route = "phala-cloud-base-pha-usd".to_owned();
        base.chain.chain_id = BASE;
        base.pricing.sequencer_uptime = Some(topup_core::price::Sequencer {
            feed: "BASE_SEQUENCER_UPTIME".into(),
            grace_s: 3600,
        });
        base.chain.confirmations = topup_core::route::default_confirmations(BASE);
        let served = serve(pool, vec![ethereum, base, fixture.test_route.clone()]);
        let fixture = Fixture {
            live: served.merchant(&fixture.live.key),
            api: served,
            ..fixture
        };
        let (object, secret) = create_with_secret(&fixture.live, "team-42").await?;
        let id = object["id"].as_str().context("id")?;
        let credit_times = || async {
            let view = client_read(&fixture.api, id, &secret).await?.ok()?;
            networks(&view)?
                .iter()
                .map(|network| {
                    Ok((
                        network["chain_id"].as_u64().context("chain_id")?,
                        network["typical_credit_seconds"]
                            .as_u64()
                            .context("typical_credit_seconds")?,
                    ))
                })
                .collect::<Result<Vec<_>>>()
        };
        ensure!(credit_times().await? == vec![(1, 30), (BASE, 7)]);

        fixture
            .live
            .post(
                "/v1/payment_settings",
                &json!({"chains": [
                    {"chain_id": 1, "assets": [{"asset": "pha"}]},
                    {"chain_id": BASE, "confirmations": "finalized", "assets": [{"asset": "pha"}]},
                ]}),
            )
            .await?
            .ok()?;
        ensure!(credit_times().await? == vec![(1, 30), (BASE, 900)]);
        // The merchant's view, which has `GET /v1/config`, does not repeat it.
        let merchant = fixture
            .live
            .get(&format!("/v1/deposit_addresses/{id}"))
            .await?
            .ok()?;
        ensure!(
            networks(&merchant)?
                .iter()
                .all(|network| network.get("typical_credit_seconds").is_none())
        );
        Ok(())
    })
    .await
}

/// Both views expose the same account-resolved bounds as screening, not the route defaults,
/// and a settings change is reflected on the next read without reissuing the address.
#[tokio::test]
async fn deposit_address_views_state_current_per_transfer_bounds() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool).await?;
        let (object, secret) = create_with_secret(&fixture.live, "limits").await?;
        let id = object["id"].as_str().context("id")?;
        for network in networks(&object)? {
            for asset in network["assets"].as_array().context("assets")? {
                ensure!(asset["min_amount"] == 100);
                ensure!(asset["min_deposit_atomic"] == "20000000000000000000");
                ensure!(asset["max_deposit_atomic"] == "200000000000000000000000");
            }
        }
        let before = client_read(&fixture.api, id, &secret).await?.ok()?;
        ensure!(before["networks"][0]["assets"] == object["networks"][0]["assets"]);
        fixture
            .live
            .post(
                "/v1/payment_settings",
                &json!({
                    "chains": [
                        {
                            "chain_id": 1,
                            "assets": [
                                {
                                    "asset": "pha",
                                    "min_amount": 500,
                                    "min_deposit_atomic": "25000000000000000000",
                                    "max_deposit_atomic": "10100000000000000000000",
                                },
                                {
                                    "asset": "usdc",
                                    "max_deposit_atomic": "100000000000000000000",
                                },
                            ],
                        },
                        {"chain_id": OTHER_CHAIN, "assets": [{"asset": "pha"}]},
                    ],
                }),
            )
            .await?
            .ok()?;
        let merchant = fixture
            .live
            .get(&format!("/v1/deposit_addresses/{id}"))
            .await?
            .ok()?;
        let client = client_read(&fixture.api, id, &secret).await?.ok()?;
        for view in [&merchant, &client] {
            let assets = view["networks"][0]["assets"].as_array().context("assets")?;
            let pha = assets
                .iter()
                .find(|asset| asset["asset"] == "pha")
                .context("pha")?;
            ensure!(pha["min_deposit_atomic"] == "25000000000000000000");
            ensure!(pha["min_amount"] == 500);
            ensure!(pha["max_deposit_atomic"] == "10100000000000000000000");
            let usdc = assets
                .iter()
                .find(|asset| asset["asset"] == "usdc")
                .context("usdc")?;
            ensure!(usdc["min_deposit_atomic"] == "20000000000000000000");
            ensure!(usdc["min_amount"] == 100);
            ensure!(usdc["max_deposit_atomic"] == "100000000000000000000");
            // The same token on another network keeps that route's default bounds.
            ensure!(
                view["networks"][1]["assets"][0]["max_deposit_atomic"]
                    == "200000000000000000000000"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_chain_added_later_gets_the_same_address_on_the_next_creation() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let ethereum_only = serve(
            pool,
            vec![fixture.live_route.clone(), fixture.test_route.clone()],
        );
        let before = create(&ethereum_only.merchant(&fixture.live.key), "team-42").await?;
        ensure!(chain_ids(&before) == vec![1], "{before}");
        let after = create(&fixture.live, "team-42").await?;
        ensure!(after["id"] == before["id"]);
        ensure!(chain_ids(&after) == vec![1, OTHER_CHAIN], "{after}");
        ensure!(after["address"] == before["address"]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn deposits_to_active_and_retired_addresses_on_any_chain_name_the_deposit_address()
-> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let first = create(&fixture.live, "team-42").await?;
        let second = rotate(&fixture.live, &first).await?;
        for (number, object, chain_id) in [(1_u8, &first, 1), (2, &second, OTHER_CHAIN)] {
            // Each deposit starts with a copy of its address's metadata.
            let id = object["id"].as_str().context("id")?;
            let _ = fixture
                .live
                .post(
                    &format!("/v1/deposit_addresses/{id}"),
                    &json!({"metadata": {"version": number.to_string()}}),
                )
                .await?
                .ok()?;
            let da = topup::ids::parse(
                topup::ids::DEPOSIT_ADDRESS,
                object["id"].as_str().context("id")?,
            )
            .context("da id")?;
            let address_id: Uuid = sqlx::query_scalar(
                "SELECT id FROM addresses WHERE deposit_address_id = $1 AND chain_id = $2",
            )
            .bind(da)
            .bind(i64::try_from(chain_id)?)
            .fetch_one(pool)
            .await?;
            let tx_hash = B256::repeat_byte(number);
            seed::insert_deposit(
                pool,
                &NewDeposit {
                    chain_id,
                    tx_hash,
                    block_number: 10,
                    route: None,
                    route_version: None,
                    asset_contract: Address::repeat_byte(0x73),
                    amount_atomic: atomic(5),
                    state: DepositState::Rejected,
                    reason: Some(RejectReason::UnsupportedAsset),
                    is_final: false,
                    ..seed::new_deposit(address_id, 1)
                },
            )
            .await?;
            let deposit = topup::ids::format(topup::ids::DEPOSIT, deposit_id(chain_id, tx_hash, 0));
            let body = fixture
                .live
                .get(&format!("/v1/deposits/{deposit}"))
                .await?
                .ok()?;
            ensure!(body["deposit_address"] == object["id"] && body["quote"].is_null());
            ensure!(body["chain_id"] == chain_id && body["address"] == object["address"]);
            ensure!(
                body["metadata"] == json!({"version": number.to_string()}),
                "{body}"
            );
            // The copy is independent of the address afterwards.
            fixture
                .live
                .post(
                    &format!("/v1/deposit_addresses/{id}"),
                    &json!({"metadata": ""}),
                )
                .await?
                .ok()?;
            let body = fixture
                .live
                .get(&format!("/v1/deposits/{deposit}"))
                .await?
                .ok()?;
            ensure!(body["metadata"] == json!({"version": number.to_string()}));
            ensure!(body["client_reference_id"] == "team-42");
            let list = fixture
                .live
                .get(&format!(
                    "/v1/deposits?deposit_address={}",
                    object["id"].as_str().context("id")?
                ))
                .await?
                .ok()?;
            let data = list["data"].as_array().context("data")?;
            ensure!(data.len() == 1 && data[0]["id"] == deposit, "{list}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_payment_is_seen_within_a_block_and_readable_by_client_secret() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        let fixture = Fixture::new(pool).await?;
        let (object, secret) = create_with_secret(&fixture.live, "team-42").await?;
        let id = object["id"].as_str().context("id")?;
        ensure!(object["payments"] == json!([]), "{object}");
        // A second create issues another secret; both read the address.
        let (_, second) = create_with_secret(&fixture.live, "team-42").await?;
        ensure!(second != secret);
        for secret in [&secret, &second] {
            let view = client_read(&fixture.api, id, secret).await?.ok()?;
            ensure!(view["payments"] == json!([]) && view["livemode"] == true);
        }

        // The head scan sees a transfer one block deep, before the route's confirmation.
        let address_id: Uuid = sql::value_for(
            pool,
            "SELECT id FROM addresses WHERE deposit_address_id = $1 AND chain_id = 1",
            topup::ids::parse(topup::ids::DEPOSIT_ADDRESS, id).context("da_ id")?,
        )
        .await?;
        let tx_hash = B256::repeat_byte(0x5e);
        db::commit_head_scan(
            pool,
            1,
            100,
            100,
            &[db::NewPendingTransfer {
                chain_id: 1,
                tx_hash,
                receipt_log_index: 0,
                log_index: 3,
                block_number: 100,
                block_hash: B256::repeat_byte(0xb1),
                block_time: Utc::now(),
                address_id,
                asset_contract: fixture.live_route.asset.contract,
                from_address: Address::repeat_byte(0x74),
                amount_atomic: atomic(7),
            }],
        )
        .await?;
        let merchant = fixture
            .live
            .get(&format!("/v1/deposit_addresses/{id}"))
            .await?
            .ok()?;
        let deposit = topup::ids::format(topup::ids::DEPOSIT, deposit_id(1, tx_hash, 0));
        ensure!(
            merchant["payments"]
                == json!([{
                    "status": "seen", "chain_id": 1, "asset": "pha", "amount_atomic": "7",
                    "tx_hash": format!("{tx_hash:#x}"), "confirmations": 1,
                    "estimated_final_at": merchant["payments"][0]["estimated_final_at"],
                    "matches_quote": null, "deposit": deposit,
                }]),
            "{merchant}"
        );
        ensure!(merchant["payments"][0]["estimated_final_at"].is_i64());
        let view = client_read(&fixture.api, id, &secret).await?.ok()?;
        let payments = view["payments"].as_array().context("payments")?;
        ensure!(payments.len() == 1, "{view}");
        ensure!(payments[0]["status"] == "seen" && payments[0]["confirmations"] == 1);
        ensure!(payments[0]["asset"] == "pha" && payments[0]["decimals"] == 18);
        ensure!(payments[0]["amount_atomic"] == "7");
        // The public view carries no merchant fields.
        for field in ["client_reference_id", "metadata", "salt", "client_secret"] {
            ensure!(view.get(field).is_none(), "{field} in {view}");
        }
        ensure!(view["networks"][0].get("treasury").is_none());

        // Recorded as a deposit, it is `recorded` and the page shows the deposit's progress.
        seed::insert_deposit(
            pool,
            &NewDeposit {
                tx_hash,
                log_index: 3,
                amount_atomic: atomic(7),
                is_final: false,
                ..seed::new_deposit(address_id, 1)
            },
        )
        .await?;
        let merchant = fixture
            .live
            .get(&format!("/v1/deposit_addresses/{id}"))
            .await?
            .ok()?;
        ensure!(
            merchant["payments"][0]["status"] == "recorded",
            "{merchant}"
        );
        ensure!(merchant["payments"][0]["deposit"] == deposit, "{merchant}");
        let view = client_read(&fixture.api, id, &secret).await?.ok()?;
        ensure!(view["payments"][0]["status"] == "confirming", "{view}");
        sql::execute_for(
            pool,
            "UPDATE deposits SET state = 'reversed' WHERE tx_hash = $1",
            format!("{tx_hash:#x}"),
        )
        .await?;
        let view = client_read(&fixture.api, id, &secret).await?.ok()?;
        ensure!(view["payments"][0]["status"] == "reversed", "{view}");

        // Another address's secret, a made-up secret, and a missing one read nothing.
        let (other, other_secret) = create_with_secret(&fixture.live, "team-43").await?;
        ensure!(other["id"] != object["id"]);
        for secret in [
            other_secret.replace(other["id"].as_str().context("id")?, id),
            format!("{id}_secret_{}", "0".repeat(64)),
        ] {
            client_read(&fixture.api, id, &secret)
                .await?
                .expect(StatusCode::NOT_FOUND)?;
        }
        fixture
            .api
            .send(
                axum::http::Request::builder()
                    .uri(format!("/v1/deposit_addresses/{id}"))
                    .body(axum::body::Body::empty())?,
            )
            .await?
            .expect(StatusCode::UNAUTHORIZED)?;
        // Only the newest ten secrets of an address stay valid.
        for _ in 0..10 {
            create_with_secret(&fixture.live, "team-42").await?;
        }
        client_read(&fixture.api, id, &secret)
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        Ok(())
    })
    .await
}

struct Fixture {
    api: Api,
    account: db::Account,
    live: Merchant,
    test: Merchant,
    live_route: RouteFile,
    other_route: RouteFile,
    test_route: RouteFile,
}

impl Fixture {
    async fn new(pool: &sqlx::PgPool) -> Result<Self> {
        for chain in [1, OTHER_CHAIN, TEST_CHAIN, 8453] {
            seed::initialize_dual_chain(pool, chain).await?;
        }
        let account = seed::create_account(pool, &NewAccount::named("merchant")).await?;
        let live_key = seed::create_api_key(pool, account.id, true).await?;
        let test_key = seed::create_api_key(pool, account.id, false).await?;
        for (livemode, chain_id) in [(true, 1), (true, OTHER_CHAIN), (false, TEST_CHAIN)] {
            seed::set_treasury(pool, account.id, livemode, chain_id, seed::FIXTURE_TREASURY)
                .await?;
        }
        let live_route = routes::pha();
        let test_route = routes::named("phala-cloud-sepolia-pha", TEST_CHAIN, false);
        let other_route = routes::named("phala-cloud-optimism-pha-usd", OTHER_CHAIN, true);
        let mut usdc_route = routes::named("phala-cloud-ethereum-usdc-usd", 1, true);
        usdc_route.asset.symbol = "usdc".into();
        usdc_route.asset.contract = USDC.parse()?;
        usdc_route.pricing.mode = topup_core::route::PricingMode::Stablecoin;
        usdc_route.pricing.primary.clear();
        usdc_route.pricing.check.clear();
        usdc_route.pricing.fx.clear();
        usdc_route.pricing.sources = vec![
            topup_core::price::Source::Chainlink {
                feed: "USDC_USD".into(),
                chain_id: 1,
                observation_chain_id: None,
            },
            topup_core::price::Source::Kraken {
                symbol: "USDCUSD".into(),
                company: "kraken".into(),
            },
        ];
        // The merchant accepts every route of its fixture, and PHA on Base, which a test adds.
        let mut live = Document::accepting([&live_route, &usdc_route, &other_route]);
        live.chains.push(ChainChoice {
            chain_id: 8_453,
            confirmations: None,
            assets: vec![AssetChoice::on_defaults("pha")],
        });
        seed::configure_payments(pool, account.id, true, &live).await?;
        seed::accept_routes(pool, account.id, false, &[&test_route]).await?;
        let api = serve(
            pool,
            vec![
                live_route.clone(),
                usdc_route,
                other_route.clone(),
                test_route.clone(),
            ],
        );
        Ok(Self {
            account,
            live: api.merchant(&live_key),
            test: api.merchant(&test_key),
            api,
            live_route,
            other_route,
            test_route,
        })
    }
}

/// The API with `routes`.
fn serve(pool: &sqlx::PgPool, routes: Vec<RouteFile>) -> Api {
    Api::new(api::state(pool, api::route_set(routes)))
}

/// The customer's address without its `client_secret`, which every create issues anew.
async fn create(merchant: &Merchant, customer: &str) -> Result<Value> {
    Ok(create_with_secret(merchant, customer).await?.0)
}

async fn create_with_secret(merchant: &Merchant, customer: &str) -> Result<(Value, String)> {
    let created = merchant
        .post(
            "/v1/deposit_addresses",
            &json!({"client_reference_id": customer}),
        )
        .await?;
    without_secret(created.ok()?)
}

async fn rotate(merchant: &Merchant, address: &Value) -> Result<Value> {
    let id = address["id"].as_str().context("id")?;
    let rotated = merchant
        .post(&format!("/v1/deposit_addresses/{id}/rotate"), &Value::Null)
        .await?;
    Ok(without_secret(rotated.ok()?)?.0)
}

/// An anonymous `GET` of the address's public view by `client_secret`.
async fn client_read(api: &Api, id: &str, client_secret: &str) -> Result<Answer> {
    let answer = api
        .public_get(&format!(
            "/v1/deposit_addresses/{id}?client_secret={client_secret}"
        ))
        .await?;
    ensure!(
        answer.header("access-control-allow-origin") == Some("*"),
        "a public read allows any origin"
    );
    Ok(answer)
}

/// Splits off the response's `client_secret`, `da_…_secret_…` of the returned address.
fn without_secret(mut body: Value) -> Result<(Value, String)> {
    let object = body.as_object_mut().context("object")?;
    let secret = object
        .remove("client_secret")
        .and_then(|secret| secret.as_str().map(str::to_owned))
        .context("client_secret")?;
    let id = object.get("id").and_then(Value::as_str).context("id")?;
    ensure!(secret.starts_with(&format!("{id}_secret_")) && secret.len() == id.len() + 72);
    Ok((body, secret))
}

fn networks(object: &Value) -> Result<&[Value]> {
    Ok(object["networks"]
        .as_array()
        .context("networks")?
        .as_slice())
}

fn chain_ids(object: &Value) -> Vec<u64> {
    object["networks"]
        .as_array()
        .map(|networks| {
            networks
                .iter()
                .filter_map(|network| network["chain_id"].as_u64())
                .collect()
        })
        .unwrap_or_default()
}

async fn freeze(pool: &sqlx::PgPool, chain_id: u64) -> Result<()> {
    sqlx::query(
        "INSERT INTO reconciliation_blocks (block_key, scope, chain_id, check_name, reason) \
         VALUES ($1, 'chain', $2, 'address_derivation', 'test freeze')",
    )
    .bind(format!("chain:{chain_id}"))
    .bind(i64::try_from(chain_id)?)
    .execute(pool)
    .await?;
    Ok(())
}
