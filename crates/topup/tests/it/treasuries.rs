//! Treasuries through the API (docs/design/multi-tenant.md D10): EIP-4361 proofs by an EOA or,
//! on Anvil, by a deployed EIP-1271 contract; refused proofs; the 48-hour time-lock of a live
//! change, its cancellation, and the deposit address networks it moves; tenancy.

use crate::support::atomic;
use crate::support::fakes::{CLEAR, DOLLAR_QUOTE, Sanctions, Screening};
use crate::support::server::rpc_block;
use crate::support::sql;
use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;

use alloy::sol;
use alloy::sol_types::{Eip712Domain, SolCall as _, SolStruct as _};
use alloy_primitives::{Address, B256, Bytes, U256, eip191_hash_message, keccak256};
use alloy_signer::Signer as _;
use alloy_signer_local::PrivateKeySigner;
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use topup::api::AppState;
use topup::db;
use topup::pump::{Step as _, StepResult};
use topup::refunds::{DestinationScreener, DestinationScreening};
use topup::routes::RouteSet;
use topup::steps::screen::{ScreenRoute, ScreenStep};
use topup::treasuries::{
    CHALLENGE_TTL, ContractAnswer, ContractSignatures, EvmContractSignatures, RESCREEN_INTERVAL,
    Rescreen, TIME_LOCK, apply_due, rescreen_due,
};
use topup_adapters::chain::evm::EvmClient;
use topup_adapters::pricing::test_rpc::{self, RpcFixture};
use topup_core::deposit::{StepOutcome, WaitReason};
use topup_core::route::RouteFile;
use topup_core::screening::SanctionsVerdict;

use crate::support;
use crate::support::api::{self, Answer, Api, Merchant};
use crate::support::chain::{
    ANVIL_PRIVATE_KEY, Anvil, CHAIN_ID, forge_create_in_profile, run_checked,
};
use crate::support::routes;
use crate::support::seed::{self, NewAccount};
use crate::support::with_database;

/// A second live chain (OP Mainnet) beside Ethereum's chain 1.
const OTHER_CHAIN: u64 = 10;
const SEPOLIA: u64 = 11_155_111;
/// The admin signing key of the test router.

