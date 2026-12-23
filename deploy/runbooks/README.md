# Operations runbooks

Each runbook starts from the [alerts API](#manage-alerts), an existing Sentry alert, or a Crons monitor ([deploy/README.md, "Sentry"](../README.md#sentry))
and works only through the surfaces a production CVM offers: it has no SSH, no logs, and no
database access. Run `make runbook-check` after editing a runbook: it checks every `topup` command
against the CLI and every API path against `crates/topup/openapi.json` and
`crates/topup/openapi.admin.json`.

## Surfaces

| Surface | What it shows or does |
|---|---|
| Sentry | the issue: its `alert` tag and grouping tags (`route`, `state`, `check`, `chain_id`, `scope`, `id`), a `runbook` link, and the log line's fields (for example `deposit_id`, or a finding's `subjects`, `expected`, `observed`); at most one event per issue every 10 minutes. Crons monitors for every loop. Phala's pilot disables Sentry Uptime per the owner's decision; [manual `pilot_watch`](production-launch.md#11-pilot-caps-monitoring-and-stop-actions) checks external `/healthz` on the accepted cadence |
| Daily report, admin-signed `GET /v1/admin/reports/daily` | per route: `deposits_by_state`, `age_in_state_max_seconds`, `refunds_by_status`, `credited_undelivered` and `credited_undelivered_max_age_seconds` (credited deposits whose `deposit.credited` is not delivered yet), `unflushed_balance_atomic` (what forwarders still hold for merchants to sweep), `open_rate_lock_exposure_atomic`, and `rejected_holds_atomic`; globally `sanctions_manual_entries` (active supplement count; signed `GET /v1/admin/sanctions/manual` lists their evidence), `sanctions_snapshot` (publication, SHA-256 and verified time), `exposure_minor`, the last reconciliation round's `failed_checks`, the active `reconciliation_blocks` (`block_key`, `scope`, `check`, `reason`), and `failing_webhook_endpoints`: every enabled endpoint of any account whose oldest undelivered event is older than `failing_for_hours` (default 24; `?failing_for_hours=` 1 to 720), with its `account`, `livemode`, `url`, `pending_deliveries`, `oldest_pending_at`, and `last_attempt_status` ([outbox backlog](outbox-backlog.md)) |
| Deposit view, admin-signed `GET /v1/admin/deposits/{id}` (`dep_…`) | the deposit as its account sees it, with `admin`: the processing `state`, route, transition timeline (each step's evidence), and webhook `events` (`id`, `type`, `delivered_at`). The merchant finds deposits with its own `GET /v1/deposits?tx_hash=…` or `?client_reference_id=…` |
| Attestation, `GET /v1/attestation?nonce=`, with an account's API key | that account's webhook keys in the key's mode ([verification](../README.md#attestation-ingress-and-egress)) |
| Chain | `cast` reads through both RPC providers: balances, nonces, receipts, `addressOf`, the factory's `Flushed` and `FlushFailed` logs |
| Admin actions, admin-signed | route and account `pause`/`resume` of the scopes `quotes`, `settlement`, `refunds`; a treasury's crediting `pause`/`resume`; a customer's `quotes` pause; deposit `nudge` (`dep_…`); account creation and update (`charges_enabled` for live access, `restricted`, `max_unfinalized_credit`, `contact`) and recovery keys ([deploy/README.md, "Account credentials"](../README.md#account-credentials)); reconciliation block `lift`; after a restore, the freeze's status and the reconciliation under `/v1/admin/restore` ([Reconciliation after a restore](restore.md)). Merchants manage their webhook endpoints and resend their events themselves |
| Phala Cloud, **HUMAN-ONLY** with the Environment's `PHALA_CLOUD_API_KEY` | `deploy/phala cvms restart "$TOPUP_CVM_ID"` (or `stop`), in the kit's directory (`deploy/phala` runs its locked CLI; `npm ci --prefix deploy/tools --ignore-scripts` once): the whole CVM, every container; state is in the database, so loops resume from it |

Database rows the API does not expose (reconciliation findings, `flushed` and `flush_failures`,
delivery attempts,
events not about a deposit, audit) and log lines other than the errors and alerts Sentry receives
are not observable in production. A restore-check instance ([RESTORE.md](../RESTORE.md)) serves
the same read API on a copy restored from backup and reports row counts and a full reconciliation
round's findings on its `/healthz`.

## Environment

Load values from the attested configuration and the admin's key store, never from chat or a
ticket. `BASE_URL` must be the service's `public_origin` (the Environment's `topup.yaml`; Phala's
instance: `https://pay-api.phala.com`, staging `https://pay-api-staging.phala.com`), or signatures
fail with `401`; `ADMIN_KEY_ID` is its `admin_key.id`, `admin/<Environment>-v1` unless rotated
([deploy/README.md, "Attested settings"](../README.md#attested-settings)).

```sh
export BASE_URL="https://pay-api-staging.phala.com"   # the Environment's public_origin
# The affected route, one of deploy/phala.md's "Staging routes" on staging; Base Sepolia's are
# CHAIN_ID=84532 with ankr-base-sepolia and infura-base-sepolia.
export ROUTE=phala-cloud-sepolia-pha-usd CHAIN_ID=11155111
export RPC_PROVIDER_A_URL=https://provider-a.example RPC_PROVIDER_B_URL=https://provider-b.example
export FACTORY=0x... IMPLEMENTATION=0x... TOKEN=0x... TREASURY=0x...
export ADMIN_KEY_FILE=admin.pem ADMIN_KEY_ID=admin/production-v1
# admin METHOD PATH [JSON BODY]: signs the exact body (single-use, valid five minutes) and sends it.
admin() {
  printf '%s' "${3:-}" > /tmp/topup-admin-body
  mapfile -t headers < <(deploy/runbooks/sign-admin-request.sh "$1" "$BASE_URL$2" \
    /tmp/topup-admin-body "$ADMIN_KEY_FILE" "$ADMIN_KEY_ID")
  curl --fail-with-body -sS -X "$1" -H 'content-type: application/json' \
    -H "${headers[0]}" -H "${headers[1]}" -H "${headers[2]}" \
    --data-binary @/tmp/topup-admin-body "$BASE_URL$2"
}
admin GET /v1/admin/reports/daily | jq
admin POST "/v1/admin/routes/$ROUTE/pause" '{"scopes":["settlement"]}'
```

A pause answers `200` with the route's `paused_scopes`; `resume` takes the same body. The service
sends no transactions, so no pause stops a sweep: anyone can call the factory's `flush`, and a
forwarder only ever pays its own treasury. Route config (providers, caps, thresholds) is attested:
changing it is a route PR and Deploy `upgrade` ([deploy/README.md, "Deploy"](../README.md#deploy)).

## Alert and symptom index

| Alert, monitor, or symptom | Runbook |
|---|---|
| `TopupSanctionsListStale`, `TopupSanctionsListVerifyFailed`, `TopupSanctionsRescreenFailed`, `TopupRefundDestinationSanctioned`, `topup-sanctions-refresh` | [Sanctions list](sanctions-list.md) |
| `TopupIgnoredTransferVolume`, `TopupRpcQuotaPressure`, `TopupRpcAccountingFailed`, `TopupDepositDailyLimit`, `TopupRpcEndpointUnavailable`, `TopupRpcAddressBackfillLag`, `TopupRpcCoverageLag`, `TopupRpcConfirmationProviderLag`, `TopupRpcConfirmationSlowStock`, `TopupRpcConfirmationSlowEntries`, `TopupRpcHotAddressBudget`, `TopupRpcIssuanceBudget`, `RpcHotAddressBudget`, `RpcIssuanceBudget`, `TopupRpcFreshQuoteBudgetExhausted`, `TopupRpcQuoteCheckBudgetExhausted`, `RpcFreshQuoteBudgetExhausted`, `RpcQuoteCheckBudgetExhausted`, `TopupRpcHintBudgetExhausted`, `TopupRpcPriceSnapshotBudgetExhausted`, `RpcEndpointUnavailable`, `RpcCoverageLag`, `RpcAddressBackfillLag`, `RpcPriceSnapshotBudgetExhausted`, `RpcInfuraQuotaPressure`, `RpcBlockpiQuotaPressure`, `RpcAnkrQuotaPressure` | [RPC health](rpc-health.md) |
| `TopupReconciliationMismatch` (`check:address_derivation` or `check:custody_balance`), `TopupContractCodeMismatch`, `TopupFinalizedCheckpointConflict`, `TopupUnverifiedEvidenceMismatch`, `400 chain_frozen` | [Chain frozen](chain-frozen.md) |
| `TopupReconciliationMismatch` (other `check`), `topup-reconciler` | [Reconciliation mismatch](reconciliation-mismatch.md) |
| `TopupCustodyOpeningUnavailable` | [Custody opening unavailable](rpc-health.md#custody-opening-unavailable) |
| `TopupCustodyCoverageIncomplete` | [Incomplete custody coverage](rpc-health.md#incomplete-custody-coverage) |
| `price-outage` (zero sources, disagreement, depeg, sequencer/grace, stuck valuation) | [Price outage](price-outage.md) |
| `TopupRpcDisagreement`, `RpcEvidenceDisagreement`, `TopupSanctionsHold`, `TopupDepositStateAgeExceeded` (`state:detected` or `state:confirmed`) | [Provider disagreement](provider-disagreement.md), then [Price outage](price-outage.md) |
| `TopupAddressCapacity`, `RpcAddressCapacityWarning`, `RpcAddressCapacityCritical`, `422 address_capacity_reached` | [Address capacity](address-capacity.md) |
| `TopupLockExposureNearCap`, `400 exposure_cap_exceeded` | [Lock exposure near cap](lock-exposure-near-cap.md) |
| `TopupLockExpiryFailing`, `topup-lock-expiry` | [Lock expiry worker failure](lock-expiry-worker-failure.md) |
| `topup-fast-scanner-<chain_id>`, `topup-coverage-scanner-<chain_id>` | [Scanner lag](scanner-lag.md) |
| `TopupHeartbeatStale`, `TopupTreasuryProgressAge`, `TopupCertificateExpiry`, `TopupCertificateProbeFailed`, `TopupBusinessProbeFailed` | [Business health](business-health.md) |
| `topup-backup`, `TopupBackupUnhealthy` | [Backup age](backup-age.md) |
| `TopupOutboxBacklog`, `TopupOutboxStalled`, `TopupOutboxInternalFailure`, `topup-outbox-test`, `topup-outbox-live`, `outbox delivery claim failed` or `outbox delivery failed`, daily report `credited_undelivered` or `failing_webhook_endpoints`, a merchant reports missing webhooks or credits | [Outbox backlog](outbox-backlog.md) |
| `TopupRefundProgressAge`, refund transaction unseen for 24 hours | [Pending refund transaction](rejected-funds-at-treasury.md#pending-refund-transaction-alert) |
| `TopupUnsupportedInflows`, rejected funds at the treasury | [Rejected funds at treasury](rejected-funds-at-treasury.md) |
| `TopupTreasurySanctioned`, a treasury on a sanctions list | [Treasury change, "Sanctioned treasury"](treasury-change.md#sanctioned-treasury) |
| `TopupDeliveredCreditSanctioned`, a credit delivered before a restore whose sender is now listed | [Reconciliation after a restore, "Sanctioned delivered credit"](restore.md#sanctioned-delivered-credit) |
| `TopupDepositReversed`, `TopupDepositPendingAfterReorg`, `TopupDepositReversalUnproven`, `TopupRpcUnresolvedDepositStock`, `TopupRpcUnresolvedDepositEntries`, `topup-finality-watch` | [Deposit reversed or pending after a reorg](deposit-reversed.md) |
| Merchant reports a secret key exposed or lost, or requests it did not make | [API key compromise and key recovery](api-key-compromise.md) |
| Unswept credited deposits, a `FlushFailed` target | Not a platform alert: the merchant sweeps with its own wallet, and a target whose transfer failed (a token or treasury refusing it) is the merchant's to resolve ([deploy/README.md, "Sweeping"](../README.md#sweeping)) |
| Database loss, restore drill | [RESTORE.md](../RESTORE.md) |
| Planned Phala Cloud → Base KMS application cutover | [Onchain KMS migration](onchain-kms-migration.md) |
| After a failed upgrade: mutations get `503 service_maintenance` | [Instance maintenance](instance-maintenance.md) |
| After a restore: merchants get `503 service_restoring`, `GET /v1/admin/restore` shows `frozen` | [Reconciliation after a restore](restore.md) |
| A merchant's refund stays `pending` or `failed` | Not a platform action: the merchant pays refunds from the treasury of the deposit's address and attaches the transaction with `POST /v1/refunds/{id}/mark_paid`; a `failed` refund's `failure_reason` says why ([integration guide, §3](../../docs/integration.md#3-refunds)) |
| A merchant's treasury change, or a pending `treasury.created` it did not request | [Treasury change](treasury-change.md) |
| A treasury reported compromised: hold its payments uncredited | [Treasury crediting pause](treasury-credit-pause.md) |
| Removing a route version or a chain's last route | [Route or chain retirement](route-retirement.md) |
| On a USDT route: a nonzero fee (`basisPointsRate`, `maximumFee`) or a `Params` event, a `FlushFailed` with an empty `reason`, a forwarder or treasury on Tether's blacklist | [USDT fee switch and blacklist](usdt-issuer-controls.md) |
| Payment sent on another EVM chain | [Wrong-network deposit](wrong-network-deposit.md) |
| Any customer-impacting incident | [Incident communication](incident-communication.md) |

## Exercise status

Operators record exercises for their own instance. Run `make runbook-check` to validate the
commands against the current CLI and OpenAPI; local payment scenarios are in the
[sandbox](../sandbox/README.md#scenarios). Contact verification, Safe operations, and publication
require human exercises.

Phala's historical exercise results and limitations are in the evidence for
[the local runbooks](https://github.com/Phala-Network/phala-pay/pull/59) and
[the full CVM restore drill](https://github.com/Phala-Network/phala-pay/pull/248).

## Manage alerts

Use the `admin` helper in [Environment](#environment), which signs each exact URL and body with
`sign-admin-request.sh` and the full admin key. Merchant and maintenance keys cannot manage alerts.

```sh
admin GET '/v1/admin/alerts?state=active&limit=100' | jq
admin GET '/v1/admin/alerts?state=all&name=TopupHeartbeatStale&limit=10' | jq
export ALERT_ID=al_0123456789abcdef0123456789abcdef
admin GET "/v1/admin/alerts/$ALERT_ID" | jq
admin POST "/v1/admin/alerts/$ALERT_ID/acknowledge" | jq
until=$(date -u -d '+1 hour' +%s)
admin POST "/v1/admin/alerts/$ALERT_ID/silence" "{\"until\":$until}" | jq
admin POST "/v1/admin/alerts/$ALERT_ID/unsilence" | jq
# Event-only legacy alerts: verify recovery using the linked runbook, then resolve explicitly.
admin POST "/v1/admin/alerts/$ALERT_ID/resolve" | jq
```

Lists are newest first, default to active instances, and support `state=active|resolved|all`, an
exact `name`, `limit` (1–100, default 10), and either `starting_after` or `ending_before` with an
alert id. Follow `has_more` with the last returned id as `starting_after`. Acknowledging preserves
the first actor/time; it does not silence. Silence requires future Unix seconds within seven days,
suppresses the existing Sentry sink, and leaves the instance visible. Every action is audited.
Business detectors resolve automatically on recovery; legacy tagged events without recovery
decisions require `/resolve`. A new firing after resolution creates a new instance with no inherited
acknowledgment or silence. Resolved instances remain queryable for 30 days; active alerts and
audit rows are not pruned. Persistence is asynchronous and independent of Sentry configuration;
`topup_alert_persistence_failures_total` reports queue/database failures. A crash can lose queued
observations; Sentry emission is never blocked by persistence failures.

## Synthetic alert validation

Sentry is the only channel. Before rollout, use the **staging** DSN loaded from the operator's
secret store and run each command below from the candidate image. These commands only emit
synthetic events (`environment:staging`, `component:synthetic`); they do not change business data.
They use the same tracing layer, event throttle, sanitization, fingerprints and runbook mapping
as runtime alerts. Exit success means the SDK queued/flushed the event, **not** that Sentry
accepted or notified it. Record each resulting Sentry issue URL and notification receipt in the
staging deployment evidence; do not mark an exercise passed without both. No staging exercise
was performed by the implementation PR.

| Runtime alert | Synthetic staging command | Detector verification |
|---|---|---|
| `TopupOutboxBacklog` | `topup alert-test --alert TopupOutboxBacklog` | test `stalled_means_overdue_work_and_backlog_requires_multiple_endpoints`: count ≥ 1,000 or oldest ≥ 24 h across ≥2 eligible endpoints |
| `TopupOutboxStalled` | `topup alert-test --alert TopupOutboxStalled --severity critical` | same fake-clock test: due work ≥15 min overdue; leases/backoff and known merchant failures excluded; SQL test `merchant_http_failures_timeouts_and_cooldown_siblings_are_excluded` |
| `TopupOutboxInternalFailure` | `topup alert-test --alert TopupOutboxInternalFailure --severity critical` | unavailable signer test `signer_failure_reaches_sentry_without_key_or_payload`; proxy connection test `unreachable_proxy_alerts_without_penalizing_endpoint` |
| `TopupHeartbeatStale` | `topup alert-test --alert TopupHeartbeatStale --severity critical` | test `business_thresholds_emit_sentry_events_at_boundaries`: missing heartbeat or age ≥ 180 s, independent of WAL activity |
| `TopupTreasuryProgressAge` | `topup alert-test --alert TopupTreasuryProgressAge` | same age boundary test: unapplied effective treasury age ≥ 1 h |
| `TopupRefundProgressAge` | `topup alert-test --alert TopupRefundProgressAge` | same age boundary test: pending attached refund age ≥ 1 h since `paid_at`; refund-worker test `an_unseen_refund_alerts_after_a_day_and_cannot_be_refunded_twice`: never seen by either endpoint for 24 h also alerts, stays pending and reserved |
| `TopupCertificateExpiry` warning | `topup alert-test --alert TopupCertificateExpiry` | parsed DER with a fake clock at 14 days; test `certificate_expiry_probe_emits_warning_and_critical_events` |
| `TopupCertificateExpiry` critical | `topup alert-test --alert TopupCertificateExpiry --severity critical` | same probe test at three days; no event at 15 days |
| `TopupCertificateProbeFailed` | `topup alert-test --alert TopupCertificateProbeFailed --severity critical` | invalid DER rejected; TLS/network failures raise this alert |
| `TopupAddressCapacity` | `topup alert-test --alert TopupAddressCapacity` | `capacity_counts_all_history_and_alerts_at_seventy_and_ninety_percent`: historical count reaches 70% warning, 90% critical of the configured cap; pre-upgrade checks the target cap |
| `TopupBusinessProbeFailed` | `topup alert-test --alert TopupBusinessProbeFailed --severity critical` | failed/timed-out database scan |
| `TopupBackupUnhealthy` | `topup alert-test --alert TopupBackupUnhealthy --severity critical` | tests `every_time_limit_holds_at_its_boundary` and `a_continuous_failure_alerts_once_even_when_its_cause_changes`: unhealthy for two minutes |

The internal pilot checks share this loop and its reminder/recovery state. Their synthetic
commands and detector boundaries are:

| Runtime alert | Synthetic staging command | Detector verification |
|---|---|---|
| `TopupRpcEndpointUnavailable` | `topup alert-test --alert TopupRpcEndpointUnavailable --severity critical` | `pilot_sustained_alerts_wait_for_the_rule_duration_and_recovery_resets_the_clock`: endpoint not ready for five minutes |
| `TopupRpcAddressBackfillLag` | `topup alert-test --alert TopupRpcAddressBackfillLag` | same supplied-clock test: backfill remains nonempty for one hour |
| `TopupRpcConfirmationProviderLag` | `topup alert-test --alert TopupRpcConfirmationProviderLag` | same supplied-clock test: L remains nonempty for ten minutes |
| `TopupRpcCoverageLag` | `topup alert-test --alert TopupRpcCoverageLag` | `pilot_stock_entries_and_coverage_alert_at_the_rule_boundaries_and_dedupe`: >7,200 seconds, not at 7,200 |
| `TopupRpcUnresolvedDepositStock` | `topup alert-test --alert TopupRpcUnresolvedDepositStock --severity critical` | same boundary test: S stock >1 across all chains |
| `TopupRpcUnresolvedDepositEntries` | `topup alert-test --alert TopupRpcUnresolvedDepositEntries --severity critical` | same boundary test: S rolling 24-hour entries >1 |
| `TopupRpcConfirmationSlowStock` | `topup alert-test --alert TopupRpcConfirmationSlowStock --severity critical` | same boundary test: L stock >1 across all chains |
| `TopupRpcConfirmationSlowEntries` | `topup alert-test --alert TopupRpcConfirmationSlowEntries --severity critical` | same boundary test: L rolling 24-hour entries >1 |
| `TopupRpcFreshQuoteBudgetExhausted` | `topup alert-test --alert TopupRpcFreshQuoteBudgetExhausted` | `fresh_quote_exhaustion_uses_durable_per_chain_tallies_and_resolves_on_rollover`: persisted F reaches configured limit |
| `TopupRpcQuoteCheckBudgetExhausted` | `topup alert-test --alert TopupRpcQuoteCheckBudgetExhausted` | Per-chain persisted `quote_check:<chain>` reaches configured limit |
| `TopupRpcHintBudgetExhausted` | `topup alert-test --alert TopupRpcHintBudgetExhausted` | `pilot_daily_budgets_use_the_configured_limits_and_resolve_after_utc_rollover`: persisted H reaches configured limit |
| `TopupRpcPriceSnapshotBudgetExhausted` | `topup alert-test --alert TopupRpcPriceSnapshotBudgetExhausted` | same boundary/rollover test: persisted per-price-chain Q reaches configured limit |
| `TopupRpcQuotaPressure` | `topup alert-test --alert TopupRpcQuotaPressure` | `quota_thresholds_weights_and_utc_rollover`: 80% warning, stop-line critical, UTC rollover; `durable_packet_usage_counts_batch_members_retries_and_utc_days`: buffered calls, retry-safe flushes, restarts |
| `TopupRpcAccountingFailed` | `topup alert-test --alert TopupRpcAccountingFailed` | `accounting_failure_does_not_prevent_transport`: failed recorder still sends RPC; `durable_packet_usage_counts_batch_members_retries_and_utc_days`: failed flush retains counters; `only_consecutive_flush_failures_are_an_accounting_outage`: alerts at the fourth failure in a row; `a_failed_final_flush_reports_the_lost_calls`: a failed shutdown flush alerts at once |
| `TopupDepositDailyLimit` | `topup alert-test --alert TopupDepositDailyLimit` | same quota boundary test: D−1 quiet, D warns; `deposits_count_observation_day_once` verifies durable observation timestamps |
| `TopupRpcHotAddressBudget`, `TopupRpcIssuanceBudget` | `topup alert-test --alert TopupRpcHotAddressBudget` | `activity_budget_alerts_are_per_chain_and_use_staging_issuance_allowance`: above 2,000 hot or 50/10 rolling issuances, per chain |

The business monitor's state tests `hourly_reminders_recovery_and_reentry_use_the_supplied_clock`,
`components_and_severity_transitions_are_independent`, and
`recovery_is_logged_once_without_an_alert_tag` prove the hourly reminder bound, immediate
transitions, per-component isolation, and recovery without an event. Synthetic commands bypass
probe state so operators can explicitly exercise every alert; the existing SDK issue throttle
still applies. Direct signer/proxy error hooks use an hourly SDK throttle, verified by
`direct_internal_failures_are_limited_to_hourly_per_component`.

Production preflight integration (batch 2 owns deployment scripts): add the following command
with the deployment's `SENTRY_DSN` already present in its environment. Missing/empty/malformed
DSNs fail without printing their value; runtime still fails fast on malformed DSNs.

```sh
topup config check --require-sentry topup.yaml
```

If the existing preflight command uses `--secrets`, add `--require-sentry` to that invocation.
For batch 2's Rust disk probes, call
`topup::observability::emit_alert("TopupDiskPressure", "database", "critical", used_bytes, limit_bytes)`
with numeric `i64` observations. This emits an alert-tagged WARN through the normal Sentry path.
Keep names and component/severity dimensions stable, never include credentials, URLs or user
input. Add the disk alert's synthetic exercise to this table when that probe is implemented.
