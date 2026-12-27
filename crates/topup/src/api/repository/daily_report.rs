//! The operator's daily finance report.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use topup_core::route::RouteFile;
use uuid::Uuid;

use super::{ReconciliationBlockRow, count_u64};
use crate::api::error::ApiError;
use crate::api::models::{DailyReportResponse, FailingWebhookEndpoint, RouteDailyReport};

/// Computes the daily finance report entirely from persisted integer values.
pub async fn daily_report(
    pool: &PgPool,
    routes: &[RouteFile],
    generated_at: DateTime<Utc>,
    failing_for_hours: u32,
) -> Result<DailyReportResponse, ApiError> {
    let mut reports = BTreeMap::<String, RouteDailyReport>::new();
    for route in routes {
        reports
            .entry(route.route.clone())
            .or_insert_with(|| empty_route_report(route));
    }
    for row in
        sqlx::query("SELECT DISTINCT chain_id, asset_contract FROM deposits WHERE route IS NULL")
            .fetch_all(pool)
            .await?
    {
        let chain_id = count_u64(row.try_get("chain_id")?)?;
        let asset_contract: String = row.try_get("asset_contract")?;
        let key = unrouted_key(chain_id, &asset_contract);
        reports
            .entry(key.clone())
            .or_insert_with(|| empty_unrouted_report(key, chain_id, asset_contract));
    }

    for row in sqlx::query(
        r#"
        SELECT COALESCE(route, 'unrouted:' || chain_id::text || ':' || asset_contract) AS report_key,
               state, count(*)::bigint AS count
        FROM deposits
        GROUP BY report_key, state
        "#,
    )
    .fetch_all(pool)
    .await?
    {
        let route: String = row.try_get("report_key")?;
        let state: String = row.try_get("state")?;
        let count = count_u64(row.try_get("count")?)?;
        if let Some(report) = reports.get_mut(&route) {
            report.deposits_by_state.insert(state, count);
        }
    }

    for row in sqlx::query(
        r#"
        WITH incoming AS (
            SELECT chain_id, asset_contract AS token, amount_atomic
            FROM deposits
            WHERE state <> 'reversed'
            UNION ALL
            SELECT chain_id, token, amount_atomic FROM ignored_transfer_totals
        ), held AS (
            SELECT chain_id, token, sum(amount_atomic) AS deposited
            FROM incoming GROUP BY chain_id, token
        ), swept AS (
            SELECT chain_id, token, sum(amount_atomic) AS flushed
            FROM flushed
            GROUP BY chain_id, token
        )
        SELECT held.chain_id, held.token,
               GREATEST(held.deposited - COALESCE(swept.flushed, 0), 0)::text AS amount
        FROM held
        LEFT JOIN swept
            ON swept.chain_id = held.chain_id AND swept.token = held.token
        "#,
    )
    .fetch_all(pool)
    .await?
    {
        let chain = count_u64(row.try_get("chain_id")?)?;
        let token: String = row.try_get("token")?;
        // A token can have ignored funds before its first route. Attribute its whole balance
        // to the loaded route, or one unrouted key, so sweeps are subtracted only once.
        let report = match routes
            .iter()
            .filter(|route| {
                route.chain.chain_id == chain && format!("{:#x}", route.asset.contract) == token
            })
            .max_by_key(|route| route.version)
        {
            Some(route) => reports
                .entry(route.route.clone())
                .or_insert_with(|| empty_route_report(route)),
            None => {
                let key = unrouted_key(chain, &token);
                reports
                    .entry(key.clone())
                    .or_insert_with(|| empty_unrouted_report(key, chain, token))
            }
        };
        report.unflushed_balance_atomic = row.try_get("amount")?;
    }

    for row in sqlx::query(
        r#"
        SELECT route, COALESCE(sum(amount_atomic), 0)::text AS amount
        FROM quotes
        WHERE consumed_by IS NULL AND expires_at > $1
        GROUP BY route
        "#,
    )
    .bind(generated_at)
    .fetch_all(pool)
    .await?
    {
        let route: String = row.try_get("route")?;
        if let Some(report) = reports.get_mut(&route) {
            report.open_rate_lock_exposure_atomic = row.try_get("amount")?;
        }
    }

    for row in sqlx::query(
        r#"
        WITH succeeded AS (
            SELECT deposit_id, sum(amount_atomic) AS amount
            FROM refunds
            WHERE status = 'succeeded'
            GROUP BY deposit_id
        )
        SELECT COALESCE(
                   deposit.route,
                   'unrouted:' || deposit.chain_id::text || ':' || deposit.asset_contract
               ) AS report_key,
               COALESCE(sum(GREATEST(deposit.amount_atomic - COALESCE(succeeded.amount, 0), 0)), 0)::text AS amount
        FROM deposits AS deposit
        LEFT JOIN succeeded ON succeeded.deposit_id = deposit.id
        WHERE deposit.state = 'rejected'
        GROUP BY report_key
        "#,
    )
    .fetch_all(pool)
    .await?
    {
        let route: String = row.try_get("report_key")?;
        if let Some(report) = reports.get_mut(&route) {
            report.rejected_holds_atomic = row.try_get("amount")?;
        }
    }

    for row in sqlx::query(
        r#"
        SELECT COALESCE(
                   deposit.route,
                   'unrouted:' || deposit.chain_id::text || ':' || deposit.asset_contract
               ) AS report_key,
               count(DISTINCT event.id)::bigint AS count,
               COALESCE(
                   max(extract(epoch FROM ($1 - event.created)))::bigint, 0
               ) AS max_age_seconds
        FROM events AS event
        JOIN webhook_deliveries AS delivery ON delivery.event_id = event.id
        JOIN deposits AS deposit ON deposit.id = event.object_id
        WHERE event.type = 'deposit.credited' AND delivery.delivered_at IS NULL
        GROUP BY report_key
        "#,
    )
    .bind(generated_at)
    .fetch_all(pool)
    .await?
    {
        let route: String = row.try_get("report_key")?;
        let count = count_u64(row.try_get("count")?)?;
        let max_age = count_u64(row.try_get::<i64, _>("max_age_seconds")?.max(0))?;
        if let Some(report) = reports.get_mut(&route) {
            report.credited_undelivered = count;
            report.credited_undelivered_max_age_seconds = max_age;
        }
    }

    for row in sqlx::query(
        r#"
        SELECT COALESCE(
                   deposit.route,
                   'unrouted:' || deposit.chain_id::text || ':' || deposit.asset_contract
               ) AS report_key,
               refund.status, count(*)::bigint AS count
        FROM refunds AS refund
        JOIN deposits AS deposit ON deposit.id = refund.deposit_id
        GROUP BY report_key, refund.status
        "#,
    )
    .fetch_all(pool)
    .await?
    {
        let route: String = row.try_get("report_key")?;
        let status: String = row.try_get("status")?;
        let count = count_u64(row.try_get("count")?)?;
        if let Some(report) = reports.get_mut(&route) {
            report.refunds_by_status.insert(status, count);
        }
    }

    for row in sqlx::query(
        r#"
        SELECT COALESCE(
                   deposit.route,
                   'unrouted:' || deposit.chain_id::text || ':' || deposit.asset_contract
               ) AS report_key,
               deposit.state,
               max(GREATEST(
                   0,
                   floor(extract(epoch FROM ($1 - COALESCE(state_entry.entered_at, deposit.created_at))))
               ))::bigint AS age_seconds
        FROM deposits AS deposit
        LEFT JOIN LATERAL (
            SELECT max(transition.created_at) AS entered_at
            FROM transitions AS transition
            WHERE transition.deposit_id = deposit.id
              AND transition.to_state = deposit.state
              AND transition.from_state <> transition.to_state
        ) AS state_entry ON true
        GROUP BY report_key, deposit.state
        "#,
    )
    .bind(generated_at)
    .fetch_all(pool)
    .await?
    {
        let route: String = row.try_get("report_key")?;
        let state: String = row.try_get("state")?;
        let age = count_u64(row.try_get("age_seconds")?)?;
        if let Some(report) = reports.get_mut(&route) {
            report.age_in_state_max_seconds.insert(state, age);
        }
    }

    let exposure_minor = sqlx::query_scalar(
        r#"
        SELECT COALESCE(sum(credit_minor), 0)::text
        FROM quotes
        WHERE status = 'open' AND exposure_reserved
        "#,
    )
    .fetch_one(pool)
    .await?;

    let reconciliation_blocks = sqlx::query_as::<_, ReconciliationBlockRow>(
        r#"
        SELECT block_key, scope, chain_id, address_id, check_name, reason, created_at
        FROM reconciliation_blocks
        ORDER BY block_key
        "#,
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(TryInto::try_into)
    .collect::<Result<_, _>>()?;

    let failing_webhook_endpoints =
        failing_webhook_endpoints(pool, generated_at, failing_for_hours).await?;

    Ok(DailyReportResponse {
        sanctions_snapshot: crate::sanctions::active(pool).await?,
        sanctions_manual_entries: sqlx::query_scalar(
            "SELECT count(*) FROM sanctions_manual_entries WHERE removed_at IS NULL",
        )
        .fetch_one(pool)
        .await?,
        generated_at,
        exposure_minor,
        routes: reports.into_values().collect(),
        reconciliation: None,
        reconciliation_blocks,
        failing_for_hours,
        failing_webhook_endpoints,
    })
}

/// Enabled webhook endpoints of every account whose oldest undelivered event is older than
/// `hours` at `at`, oldest first: deliveries are retried until delivered and never given up on, so
/// such an endpoint has failed for that long and its merchant has not fixed it (platform health).
async fn failing_webhook_endpoints(
    pool: &PgPool,
    at: DateTime<Utc>,
    hours: u32,
) -> Result<Vec<FailingWebhookEndpoint>, ApiError> {
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            String,
            bool,
            String,
            i64,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<i32>,
        ),
    >(
        r#"
        SELECT endpoint.id, account.public_id, endpoint.livemode, endpoint.url,
               count(*)::bigint, min(event.created), endpoint.last_attempt_at,
               endpoint.last_attempt_status
        FROM webhook_deliveries AS delivery
        JOIN webhook_endpoints AS endpoint ON endpoint.id = delivery.endpoint_id
        JOIN events AS event ON event.id = delivery.event_id
        JOIN accounts AS account ON account.id = endpoint.account_id
        WHERE delivery.delivered_at IS NULL AND delivery.failed_at IS NULL
          AND delivery.url IS NULL
          AND endpoint.status = 'enabled' AND endpoint.deleted_at IS NULL
        GROUP BY endpoint.id, account.public_id
        HAVING min(event.created) < $1 - make_interval(hours => $2)
        ORDER BY min(event.created), endpoint.id
        "#,
    )
    .bind(at)
    .bind(i32::try_from(hours).map_err(|_| ApiError::internal())?)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, account, livemode, url, pending, oldest, last_attempt_at, status)| {
                FailingWebhookEndpoint {
                    id: crate::ids::format(crate::ids::WEBHOOK_ENDPOINT, id),
                    account,
                    livemode,
                    url,
                    pending_deliveries: pending,
                    oldest_pending_at: oldest,
                    last_attempt_at,
                    last_attempt_status: status.and_then(|status| u16::try_from(status).ok()),
                }
            },
        )
        .collect())
}