#[tokio::test]
async fn an_eoa_proves_its_first_treasury_with_siwe_and_it_applies_at_once() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let signer = PrivateKeySigner::random();
        // No treasury yet: nothing can be issued.
        request_quote(&fixture.live, 1)
            .await?
            .refused(StatusCode::BAD_REQUEST, "treasury_not_set")?;

        let challenge = request_challenge(&fixture.live, 1, signer.address()).await?;
        let message = challenge["message"].as_str().context("message")?;
        let account = &fixture.account.public_id;
        let lines: Vec<&str> = message.lines().collect();
        ensure!(lines[0] == "api.test wants you to sign in with your Ethereum account:");
        ensure!(lines[1] == signer.address().to_checksum(None));
        ensure!(
            lines[3]
                == format!("Set this address as the live mode treasury of {account} on Phala Pay.")
        );
        ensure!(lines[5] == "URI: http://api.test" && lines[6] == "Version: 1");
        ensure!(lines[7] == "Chain ID: 1");
        ensure!(lines[8] == format!("Nonce: {}", challenge["nonce"].as_str().context("nonce")?));
        ensure!(lines[10].starts_with("Expiration Time: "));
        let expires_in =
            challenge["expires_at"].as_i64().context("expires_at")? - Utc::now().timestamp();
        ensure!((590..=600).contains(&expires_in), "{expires_in}");

        let signature = sign(&signer, message).await?;
        let treasury = submit(&fixture.live, 1, message, &signature).await?.ok()?;
        ensure!(treasury["object"] == "treasury" && treasury["livemode"] == true);
        ensure!(treasury["status"] == "active" && treasury["kind"] == "eoa");
        ensure!(treasury["address"] == format!("{:#x}", signer.address()));
        ensure!(treasury["effective_at"] == treasury["created"]);
        let id = treasury["id"].as_str().context("id")?;
        ensure!(id.starts_with("trs_"));

        // Quotes and deposit addresses pay it on its chain, and only there.
        let quote = request_quote(&fixture.live, 1).await?.ok()?;
        ensure!(quote["treasury"] == format!("{:#x}", signer.address()));
        request_quote(&fixture.live, OTHER_CHAIN)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;
        let address = deposit_address(&fixture.live, "team-1").await?;
        ensure!(chain_ids(&address) == vec![1], "{address}");

        // The account security event carries the account and mode and reaches an endpoint
        // that subscribes to other events only.
        // A first treasury is created active, with nothing to replace.
        let events = fixture.events("treasury.created").await?;
        ensure!(events == vec![(fixture.account.id, true, "treasury".to_owned())]);
        ensure!(fixture.deliveries("treasury.created").await? == 1);
        ensure!(fixture.events("treasury.updated").await?.is_empty());
        let data = fixture.event_data("treasury.created").await?;
        ensure!(data[0]["object"]["status"] == "active", "{data:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn proofs_are_refused_unless_they_answer_an_unused_live_challenge_of_the_scope() -> Result<()>
{
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let signer = PrivateKeySigner::random();
        // Expired.
        let challenge = request_challenge(&fixture.live, 1, signer.address()).await?;
        let message = challenge["message"].as_str().context("message")?;
        sql::execute_for(
            &fixture.pool,
            "UPDATE treasury_challenges SET expires_at = now() - interval '1 second' \
                 WHERE nonce = $1",
            challenge["nonce"].as_str(),
        )
        .await?;
        let signature = sign(&signer, message).await?;
        refused(
            submit(&fixture.live, 1, message, &signature).await?,
            "treasury_challenge_expired",
            "message",
        )?;

        // The message's chain is not the request's.
        let challenge = request_challenge(&fixture.live, 1, signer.address()).await?;
        let message = challenge["message"].as_str().context("message")?;
        let signature = sign(&signer, message).await?;
        refused(
            submit(&fixture.live, OTHER_CHAIN, message, &signature).await?,
            "treasury_proof_invalid",
            "chain_id",
        )?;
        // Editing the chain (or anything else) in the message breaks it.
        let edited = message.replace("Chain ID: 1", &format!("Chain ID: {OTHER_CHAIN}"));
        let signature_edited = sign(&signer, &edited).await?;
        refused(
            submit(&fixture.live, OTHER_CHAIN, &edited, &signature_edited).await?,
            "treasury_proof_invalid",
            "message",
        )?;
        // Another key's signature: not an EOA's, and no contract is deployed there.
        let stranger = sign(&PrivateKeySigner::random(), message).await?;
        refused(
            submit(&fixture.live, 1, message, &stranger).await?,
            "treasury_not_deployed",
            "signature",
        )?;
        // An ERC-6492 wrapper (a counterfactual contract's signature) is refused outright.
        let wrapped = format!(
            "{}{}",
            signature, "6492649264926492649264926492649264926492649264926492649264926492"
        );
        let error = refused(
            submit(&fixture.live, 1, message, &wrapped).await?,
            "treasury_proof_invalid",
            "signature",
        )?;
        ensure!(
            error["message"]
                .as_str()
                .is_some_and(|message| message.contains("ERC-6492")),
            "{error}"
        );
        // A challenge of the other mode is not this mode's.
        submit(&fixture.test, 1, message, &signature)
            .await?
            .expect(StatusCode::BAD_REQUEST)?;

        // The right proof succeeds once; the same nonce is refused afterwards.
        submit(&fixture.live, 1, message, &signature).await?.ok()?;
        refused(
            submit(&fixture.live, 1, message, &signature).await?,
            "treasury_challenge_used",
            "message",
        )?;

        // Another account cannot use this account's challenge.
        let other = fixture.other_account().await?;
        let challenge = request_challenge(&fixture.live, 1, signer.address()).await?;
        let message = challenge["message"].as_str().context("message")?;
        let signature = sign(&signer, message).await?;
        refused(
            submit(&other, 1, message, &signature).await?,
            "treasury_proof_invalid",
            "message",
        )?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_sanctioned_treasury_is_refused() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let sanctioned = Api::new(AppState {
            screening: Arc::new(Screening(DestinationScreening::Sanctioned)),
            contract_signatures: Arc::new(NoContracts),
            ..api::state(&fixture.pool, Arc::new(fixture.route_set()?))
        })
        .merchant(&fixture.live.key);
        let signer = PrivateKeySigner::random();
        prove(&sanctioned, 1, &signer)
            .await?
            .refused(StatusCode::BAD_REQUEST, "treasury_sanctioned")?;
        ensure!(sql::count(&fixture.pool, "SELECT count(*) FROM treasuries").await? == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_live_change_waits_48_hours_then_moves_that_chains_deposit_addresses() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let first = PrivateKeySigner::random();
        let next = PrivateKeySigner::random();
        for chain_id in [1, OTHER_CHAIN] {
            let body = prove(&fixture.live, chain_id, &first).await?.ok()?;
            ensure!(body["status"] == "active", "{body}");
        }
        let before = deposit_address(&fixture.live, "team-1").await?;
        let shared = before["address"]
            .as_str()
            .context("shared address")?
            .to_owned();
        let old_quote = request_quote(&fixture.live, 1).await?.ok()?;

        // A later live change is pending for 48 hours.
        let pending = prove(&fixture.live, 1, &next).await?.ok()?;
        ensure!(pending["status"] == "pending", "{pending}");
        let lock = pending["effective_at"].as_i64().context("effective_at")?
            - pending["created"].as_i64().context("created")?;
        ensure!(lock == TIME_LOCK.num_seconds(), "{lock}");
        // Two first treasuries created active, and the pending change.
        ensure!(fixture.events("treasury.created").await?.len() == 3);
        ensure!(fixture.deliveries("treasury.created").await? == 3);
        // Only one change waits per chain, and the current treasury is not a change.
        prove(&fixture.live, 1, &next)
            .await?
            .refused(StatusCode::BAD_REQUEST, "treasury_change_pending")?;
        prove(&fixture.live, OTHER_CHAIN, &first)
            .await?
            .refused(StatusCode::BAD_REQUEST, "treasury_unchanged")?;

        // Until it applies, quotes and addresses keep paying the current treasury.
        let quote = request_quote(&fixture.live, 1).await?.ok()?;
        ensure!(quote["treasury"] == format!("{:#x}", first.address()));
        let now = Utc::now();
        let routes = fixture.route_set()?;
        ensure!(apply_due(&fixture.pool, &routes, &CLEAR, now + Duration::hours(47)).await? == 0);
        ensure!(deposit_address(&fixture.live, "team-1").await? == before);

        // After 48 hours it applies, and the chain's network of every deposit address moves.
        ensure!(
            apply_due(
                &fixture.pool,
                &routes,
                &CLEAR,
                now + TIME_LOCK + Duration::minutes(1)
            )
            .await?
                == 1
        );
        let id = pending["id"].as_str().context("id")?;
        let applied = fixture
            .live
            .get(&format!("/v1/treasuries/{id}"))
            .await?
            .ok()?;
        ensure!(applied["status"] == "active", "{applied}");
        let list = fixture.live.get("/v1/treasuries?chain_id=1").await?.ok()?;
        let statuses: Vec<&str> = list["data"]
            .as_array()
            .context("data")?
            .iter()
            .filter_map(|treasury| treasury["status"].as_str())
            .collect();
        ensure!(statuses == vec!["active", "replaced"], "{list}");
        // The change applies, and the treasury it replaces is `replaced`, each with the
        // status it left in `previous_attributes`.
        let updated = fixture.event_data("treasury.updated").await?;
        ensure!(updated.len() == 2, "{updated:?}");
        let statuses: Vec<(&Value, &Value)> = updated
            .iter()
            .map(|data| {
                (
                    &data["object"]["status"],
                    &data["previous_attributes"]["status"],
                )
            })
            .collect();
        ensure!(
            statuses.contains(&(&json!("active"), &json!("pending")))
                && statuses.contains(&(&json!("replaced"), &json!("active"))),
            "{updated:?}"
        );
        // The pending change's own `treasury.created` still shows it pending.
        let created = fixture.event_data("treasury.created").await?;
        ensure!(
            created
                .iter()
                .any(|data| data["object"]["id"] == pending["id"]
                    && data["object"]["status"] == "pending"),
            "{created:?}"
        );

        let after = deposit_address(&fixture.live, "team-1").await?;
        ensure!(
            after["id"] == before["id"] && after["address"].is_null(),
            "{after}"
        );
        let [ethereum, optimism] = networks(&after)? else {
            anyhow::bail!("two networks: {after}");
        };
        ensure!(ethereum["treasury"] == format!("{:#x}", next.address()));
        ensure!(ethereum["address"] != shared.as_str());
        ensure!(optimism["address"] == shared.as_str());
        // The old chain-1 forwarder is kept, watched, and pays the old treasury.
        let superseded: (String, bool) = sql::row_for(
            &fixture.pool,
            "SELECT treasury, superseded_at IS NOT NULL FROM addresses \
                 WHERE chain_id = 1 AND address = $1",
            &shared,
        )
        .await?;
        ensure!(superseded == (format!("{:#x}", first.address()), true));
        let watched = db::list_scan_addresses(&fixture.pool, 1).await?;
        ensure!(
            watched
                .iter()
                .any(|watched| format!("{:#x}", watched.address) == shared)
        );

        // A quote created before keeps its address; new ones pay the new treasury.
        let kept = fixture
            .live
            .get(&format!(
                "/v1/quotes/{}",
                old_quote["id"].as_str().context("id")?
            ))
            .await?
            .ok()?;
        ensure!(kept["address"] == old_quote["address"]);
        ensure!(kept["treasury"] == format!("{:#x}", first.address()));
        let quote = request_quote(&fixture.live, 1).await?.ok()?;
        ensure!(quote["treasury"] == format!("{:#x}", next.address()));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_pending_change_can_be_canceled_during_the_lock() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let first = PrivateKeySigner::random();
        let next = PrivateKeySigner::random();
        prove(&fixture.live, 1, &first).await?;
        let pending = prove(&fixture.live, 1, &next).await?.ok()?;
        let id = pending["id"].as_str().context("id")?;
        let cancel = format!("/v1/treasuries/{id}/cancel");
        let canceled = fixture.live.post(&cancel, &Value::Null).await?.ok()?;
        ensure!(canceled["status"] == "canceled" && canceled["canceled_at"].is_i64());
        ensure!(fixture.events("treasury.canceled").await?.len() == 1);
        ensure!(fixture.deliveries("treasury.canceled").await? == 1);
        fixture
            .live
            .post(&cancel, &Value::Null)
            .await?
            .refused(StatusCode::BAD_REQUEST, "treasury_unexpected_state")?;
        // It never applies; the current treasury stays.
        let later = Utc::now() + TIME_LOCK + Duration::hours(1);
        ensure!(apply_due(&fixture.pool, &fixture.route_set()?, &CLEAR, later).await? == 0);
        let quote = request_quote(&fixture.live, 1).await?.ok()?;
        ensure!(quote["treasury"] == format!("{:#x}", first.address()));
        // A new change can be requested after the cancellation.
        let again = prove(&fixture.live, 1, &next).await?.ok()?;
        ensure!(again["status"] == "pending", "{again}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_change_to_a_treasury_sanctioned_by_its_effective_time_is_canceled_not_applied()
-> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let first = PrivateKeySigner::random();
        let next = PrivateKeySigner::random();
        prove(&fixture.live, 1, &first).await?;
        let pending = prove(&fixture.live, 1, &next).await?.ok()?;
        ensure!(pending["status"] == "pending", "{pending}");
        let id = pending["id"].as_str().context("id")?;
        let routes = fixture.route_set()?;
        let due = Utc::now() + TIME_LOCK + Duration::minutes(1);

        // Screening that cannot answer leaves it pending, to be tried again.
        ensure!(
            apply_due(
                &fixture.pool,
                &routes,
                &Screening(DestinationScreening::Unavailable),
                due
            )
            .await?
                == 0
        );
        let still = fixture
            .live
            .get(&format!("/v1/treasuries/{id}"))
            .await?
            .ok()?;
        ensure!(still["status"] == "pending", "{still}");

        // Listed by then: canceled with its reason, never applied.
        let listing = Listed(vec![next.address()]);
        ensure!(apply_due(&fixture.pool, &routes, &listing, due).await? == 0);
        let canceled = fixture
            .live
            .get(&format!("/v1/treasuries/{id}"))
            .await?
            .ok()?;
        ensure!(canceled["status"] == "canceled", "{canceled}");
        ensure!(
            canceled["cancellation_reason"] == "sanctioned",
            "{canceled}"
        );
        let events = fixture.events("treasury.canceled").await?;
        ensure!(events == vec![(fixture.account.id, true, "treasury".to_owned())]);
        ensure!(fixture.deliveries("treasury.canceled").await? == 1);
        let actor: String = sql::value(
            &fixture.pool,
            "SELECT actor FROM events WHERE type = 'treasury.canceled'",
        )
        .await?;
        ensure!(actor == "system");
        // The current treasury stays; quotes keep paying it.
        let quote = request_quote(&fixture.live, 1).await?.ok()?;
        ensure!(quote["treasury"] == format!("{:#x}", first.address()));
        ensure!(apply_due(&fixture.pool, &routes, &CLEAR, due).await? == 0);

        // A merchant's own cancellation says so.
        let again = prove(&fixture.live, 1, &next).await?.ok()?;
        let again = again["id"].as_str().context("id")?;
        let canceled = fixture
            .live
            .post(&format!("/v1/treasuries/{again}/cancel"), &Value::Null)
            .await?
            .ok()?;
        ensure!(canceled["cancellation_reason"] == "requested", "{canceled}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_daily_rescreen_pauses_quotes_and_settlement_of_an_account_with_a_sanctioned_treasury()
-> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let treasury = PrivateKeySigner::random();
        let set = prove(&fixture.live, 1, &treasury).await?.ok()?;
        ensure!(set["status"] == "active", "{set}");
        let routes = fixture.route_set()?;
        let listing = Listed(vec![treasury.address()]);
        let now = Utc::now();

        // Screened when set: nothing is due within a day.
        let outcome =
            rescreen_due(&fixture.pool, &routes, &listing, now + Duration::hours(23)).await?;
        ensure!(outcome == Rescreen::default(), "{outcome:?}");
        // A day later it is screened again; clear, and not again for another day.
        let day = now + RESCREEN_INTERVAL + Duration::minutes(1);
        ensure!(
            rescreen_due(&fixture.pool, &routes, &CLEAR, day)
                .await?
                .clear
                == 1
        );
        let outcome =
            rescreen_due(&fixture.pool, &routes, &listing, day + Duration::hours(1)).await?;
        ensure!(outcome == Rescreen::default(), "{outcome:?}");
        // Unavailable screening changes nothing and retries.
        let later = day + RESCREEN_INTERVAL + Duration::minutes(1);
        ensure!(
            rescreen_due(
                &fixture.pool,
                &routes,
                &Screening(DestinationScreening::Unavailable),
                later
            )
            .await?
                == Rescreen::default()
        );

        // Listed: the account's quotes and settlement pause, audited and announced.
        let outcome = rescreen_due(&fixture.pool, &routes, &listing, later).await?;
        ensure!(outcome.sanctioned == 1, "{outcome:?}");
        let scopes: Vec<String> = sql::value_for(
            &fixture.pool,
            "SELECT paused_scopes FROM accounts WHERE id = $1",
            fixture.account.id,
        )
        .await?;
        ensure!(scopes == vec!["quotes", "settlement"], "{scopes:?}");
        let audit: i64 = sql::value_for(
            &fixture.pool,
            "SELECT count(*) FROM audit WHERE account_id = $1 AND action = 'pause' \
                 AND actor_type = 'system' AND reason LIKE '%sanctions list%'",
            fixture.account.id,
        )
        .await?;
        ensure!(audit == 1);
        let updated = fixture.events("account.updated").await?;
        ensure!(updated.len() == 2, "{updated:?}");
        request_quote(&fixture.live, 1)
            .await?
            .refused(StatusCode::BAD_REQUEST, "paused")?;

        // The operator lifts the pause after review, through the admin API.
        let account = &fixture.account.public_id;
        let body = fixture
            .api
            .admin_post(
                &format!("/v1/admin/accounts/{account}/resume"),
                &json!({
                    "scopes": ["quotes", "settlement"],
                    "reason": "INC-9: the treasury was replaced and reviewed",
                }),
            )
            .await?
            .ok()?;
        ensure!(body["paused_scopes"] == json!([]), "{body}");
        request_quote(&fixture.live, 1).await?.ok()?;
        Ok(())
    })
    .await
}

/// In an incident, such as a compromised former treasury, the merchant and the operator each pause
/// crediting of the forwarders over one treasury: their deposits stay `confirmed` (`pending` in the
/// API) with no `deposit.credited` until both pauses are lifted, while deposits to another treasury
/// are credited. Each change is audited and announced as `treasury.updated`.
#[tokio::test]
async fn crediting_pauses_per_treasury_and_resumes() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let old = PrivateKeySigner::random();
        let new = PrivateKeySigner::random();
        let old_treasury = prove(&fixture.live, 1, &old).await?.ok()?;
        let old_id = old_treasury["id"].as_str().context("id")?.to_owned();
        ensure!(old_treasury["crediting_paused"] == false);
        let old_quote = request_quote(&fixture.live, 1).await?.ok()?;
        prove(&fixture.live, 1, &new).await?;
        let later = Utc::now() + TIME_LOCK + Duration::hours(1);
        ensure!(apply_due(&fixture.pool, &fixture.route_set()?, &CLEAR, later).await? == 1);
        let new_quote = request_quote(&fixture.live, 1).await?.ok()?;
        ensure!(new_quote["treasury"] == format!("{:#x}", new.address()));
        let to_old = fixture.confirmed_deposit(&old_quote, 1).await?;
        let to_new = fixture.confirmed_deposit(&new_quote, 2).await?;
        let step = fixture.screen_step()?;
        let outcome = |deposit: uuid::Uuid| {
            let step = &step;
            let pool = &fixture.pool;
            async move {
                let deposit = seed::deposit(pool, deposit).await?;
                anyhow::Ok(step.run(&deposit).await)
            }
        };
        let held = |result: &StepResult| {
            result.outcome
                == StepOutcome::Wait {
                    reason: WaitReason::Paused,
                }
                && result.events.is_empty()
        };
        ensure!(outcome(to_old).await?.outcome == StepOutcome::Advance);

        // The merchant pauses the former treasury; only its forwarders are held.
        let pause = format!("/v1/treasuries/{old_id}/pause");
        let paused = fixture.live.post(&pause, &Value::Null).await?.ok()?;
        ensure!(paused["status"] == "replaced" && paused["crediting_paused"] == true);
        ensure!(paused["crediting_paused_by"] == json!(["merchant"]));
        let result = outcome(to_old).await?;
        ensure!(held(&result), "{:?}", result.outcome);
        ensure!(result.evidence["pause_scopes"]["treasury"] == json!(["settlement"]));
        ensure!(outcome(to_new).await?.outcome == StepOutcome::Advance);
        let updated = fixture.event_data("treasury.updated").await?;
        let notice = updated.last().context("treasury.updated")?;
        ensure!(notice["object"]["crediting_paused_by"] == json!(["merchant"]));
        ensure!(
            notice["previous_attributes"]
                == json!({"crediting_paused": false, "crediting_paused_by": []}),
            "{notice}"
        );
        // Pausing again changes nothing and announces nothing.
        let notices = updated.len();
        fixture.live.post(&pause, &Value::Null).await?.ok()?;
        ensure!(fixture.event_data("treasury.updated").await?.len() == notices);

        // The operator pauses it too; the merchant's resume does not lift the operator's.
        let account = &fixture.account.public_id;
        let operator = async |action: &str| -> Result<Value> {
            fixture
                .api
                .admin_post(
                    &format!("/v1/admin/accounts/{account}/treasuries/{old_id}/{action}"),
                    &json!({"reason": "INC-12: former treasury compromised"}),
                )
                .await?
                .ok()
        };
        let body = operator("pause").await?;
        ensure!(
            body["crediting_paused_by"] == json!(["merchant", "operator"]),
            "{body}"
        );
        let resumed = fixture
            .live
            .post(&format!("/v1/treasuries/{old_id}/resume"), &Value::Null)
            .await?
            .ok()?;
        ensure!(resumed["crediting_paused_by"] == json!(["operator"]));
        ensure!(held(&outcome(to_old).await?));

        // Once the operator resumes too, the held deposit is credited.
        operator("resume").await?;
        let result = outcome(to_old).await?;
        ensure!(result.outcome == StepOutcome::Advance);
        ensure!(
            result
                .events
                .iter()
                .any(|event| event.event_type == "deposit.credited")
        );
        let audited: Vec<(String, String)> = sqlx::query_as(
            "SELECT actor_type, reason FROM audit \
                 WHERE account_id = $1 AND action = 'treasury.updated' ORDER BY created_at",
        )
        .bind(fixture.account.id)
        .fetch_all(&fixture.pool)
        .await?;
        let admin_rows = audited
            .iter()
            .filter(|(actor, reason)| actor == "admin" && reason.starts_with("INC-12"))
            .count();
        ensure!(admin_rows == 2, "{audited:?}");
        // Another account cannot reach the treasury.
        let other = fixture.other_account().await?;
        other
            .post(&pause, &Value::Null)
            .await?
            .expect(StatusCode::NOT_FOUND)?;
        Ok(())
    })
    .await
}

/// A crediting pause covers the address: proving a paused treasury again keeps it paused, and one
/// resume lifts the pause from both.
#[tokio::test]
async fn proving_a_paused_treasury_again_keeps_it_paused() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let paused = PrivateKeySigner::random();
        let first = prove(&fixture.test, SEPOLIA, &paused).await?.ok()?;
        let first_id = first["id"].as_str().context("id")?;
        prove(&fixture.test, SEPOLIA, &PrivateKeySigner::random())
            .await?
            .ok()?;
        fixture
            .test
            .post(&format!("/v1/treasuries/{first_id}/pause"), &Value::Null)
            .await?
            .ok()?;

        let again = prove(&fixture.test, SEPOLIA, &paused).await?.ok()?;
        ensure!(again["id"] != first["id"]);
        ensure!(
            again["crediting_paused_by"] == json!(["merchant"]),
            "{again}"
        );
        let again_id = again["id"].as_str().context("id")?;
        fixture
            .test
            .post(&format!("/v1/treasuries/{again_id}/resume"), &Value::Null)
            .await?
            .ok()?;
        for id in [first_id, again_id] {
            let treasury = fixture
                .test
                .get(&format!("/v1/treasuries/{id}"))
                .await?
                .ok()?;
            ensure!(treasury["crediting_paused"] == false, "{treasury}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn test_mode_changes_apply_at_once() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let first = PrivateKeySigner::random();
        let next = PrivateKeySigner::random();
        let body = prove(&fixture.test, SEPOLIA, &first).await?.ok()?;
        ensure!(
            body["status"] == "active" && body["livemode"] == false,
            "{body}"
        );
        let before = deposit_address(&fixture.test, "team-1").await?;
        let body = prove(&fixture.test, SEPOLIA, &next).await?.ok()?;
        ensure!(body["status"] == "active", "{body}");
        let after = deposit_address(&fixture.test, "team-1").await?;
        ensure!(after["id"] == before["id"] && after["address"] != before["address"]);
        ensure!(networks(&after)?[0]["treasury"] == format!("{:#x}", next.address()));
        let events = fixture.events("treasury.created").await?;
        ensure!(events.len() == 2 && events.iter().all(|(_, livemode, _)| !livemode));
        let replaced = fixture.events("treasury.updated").await?;
        ensure!(replaced.len() == 1 && !replaced[0].1);
        // A test key does not reach live chains.
        let body = fixture
            .test
            .post(
                "/v1/treasuries/challenge",
                &json!({"chain_id": 1, "address": format!("{:#x}", first.address())}),
            )
            .await?
            .expect(StatusCode::BAD_REQUEST)?
            .body;
        ensure!(body["error"]["param"] == "chain_id");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn treasuries_of_another_account_or_mode_are_not_found() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        prove(&fixture.live, 1, &PrivateKeySigner::random()).await?;
        let pending = prove(&fixture.live, 1, &PrivateKeySigner::random())
            .await?
            .ok()?;
        let id = pending["id"].as_str().context("id")?;
        let other = fixture.other_account().await?;
        for merchant in [&other, &fixture.test] {
            merchant
                .get(&format!("/v1/treasuries/{id}"))
                .await?
                .expect(StatusCode::NOT_FOUND)?;
            merchant
                .post(&format!("/v1/treasuries/{id}/cancel"), &Value::Null)
                .await?
                .expect(StatusCode::NOT_FOUND)?;
            let list = merchant.get("/v1/treasuries").await?.ok()?;
            ensure!(list["data"] == json!([]), "{list}");
        }
        let list = fixture
            .live
            .get("/v1/treasuries?status=pending")
            .await?
            .ok()?;
        ensure!(list["data"].as_array().map(Vec::len) == Some(1), "{list}");
        Ok(())
    })
    .await
}