fn empty_route_report(route: &RouteFile) -> RouteDailyReport {
    RouteDailyReport {
        route: route.route.clone(),
        chain_id: route.chain.chain_id,
        asset_contract: format!("{:#x}", route.asset.contract),
        unflushed_balance_atomic: "0".to_owned(),
        open_rate_lock_exposure_atomic: "0".to_owned(),
        rejected_holds_atomic: "0".to_owned(),
        deposits_by_state: zero_counts(&[
            "detected",
            "confirmed",
            "credited",
            "swept",
            "rejected",
            "reversed",
        ]),
        credited_undelivered: 0,
        credited_undelivered_max_age_seconds: 0,
        refunds_by_status: zero_counts(&["pending", "succeeded", "failed", "canceled"]),
        age_in_state_max_seconds: zero_counts(&[
            "detected",
            "confirmed",
            "credited",
            "swept",
            "rejected",
        ]),
    }
}

fn empty_unrouted_report(route: String, chain_id: u64, asset_contract: String) -> RouteDailyReport {
    RouteDailyReport {
        route,
        chain_id,
        asset_contract,
        unflushed_balance_atomic: "0".to_owned(),
        open_rate_lock_exposure_atomic: "0".to_owned(),
        rejected_holds_atomic: "0".to_owned(),
        deposits_by_state: zero_counts(&[
            "detected",
            "confirmed",
            "credited",
            "swept",
            "rejected",
            "reversed",
        ]),
        credited_undelivered: 0,
        credited_undelivered_max_age_seconds: 0,
        refunds_by_status: zero_counts(&["pending", "succeeded", "failed", "canceled"]),
        age_in_state_max_seconds: zero_counts(&[
            "detected",
            "confirmed",
            "credited",
            "swept",
            "rejected",
        ]),
    }
}

fn unrouted_key(chain_id: u64, asset_contract: &str) -> String {
    format!("unrouted:{chain_id}:{asset_contract}")
}

fn zero_counts(codes: &[&str]) -> BTreeMap<String, u64> {
    codes.iter().map(|code| ((*code).to_owned(), 0)).collect()
}