/// Safe v1.4.1's canonical runtime code (`safe-global/safe-deployments`, `src/assets/v1.4.1`), read
/// from Sepolia and hashed without its Solidity metadata, which names the build's source paths:
/// the vendored build (`contracts/lib/safe-smart-account` at tag v1.4.1, solc 0.7.6, optimizer
/// off, as its CHANGELOG records) must deploy exactly this code.
const CANONICAL_SAFE_CODE: [(&str, &str); 4] = [
    (
        "lib/safe-smart-account/contracts/Safe.sol:Safe",
        "0xc24f07894e481e749fee29336ba775cdf2df546259e23fd349c798e62fe43a69",
    ),
    (
        "lib/safe-smart-account/contracts/handler/CompatibilityFallbackHandler.sol:CompatibilityFallbackHandler",
        "0x9d69690da03ccc191bc3518df346bcf7076d69b702df79ddaf0003bcddffa70f",
    ),
    (
        "lib/safe-smart-account/contracts/proxies/SafeProxyFactory.sol:SafeProxyFactory",
        "0x69e98bb1aa0a54c54f3795d63d4f0be955a9df4e12bbfe69b453663164f85442",
    ),
    (
        "lib/safe-smart-account/contracts/libraries/SignMessageLib.sol:SignMessageLib",
        "0x33a1b7baaccde380049110a45a710c42d7fc2b728bcd412fc05ef693d12708b3",
    ),
];

sol! {
    function setup(
        address[] owners,
        uint256 threshold,
        address to,
        bytes data,
        address fallbackHandler,
        address paymentToken,
        uint256 payment,
        address paymentReceiver
    );
    function createProxyWithNonce(address singleton, bytes initializer, uint256 saltNonce)
        returns (address proxy);
    function signMessage(bytes data);
    function getTransactionHash(
        address to,
        uint256 value,
        bytes data,
        uint8 operation,
        uint256 safeTxGas,
        uint256 baseGas,
        uint256 gasPrice,
        address gasToken,
        address refundReceiver,
        uint256 nonce
    ) returns (bytes32);
    function execTransaction(
        address to,
        uint256 value,
        bytes data,
        uint8 operation,
        uint256 safeTxGas,
        uint256 baseGas,
        uint256 gasPrice,
        address gasToken,
        address refundReceiver,
        bytes signatures
    ) returns (bool);
    function getMessageHash(bytes message) returns (bytes32);

    /// The EIP-712 type the Safe{Core} SDK signs a message as, and CompatibilityFallbackHandler
    /// checks (`keccak256("SafeMessage(bytes message)")`).
    struct SafeMessage {
        bytes message;
    }
}

#[tokio::test]
async fn real_safe_v1_4_1_owners_prove_a_treasury_as_the_safe_sdk_signs() -> Result<()> {
    let Some(anvil) = Anvil::start_if_available(&[]).await? else {
        return Ok(());
    };
    let anvil = &anvil;
    support::with_database(async |database| {
        let pool = &database.app_pool;
        let client = Arc::new(EvmClient::new(&anvil.rpc_url)?);
        let contracts = EvmContractSignatures::new(
            pool.clone(),
            BTreeMap::from([(CHAIN_ID, [Arc::clone(&client), Arc::clone(&client)])]),
        );
        anvil.mine(70)?;
        let reader = topup_adapters::chain::evm::FinalizedReader::new(client.clone());
        topup::scanner::initialize_chain(pool, CHAIN_ID, &reader, &reader).await?;
        let fixture = Fixture::new(pool, Contracts::Anvil(Arc::new(contracts))).await?;
        let safe = SafeDeployment::deploy(anvil, &client).await?;
        let owners: Vec<PrivateKeySigner> = (0..3).map(|_| PrivateKeySigner::random()).collect();
        let [first, second, third] = [&owners[0], &owners[1], &owners[2]];
        let solo = safe.create(anvil, &client, &[first], 1, 1).await?;
        let shared = safe
            .create(anvil, &client, &[first, second, third], 2, 2)
            .await?;
        let approved = safe
            .create(anvil, &client, &[first, second, third], 2, 3)
            .await?;
        let refused = safe.create(anvil, &client, &[first], 1, 4).await?;
        // A Safe whose proxy is not deployed yet: its owner's signature cannot be checked.
        let counterfactual = safe.predict(&client, &[first], 1, 5).await?;

        // An on-chain approval: the owners execute a Safe transaction that delegatecalls
        // SignMessageLib.signMessage(hashSafeMessage(message)), as the Safe docs show.
        let challenge = request_challenge(&fixture.test, CHAIN_ID, approved).await?;
        let approved_message = challenge["message"].as_str().context("message")?.to_owned();
        let expires_in =
            challenge["expires_at"].as_i64().context("expires_at")? - Utc::now().timestamp();
        ensure!(
            expires_in > CHALLENGE_TTL.num_seconds(),
            "a Safe's challenge lasts {expires_in} s"
        );
        safe.approve_message(anvil, &client, approved, &approved_message, &[first, third])
            .await?;
        // 64 blocks bring the Safes and the approval to Anvil's `finalized`.
        anvil.mine(70)?;
        let reader = topup_adapters::chain::evm::FinalizedReader::new(client.clone());
        topup::checkpoint::advance(pool, CHAIN_ID, &reader, &reader).await?;
        // Deployed above `finalized`: not yet deployed as far as the proof is concerned.
        let unfinalized = safe.create(anvil, &client, &[first], 1, 6).await?;

        // 1-of-1 and 2-of-3: each owner signs the EIP-712 SafeMessage of the message's EIP-191
        // hash (Protocol Kit `signMessage` with ETH_SIGN_TYPED_DATA_V4), and the signatures are
        // concatenated in ascending owner order (`buildSignatureBytes`).
        for (treasury, signers) in [(solo, vec![first]), (shared, vec![third, second])] {
            let challenge = request_challenge(&fixture.test, CHAIN_ID, treasury).await?;
            let message = challenge["message"].as_str().context("message")?;
            let signature = safe_signature(&client, treasury, message, &signers).await?;
            let body = submit(&fixture.test, CHAIN_ID, message, &signature)
                .await?
                .ok()?;
            ensure!(body["kind"] == "contract" && body["address"] == format!("{treasury:#x}"));
        }
        let body = submit(&fixture.test, CHAIN_ID, &approved_message, "0x")
            .await?
            .ok()?;
        ensure!(body["kind"] == "contract", "{body}");

        // A signer that is not an owner; one owner of a 2-of-3; an owner's plain personal_sign of
        // the message (not the SafeMessage); and an unapproved message with `0x`.
        let stranger = PrivateKeySigner::random();
        for (treasury, signers, plain) in [
            (refused, vec![&stranger], false),
            (shared, vec![first], false),
            (refused, vec![first], true),
        ] {
            let challenge = request_challenge(&fixture.test, CHAIN_ID, treasury).await?;
            let message = challenge["message"].as_str().context("message")?;
            let signature = if plain {
                sign(first, message).await?
            } else {
                safe_signature(&client, treasury, message, &signers).await?
            };
            submit(&fixture.test, CHAIN_ID, message, &signature)
                .await?
                .refused(StatusCode::BAD_REQUEST, "treasury_proof_invalid")?;
        }
        let challenge = request_challenge(&fixture.test, CHAIN_ID, refused).await?;
        let message = challenge["message"].as_str().context("message")?;
        submit(&fixture.test, CHAIN_ID, message, "0x")
            .await?
            .refused(StatusCode::BAD_REQUEST, "treasury_proof_invalid")?;

        // Not deployed at `finalized`, counterfactual or recent: refused, whatever the owner signs.
        for treasury in [counterfactual, unfinalized] {
            let challenge = request_challenge(&fixture.test, CHAIN_ID, treasury).await?;
            let message = challenge["message"].as_str().context("message")?;
            let hash = safe_message_hash(treasury, message);
            let signature = format!(
                "0x{}",
                hex::encode(first.sign_hash(&hash).await?.as_bytes())
            );
            submit(&fixture.test, CHAIN_ID, message, &signature)
                .await?
                .refused(StatusCode::BAD_REQUEST, "treasury_not_deployed")?;
        }
        Ok(())
    })
    .await
}

/// Safe v1.4.1 deployed on Anvil from the vendored sources.
struct SafeDeployment {
    singleton: Address,
    factory: Address,
    handler: Address,
    sign_message_lib: Address,
}

impl SafeDeployment {
    /// Deploys the singleton, proxy factory, CompatibilityFallbackHandler, and SignMessageLib,
    /// and checks that their code is the canonical deployments' code.
    async fn deploy(anvil: &Anvil, client: &EvmClient) -> Result<Self> {
        let mut deployed = Vec::new();
        for (contract, canonical) in CANONICAL_SAFE_CODE {
            let address = forge_create_in_profile(&anvil.rpc_url, "safe", contract, &[])?;
            let code = client.code_at(address).await?;
            ensure!(
                keccak256(strip_solidity_metadata(&code)) == B256::from_str(canonical)?,
                "{contract} differs from the canonical Safe v1.4.1 deployment"
            );
            deployed.push(address);
        }
        let [singleton, handler, factory, sign_message_lib] = deployed[..] else {
            anyhow::bail!("four contracts");
        };
        Ok(Self {
            singleton,
            factory,
            handler,
            sign_message_lib,
        })
    }

    fn creation(
        owners: &[&PrivateKeySigner],
        threshold: u64,
        salt: u64,
        singleton: Address,
        handler: Address,
    ) -> Vec<u8> {
        let initializer = setupCall {
            owners: owners.iter().map(|owner| owner.address()).collect(),
            threshold: U256::from(threshold),
            to: Address::ZERO,
            data: Bytes::new(),
            fallbackHandler: handler,
            paymentToken: Address::ZERO,
            payment: U256::ZERO,
            paymentReceiver: Address::ZERO,
        }
        .abi_encode();
        createProxyWithNonceCall {
            singleton,
            initializer: initializer.into(),
            saltNonce: U256::from(salt),
        }
        .abi_encode()
    }

    /// The Safe proxy `create` would deploy.
    async fn predict(
        &self,
        client: &EvmClient,
        owners: &[&PrivateKeySigner],
        threshold: u64,
        salt: u64,
    ) -> Result<Address> {
        let call = Self::creation(owners, threshold, salt, self.singleton, self.handler);
        let output = client
            .call("createProxyWithNonce", self.factory, call.into(), None)
            .await?;
        Ok(createProxyWithNonceCall::abi_decode_returns(&output)?)
    }

    /// Deploys a Safe proxy with `owners`, `threshold`, and the CompatibilityFallbackHandler, as
    /// the Safe{Wallet} and the Safe{Core} SDK create one.
    async fn create(
        &self,
        anvil: &Anvil,
        client: &EvmClient,
        owners: &[&PrivateKeySigner],
        threshold: u64,
        salt: u64,
    ) -> Result<Address> {
        let safe = self.predict(client, owners, threshold, salt).await?;
        let call = Self::creation(owners, threshold, salt, self.singleton, self.handler);
        send(anvil, self.factory, &call)?;
        ensure!(
            !client.code_at(safe).await?.is_empty(),
            "the Safe was not created"
        );
        Ok(safe)
    }

    /// Approves `message` on chain: a Safe transaction, signed by `signers`, that delegatecalls
    /// `SignMessageLib.signMessage(hashSafeMessage(message))`.
    async fn approve_message(
        &self,
        anvil: &Anvil,
        client: &EvmClient,
        safe: Address,
        message: &str,
        signers: &[&PrivateKeySigner],
    ) -> Result<()> {
        let data: Bytes = signMessageCall {
            data: eip191_hash_message(message.as_bytes()).to_vec().into(),
        }
        .abi_encode()
        .into();
        let hash_call = getTransactionHashCall {
            to: self.sign_message_lib,
            value: U256::ZERO,
            data: data.clone(),
            operation: 1,
            safeTxGas: U256::ZERO,
            baseGas: U256::ZERO,
            gasPrice: U256::ZERO,
            gasToken: Address::ZERO,
            refundReceiver: Address::ZERO,
            nonce: U256::ZERO,
        };
        let output = client
            .call(
                "getTransactionHash",
                safe,
                hash_call.abi_encode().into(),
                None,
            )
            .await?;
        let transaction_hash = getTransactionHashCall::abi_decode_returns(&output)?;
        let signatures = concatenated_signatures(signers, transaction_hash).await?;
        let exec = execTransactionCall {
            to: self.sign_message_lib,
            value: U256::ZERO,
            data,
            operation: 1,
            safeTxGas: U256::ZERO,
            baseGas: U256::ZERO,
            gasPrice: U256::ZERO,
            gasToken: Address::ZERO,
            refundReceiver: Address::ZERO,
            signatures: signatures.into(),
        };
        send(anvil, safe, &exec.abi_encode())
    }
}

/// The EIP-712 hash an owner signs for `message` in the Safe{Core} SDK: `SafeMessage{message:
/// hashSafeMessage(message)}`, where `hashSafeMessage` of a string is its EIP-191 hash, over the
/// domain `{chainId, verifyingContract: safe}` of Safe ≥ 1.3.0.
fn safe_message_hash(safe: Address, message: &str) -> B256 {
    let domain = Eip712Domain::new(None, None, Some(U256::from(CHAIN_ID)), Some(safe), None);
    SafeMessage {
        message: eip191_hash_message(message.as_bytes()).to_vec().into(),
    }
    .eip712_signing_hash(&domain)
}

/// The Safe signature of `message` by `signers`, as `EthSafeMessage.encodedSignatures()` returns
/// it; the hash is first checked against the Safe's own `getMessageHash`.
async fn safe_signature(
    client: &EvmClient,
    safe: Address,
    message: &str,
    signers: &[&PrivateKeySigner],
) -> Result<String> {
    let hash = safe_message_hash(safe, message);
    let call = getMessageHashCall {
        message: eip191_hash_message(message.as_bytes()).to_vec().into(),
    };
    let output = client
        .call("getMessageHash", safe, call.abi_encode().into(), None)
        .await?;
    ensure!(getMessageHashCall::abi_decode_returns(&output)? == hash);
    Ok(format!(
        "0x{}",
        hex::encode(concatenated_signatures(signers, hash).await?)
    ))
}

/// 65-byte ECDSA signatures of `hash` (`v` 27 or 28) in ascending signer order, as Safe's
/// `checkSignatures` requires.
async fn concatenated_signatures(signers: &[&PrivateKeySigner], hash: B256) -> Result<Vec<u8>> {
    let mut ordered = signers.to_vec();
    ordered.sort_by_key(|signer| signer.address());
    let mut bytes = Vec::new();
    for signer in ordered {
        bytes.extend_from_slice(&signer.sign_hash(&hash).await?.as_bytes());
    }
    Ok(bytes)
}

/// Sends raw calldata from the Anvil deployer.
fn send(anvil: &Anvil, to: Address, calldata: &[u8]) -> Result<()> {
    run_checked(
        "cast",
        &[
            "send",
            "--rpc-url",
            &anvil.rpc_url,
            "--private-key",
            ANVIL_PRIVATE_KEY,
            &format!("{to:#x}"),
            &format!("0x{}", hex::encode(calldata)),
        ],
        None,
    )?;
    Ok(())
}

/// Runtime code without the CBOR metadata solc appends to it and to every creation code it embeds
/// (`a2 64 "ipfs" 58 22 <34 bytes> 64 "solc" 43 <3 bytes> 00 33`).
fn strip_solidity_metadata(code: &[u8]) -> Vec<u8> {
    const PREFIX: &[u8] = &[0xa2, 0x64, b'i', b'p', b'f', b's', 0x58, 0x22];
    const LENGTH: usize = 53;
    let mut stripped = Vec::with_capacity(code.len());
    let mut rest = code;
    while let Some(start) = rest
        .windows(PREFIX.len())
        .position(|window| window == PREFIX)
    {
        let end = start + LENGTH;
        if rest.len() < end || rest[end - 2..end] != [0x00, 0x33] {
            stripped.extend_from_slice(&rest[..start + PREFIX.len()]);
            rest = &rest[start + PREFIX.len()..];
            continue;
        }
        stripped.extend_from_slice(&rest[..start]);
        rest = &rest[end..];
    }
    stripped.extend_from_slice(rest);
    stripped
}

async fn sign(signer: &PrivateKeySigner, message: &str) -> Result<String> {
    let signature = signer.sign_message(message.as_bytes()).await?;
    Ok(format!("0x{}", hex::encode(signature.as_bytes())))
}

enum Contracts {
    /// No contract is deployed anywhere.
    None,
    /// Anvil's chain, with its test route.
    Anvil(Arc<dyn ContractSignatures>),
}

struct Fixture {
    api: Api,
    pool: sqlx::PgPool,
    routes: Vec<RouteFile>,
    account: db::Account,
    live: Merchant,
    test: Merchant,
}

impl Fixture {
    async fn new(pool: &sqlx::PgPool, contracts: Contracts) -> Result<Self> {
        seed::initialize_dual_chain(pool, 1).await?;
        let account = seed::create_account(
            pool,
            &NewAccount::named("merchant").with_webhook("https://merchant.test/webhooks"),
        )
        .await?;
        // Two endpoints, live and test, that subscribe to deposits only: account security events
        // reach them anyway.
        sql::execute_for(
            pool,
            "INSERT INTO webhook_endpoints (id, account_id, livemode, url) \
             VALUES (gen_random_uuid(), $1, false, 'https://merchant.test/test-webhooks')",
            account.id,
        )
        .await?;
        sql::execute_for(
            pool,
            "UPDATE webhook_endpoints SET enabled_events = ARRAY['deposit.credited'] \
             WHERE account_id = $1",
            account.id,
        )
        .await?;
        let live_key = seed::create_api_key(pool, account.id, true).await?;
        let test_key = seed::create_api_key(pool, account.id, false).await?;
        let mut routes = vec![
            routes::pha(),
            routes::named("phala-cloud-optimism-pha-usd", OTHER_CHAIN, true),
            routes::named("phala-cloud-sepolia-pha", SEPOLIA, false),
        ];
        let contracts: Arc<dyn ContractSignatures> = match contracts {
            Contracts::None => Arc::new(NoContracts),
            Contracts::Anvil(contracts) => {
                routes.push(routes::named("anvil-pha", CHAIN_ID, false));
                contracts
            }
        };
        // Two-decimal tokens at 1 USD, so a quote of 100 cents is 1 token, 100 atomic units.
        for route in &mut routes {
            let spread = route.merchant.quote_spread_bps;
            *route = routes::in_cents(route.clone());
            route.merchant.quote_spread_bps = spread;
        }
        for route in &routes {
            seed::initialize_dual_chain(pool, route.chain.chain_id).await?;
        }
        let route_set = RouteSet::new(routes.clone()).map_err(anyhow::Error::msg)?;
        for livemode in [false, true] {
            seed::accept_all(pool, account.id, livemode, &route_set).await?;
        }
        let api = Api::new(AppState {
            rate_lock_quotes: Arc::new(DOLLAR_QUOTE),
            screening: Arc::new(CLEAR),
            contract_signatures: contracts,
            ..api::state(pool, Arc::new(route_set))
        });
        Ok(Self {
            pool: pool.clone(),
            routes,
            account,
            live: api.merchant(&live_key),
            test: api.merchant(&test_key),
            api,
        })
    }

    fn route_set(&self) -> Result<RouteSet> {
        RouteSet::new(self.routes.clone()).map_err(anyhow::Error::msg)
    }

    /// The caller of another live account.
    async fn other_account(&self) -> Result<Merchant> {
        let other = seed::create_account(&self.pool, &NewAccount::named("other")).await?;
        let key = seed::create_api_key(&self.pool, other.id, true).await?;
        Ok(self.api.merchant(&key))
    }

    /// Records a confirmed, valued deposit of 1 token to `quote`'s address, as the scanner and
    /// the confirm step would; `number` makes its transaction unique.
    async fn confirmed_deposit(&self, quote: &Value, number: u8) -> Result<uuid::Uuid> {
        let address_id: uuid::Uuid = sql::value_for(
            &self.pool,
            "SELECT id FROM addresses WHERE address = $1",
            quote["address"].as_str().context("address")?,
        )
        .await?;
        let deposit = db::NewDeposit {
            amount_atomic: atomic(1),
            state: topup_core::deposit::DepositState::Confirmed,
            ..seed::new_deposit(address_id, number)
        };
        let id = topup_core::identity::deposit_id(1, deposit.tx_hash, 0);
        seed::insert_deposit(&self.pool, &deposit).await?;
        sql::execute_for(
            &self.pool,
            "UPDATE deposits SET valuation_at = now(), price_scaled = 100000000, \
             price_source = 'spot', credit_minor = 100 WHERE id = $1",
            id,
        )
        .await?;
        Ok(id)
    }

    /// The screen step of the fixture's Ethereum route, with every payer clear.
    fn screen_step(&self) -> Result<ScreenStep> {
        let route = self.routes.first().context("route")?;
        Ok(ScreenStep::new(
            self.pool.clone(),
            [ScreenRoute::new(
                route.clone(),
                Arc::new(Sanctions(SanctionsVerdict::Clear)),
            )],
        )?)
    }

    /// The account, mode, and object type of each recorded event of `event_type`.
    async fn events(&self, event_type: &str) -> Result<Vec<(uuid::Uuid, bool, String)>> {
        Ok(sqlx::query_as(
            "SELECT account_id, livemode, object_type FROM events WHERE type = $1 ORDER BY created",
        )
        .bind(event_type)
        .fetch_all(&self.pool)
        .await?)
    }

    /// The `data` of each `event_type` event, oldest first.
    async fn event_data(&self, event_type: &str) -> Result<Vec<Value>> {
        Ok(
            sqlx::query_scalar("SELECT data FROM events WHERE type = $1 ORDER BY created, id")
                .bind(event_type)
                .fetch_all(&self.pool)
                .await?,
        )
    }

    /// Deliveries of `event_type` events, each to the endpoint of its own mode.
    async fn deliveries(&self, event_type: &str) -> Result<i64> {
        sql::value_for(
            &self.pool,
            "SELECT count(*) FROM webhook_deliveries AS delivery \
             JOIN events AS event ON event.id = delivery.event_id \
             JOIN webhook_endpoints AS endpoint ON endpoint.id = delivery.endpoint_id \
             WHERE event.type = $1 AND endpoint.livemode = event.livemode",
            event_type,
        )
        .await
    }
}

async fn request_challenge(merchant: &Merchant, chain_id: u64, address: Address) -> Result<Value> {
    let challenge = merchant
        .post(
            "/v1/treasuries/challenge",
            &json!({"chain_id": chain_id, "address": format!("{address:#x}")}),
        )
        .await?
        .ok()?;
    ensure!(challenge["object"] == "treasury_challenge");
    Ok(challenge)
}

/// The error of a proof refused with `code` for its parameter `param`.
#[track_caller]
fn refused(answer: Answer, code: &str, param: &str) -> Result<Value> {
    let error = answer.refused(StatusCode::BAD_REQUEST, code)?;
    ensure!(error["param"] == param, "{error}");
    Ok(error)
}

async fn submit(
    merchant: &Merchant,
    chain_id: u64,
    message: &str,
    signature: &str,
) -> Result<Answer> {
    merchant
        .post(
            "/v1/treasuries",
            &json!({"chain_id": chain_id, "message": message, "signature": signature}),
        )
        .await
}

/// Proves `signer` as the treasury of `chain_id` in the merchant's mode.
async fn prove(merchant: &Merchant, chain_id: u64, signer: &PrivateKeySigner) -> Result<Answer> {
    let challenge = request_challenge(merchant, chain_id, signer.address()).await?;
    let message = challenge["message"].as_str().context("message")?;
    let signature = sign(signer, message).await?;
    submit(merchant, chain_id, message, &signature).await
}

async fn request_quote(merchant: &Merchant, chain_id: u64) -> Result<Answer> {
    merchant
        .post(
            "/v1/quotes",
            &json!({"client_reference_id": "team-1", "amount": 100, "currency": "usd",
                    "chain_id": chain_id, "asset": "pha"}),
        )
        .await
}

/// The customer's deposit address, without the `client_secret` each create issues anew.
async fn deposit_address(merchant: &Merchant, customer: &str) -> Result<Value> {
    let mut address = merchant
        .post(
            "/v1/deposit_addresses",
            &json!({"client_reference_id": customer}),
        )
        .await?
        .ok()?;
    address
        .as_object_mut()
        .and_then(|object| object.remove("client_secret"))
        .context("client_secret")?;
    Ok(address)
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

/// Screening that lists the given addresses.
struct Listed(Vec<Address>);

#[async_trait]
impl DestinationScreener for Listed {
    async fn screen(&self, _route: &RouteFile, address: Address) -> DestinationScreening {
        if self.0.contains(&address) {
            DestinationScreening::Sanctioned
        } else {
            DestinationScreening::Clear
        }
    }
}

struct NoContracts;

#[async_trait]
impl ContractSignatures for NoContracts {
    async fn has_code(&self, _: u64, _: Address) -> bool {
        false
    }

    async fn verify(&self, _: u64, _: Address, _: B256, _: Bytes) -> ContractAnswer {
        ContractAnswer::NotDeployed
    }
}

#[tokio::test]
async fn activated_list_rescreens_current_and_pending_before_timelock() -> Result<()> {
    with_database(async |db| {
        let pool = &db.app_pool;
        let fixture = Fixture::new(pool, Contracts::None).await?;
        let first = PrivateKeySigner::random();
        let next = PrivateKeySigner::random();
        prove(&fixture.live, 1, &first).await?;
        let pending = prove(&fixture.live, 1, &next).await?.ok()?;
        ensure!(pending["status"] == "pending");
        seed::sanctions_list(pool, &[first.address(), next.address()]).await?;
        let routes = fixture.route_set()?;
        let screener = topup::sanctions::ListScreener::new(
            pool.clone(),
            std::time::Duration::from_secs(86400),
        );
        topup::sanctions::rescreen(pool, &routes, &screener).await?;
        let canceled = fixture
            .live
            .get(&format!(
                "/v1/treasuries/{}",
                pending["id"].as_str().unwrap()
            ))
            .await?
            .ok()?;
        ensure!(
            canceled["status"] == "canceled" && canceled["cancellation_reason"] == "sanctioned"
        );
        let scopes: Vec<String> = sql::value_for(
            pool,
            "SELECT paused_scopes FROM accounts WHERE id=$1",
            fixture.account.id,
        )
        .await?;
        ensure!(scopes.contains(&"quotes".to_owned()) && scopes.contains(&"settlement".to_owned()));
        ensure!(fixture.events("treasury.canceled").await?.len() == 1);
        Ok(())
    })
    .await
}

/// A contract that approved every signature until a signer was removed in block 200, as both
/// providers answer it; `finalized` is their finalized head, `None` when it cannot be read.
async fn contract_with_a_removed_signer(
    pool: &sqlx::PgPool,
    finalized: Option<u64>,
) -> (EvmContractSignatures, [RpcFixture; 2]) {
    let block_hash = |number: u64| B256::from(U256::from(number));
    let provider = async |id| {
        test_rpc::rpc(id, move |request| match request["method"].as_str() {
            Some("eth_getBlockByNumber") => {
                let number = match request["params"][0].as_str() {
                    Some("finalized") => finalized,
                    number => number.and_then(|number| {
                        u64::from_str_radix(number.strip_prefix("0x")?, 16).ok()
                    }),
                };
                number.map_or(Value::Null, |number| rpc_block(number, 0))
            }
            Some("eth_getCode") => json!("0x01"),
            Some("eth_call") => {
                let approved = request["params"][1]["blockHash"] == json!(block_hash(100));
                let magic = if approved { "1626ba7e" } else { "ffffffff" };
                json!(format!("0x{magic}{}", "00".repeat(28)))
            }
            method => panic!("unexpected {method:?}"),
        })
        .await
    };
    let providers = [provider("proof-a").await, provider("proof-b").await];
    let clients = providers.each_ref().map(|provider| provider.client.clone());
    let contracts = EvmContractSignatures::new(pool.clone(), BTreeMap::from([(1, clients)]));
    (contracts, providers)
}

/// A proof is checked at the providers' current finalized block, not at the stored checkpoint,
/// which stays behind while finalized heads cannot be read.
#[tokio::test]
async fn a_contract_proof_is_refused_unless_it_holds_at_a_current_finalized_block() -> Result<()> {
    with_database(async |database| {
        let pool = &database.app_pool;
        seed::initialize_dual_chain(pool, 1).await?;
        seed::checkpoint(pool, 1, 100, Utc::now()).await?;
        for (finalized, expected) in [
            (Some(100), ContractAnswer::Valid),
            (None, ContractAnswer::Unavailable),
            (Some(200), ContractAnswer::Invalid),
        ] {
            let (contracts, _providers) = contract_with_a_removed_signer(pool, finalized).await;
            let answer = contracts
                .verify(1, Address::repeat_byte(5), B256::ZERO, Bytes::new())
                .await;
            ensure!(answer == expected, "{finalized:?}: {answer:?}");
        }
        Ok(())
    })
    .await
}

/// One change that cannot apply, on a frozen chain, does not hold back later ones; the pass still
/// reports it, and applies it once the chain is lifted.
#[tokio::test]
async fn a_due_change_on_a_frozen_chain_does_not_hold_back_later_changes() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let routes = fixture.route_set()?;
        let now = Utc::now();
        let schedule = async |chain, seconds| {
            seed::schedule_treasury(
                &fixture.pool,
                fixture.account.id,
                true,
                chain,
                PrivateKeySigner::random().address(),
                now - Duration::seconds(seconds),
            )
            .await
        };
        let frozen = schedule(OTHER_CHAIN, 20).await?;
        let later = schedule(1, 10).await?;
        db::chain_reads::freeze(&fixture.pool, OTHER_CHAIN, "custody_balance").await?;

        let pass = apply_due(&fixture.pool, &routes, &CLEAR, now).await;
        ensure!(pass.is_err(), "the pass must report the frozen change");
        ensure!(applied(&fixture.pool).await? == vec![later]);

        sql::execute(&fixture.pool, "DELETE FROM reconciliation_blocks").await?;
        ensure!(apply_due(&fixture.pool, &routes, &CLEAR, now).await? == 1);
        ensure!(applied(&fixture.pool).await?.contains(&frozen));
        Ok(())
    })
    .await
}

/// Schedules a change on each of a hundred chains without a route, whose treasuries nothing can
/// screen, and then one on chain 1; all are due at `now`. Returns the last.
async fn schedule_after_unscreenable(
    fixture: &Fixture,
    now: chrono::DateTime<Utc>,
) -> Result<uuid::Uuid> {
    let schedule = async |chain, due| {
        let address = PrivateKeySigner::random().address();
        seed::schedule_treasury(&fixture.pool, fixture.account.id, true, chain, address, due).await
    };
    for chain in 1_000..1_100 {
        schedule(chain, now - Duration::hours(1)).await?;
    }
    Ok(schedule(1, now).await?)
}

#[tokio::test]
async fn due_changes_that_cannot_be_screened_do_not_hold_back_later_changes() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let now = Utc::now();
        let screenable = schedule_after_unscreenable(&fixture, now).await?;
        ensure!(apply_due(&fixture.pool, &fixture.route_set()?, &CLEAR, now).await? == 1);
        ensure!(applied(&fixture.pool).await? == vec![screenable]);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn treasuries_that_cannot_be_screened_do_not_use_up_the_daily_screening() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let now = Utc::now();
        schedule_after_unscreenable(&fixture, now).await?;
        sql::execute(
            &fixture.pool,
            "UPDATE treasuries SET applied_at = now(), \
             screened_at = CASE WHEN chain_id = 1 THEN now() ELSE now() - interval '1 hour' END",
        )
        .await?;
        let day = now + RESCREEN_INTERVAL + Duration::minutes(1);
        let routes = fixture.route_set()?;
        ensure!(
            rescreen_due(&fixture.pool, &routes, &CLEAR, day)
                .await?
                .clear
                == 1
        );
        Ok(())
    })
    .await
}

/// Cannot tell about one address; every other one is on the list.
struct UnsureOf(Address);

#[async_trait]
impl DestinationScreener for UnsureOf {
    async fn screen(&self, _route: &RouteFile, address: Address) -> DestinationScreening {
        if address == self.0 {
            DestinationScreening::Unavailable
        } else {
            DestinationScreening::Sanctioned
        }
    }
}

/// A new list still cancels every pending change it names when one of them, whichever comes first,
/// cannot be screened; the refresh reports that it is incomplete, and is tried again.
#[tokio::test]
async fn a_pending_change_that_cannot_be_screened_does_not_shield_the_others() -> Result<()> {
    with_database(async |database| {
        let fixture = Fixture::new(&database.app_pool, Contracts::None).await?;
        let pool = &fixture.pool;
        let routes = fixture.route_set()?;
        let due = Utc::now() + TIME_LOCK;
        let mut changes = Vec::new();
        for chain in [1, OTHER_CHAIN] {
            let address = PrivateKeySigner::random().address();
            let account = fixture.account.id;
            let id = seed::schedule_treasury(pool, account, true, chain, address, due).await?;
            changes.push((id, address));
        }
        // The pass goes in id order.
        changes.sort();
        let screening = UnsureOf(changes[0].1);
        ensure!(
            topup::sanctions::rescreen(pool, &routes, &screening)
                .await
                .is_err()
        );
        let canceled: Vec<uuid::Uuid> =
            sqlx::query_scalar("SELECT id FROM treasuries WHERE canceled_at IS NOT NULL")
                .fetch_all(pool)
                .await?;
        ensure!(canceled == vec![changes[1].0], "{canceled:?}");
        Ok(())
    })
    .await
}

async fn applied(pool: &sqlx::PgPool) -> Result<Vec<uuid::Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT id FROM treasuries WHERE applied_at IS NOT NULL")
            .fetch_all(pool)
            .await?,
    )
}
