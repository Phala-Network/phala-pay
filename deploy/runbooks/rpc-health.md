# RPC endpoint health

Use this procedure for an endpoint unavailable for five minutes, dual evidence disagreement,
coverage lag over two hours, or provider quota pressure. [RPC operations](../RPC.md) lists the
fixed cadences and per-account quotas: shared Ankr read, staging Infura verify and production
BlockPI verify. Stop adding load at 55,000 Ankr calls/day (seven-day run rate), 1,500,000 Infura
credits/day or 1,250,000 BlockPI RU/day (seven-day run rate). Compare BlockPI with its account
dashboard too: log responses above 200 KB incur surcharges that method counters cannot measure.

The service evaluates readiness/backfill/coverage and S/L/H/Q in its existing business monitor;
[production launch §11](production-launch.md#11-pilot-caps-monitoring-and-stop-actions) lists the
`TopupRpc*` alerts and their thresholds. Sentry owns notification delivery. The `Rpc*` names in
[rpc-alerts.yaml](../rpc-alerts.yaml) are the optional Prometheus equivalents. Rolling provider
quotas still require a time-series collector or daily provider-dashboard checks.

## System transfers

`TopupSystemTransfer` flags an otherwise eligible transfer in a finalized Arbitrum system
transaction, Polygon state sync or type 0x7e outside OP networks. Record the transaction hash,
log index, token, recipient and amount from the warning. Follow the manual recovery procedure
below, using both endpoints to verify the receipt. The sample reason `previously_ignored`
also covers these transactions. The bridge or mint address may have no relationship to the
payer, so establish ownership independently before returning funds.

## Ignored transfer volume

`TopupIgnoredTransferVolume` fires at 100 ignored events for any one address on a chain in the
current UTC observation day (5 PM PDT / 4 PM PST reset). The existing business monitor evaluates
persisted daily counters, including unsampled events; one `component=chain:<id>` alert covers the
chain. Address/token/transaction values never become alert grouping tags. Historical backfill
can cause a one-day spike. The alert resolves below the threshold on the next observation day.

Use the [signed admin helper](README.md#environment) to inspect the affected chain, then narrow
the report by `forwarder=fwd_...` and/or `token=0x...`. Use `limit` (1–100), `starting_after` or
`ending_before` to page. `event_count` and `amount_atomic` are exact per-block totals; raw samples
are capped at 20 per address/token/UTC observation day and expire after 30 days. Ask the payer
for a transaction hash for a mistaken transfer that is absent from the samples.

```sh
admin GET '/v1/admin/ignored_transfers?chain_id=1&limit=100'
```

Compare the block totals and samples with both providers, the payer's evidence and the block
explorer. Unsupported tokens and guaranteed-sub-floor dust create no merchant deposit or
webhook and consume no per-log completion/price RPC. A mistaken payment has no deposit id for
merchant refund APIs; use the existing operator recovery process and compliance checks. Do not
insert a synthetic deposit, bypass dual agreement, reset coverage markers, or delete custody
amounts to clear the alert. Inspect DB disk growth, coverage lag, `eth_getLogs` response-size
errors and provider dashboards; distinct token/block groups remain attacker-controlled growth.
If those budgets are threatened, pause new quotes on the chain through the normal intake
procedure while keeping existing funded verification and coverage running. Acknowledge/silence
through the [alerts API](README.md#manage-alerts); investigate recurring spikes before resuming
growth. Never trim the accounting token set or drop dust amounts from custody.

## Hot set and issuance budgets

`TopupRpcHotAddressBudget` / `RpcHotAddressBudget` fires when
`topup_hot_addresses{chain_id}` exceeds `topup_hot_addresses_budget{chain_id}` (2,000).
The DB counts distinct addresses quoted in the last 24 hours or with a deposit in the last
seven days (chain block time), using the configured windows, in every state. Counts are per
address and per chain. Quote snapshot Q
cannot bound this set because quotes reuse snapshots. Staging's historical address cap is 1,000.

Pause new quotes on the affected chain or reduce discovery windows through an attested config
change. Keep `quote_window_hours × 3600` at least every route's maximum quote TTL; config
validation rejects a smaller window. Cold addresses remain under hourly dual coverage and hints.
Keep existing funded work running. Resume growth once the hot set fits its budget or a reviewed
paid-provider budget replaces this one. Do not truncate discovery recipients to hide the alert.

`TopupRpcIssuanceBudget` / `RpcIssuanceBudget` fires when
`topup_address_issuances_24h{chain_id}` exceeds its `_budget` gauge: 50 per production chain,
10 in staging. This rolling count includes all quote-owned and deposit-address-owned physical
forwarders across accounts/modes, including retired addresses. RedPill currently admits at most
20 new crypto organizations/day; Phala Cloud is not live. Token reuse on an existing network
adds no issuance; new networks, treasury changes and rotations do.

Pause new issuance before that allowance is spent. An alert above it requires reconciling
opening jobs and RPC counters, debiting the excess/retries to the 150-call extra or monthly
recovery reserve, and waiting for rolling usage to fit before resuming. Continue opening proof
capture and all funded verification. These are operational allowances with alerts, not atomic
admission limits. D is separately capped at 132 production/10 staging per UTC day, including
recovery work. Check the [shared-account budget](../RPC.md#worst-case-pilot-budget).

## Discovery during a stall

Production exposes coverage age and billed calls through [admin metrics](README.md#environment).
It does not expose the fast cursor or isolate regular discovery from coverage. A stationary
finalized head can pass every RPC check. These signals detect delayed coverage and excess
spend, but cannot prove the exact discovery range. Exact detection would require one
additional per-chain gauge for the latest discovery pass's block span (latest minus the
starting confirmed cursor, floored at zero).

Save `admin GET /v1/admin/metrics` snapshots five minutes apart during investigation. Use
`chain_id` and the candidate's exact read `provider`. For a rolling hour, subtract the first
snapshot from the last for `topup_rpc_calls_total{method="eth_getLogs",workload="default"}`.
Use a fresh baseline after a restart (changed `topup_rpc_calls_since_seconds`) and reconcile
missing time with the provider dashboard. Count `fresh_quote` and `quote_check` separately
when projecting total spend.

| Finalized chain | Ankr provider | Coverage age (s) | Default log calls/hour |
|---|---|---:|---:|
| BNB (56) | ankr-bsc-mainnet | 4,202 | 62 |
| Arbitrum (42161) | ankr-arbitrum-mainnet | 5,220 | 119 |
| Polygon (137) | ankr-polygon-mainnet | 4,205 | 62 |
| Avalanche (43114) | ankr-avalanche-mainnet | 4,208 | 31 |

Use the [steady-state budget](../RPC.md#worst-case-pilot-budget). Coverage age allows
3,600 s + 600 s + typical finality. Calls allow `ceil(1.1 × (12 × W + 2 × C))` for one hot
page every five minutes and one hourly recipient and factory scan. Discovery windows W are
4/8/4/2 and Ankr coverage windows C are 4/6/4/2 in table order. Retries, backfill and
rounds crossing sample boundaries can also push calls above this allowance.

- If `topup_coverage_lag_seconds{chain_id}` or hourly calls exceed the table, pause new
  quotes on that chain and stop optional checks. Keep scanning issued addresses. Act on
  `TopupRpcCoverageLag` (>7,200 s) immediately, even without an hour of samples.
- For any increase in `topup_checkpoint_failures_total` (sum by chain across endpoint and
  reason), missing coverage data, or a [scanner Cron issue](scanner-lag.md), check both
  providers' heads and `topup_rpc_endpoint_ready{provider,chain_id}` (1 on each). Sentry opens an issue after one failed checkpoint or
  coverage round, or three failed fast rounds.
- Recheck every five minutes. A day of stalled Arbitrum finality starting at tip costs
  `sum(i=1..288, ceil(300×i/750)) = 16,762` hot log calls plus 288 headers for one page.
  The last pass needs 116 windows. Include retries, all workloads and catch-up. At
  `TopupRpcQuotaPressure` (39,960 production Ankr calls or 1,000,000 BlockPI RU per UTC day),
  reconcile with both dashboards including staging Ankr. Stop adding load account-wide if
  projected usage reaches 55,000 shared Ankr calls or 1,250,000 BlockPI RU/day. Escalate
  funding before exhaustion. Resume intake after coverage advances, both endpoints are
  ready, scanner issues clear and a full hour fits the table and account budgets.

## Confirmation provider lag

Compare each endpoint's corresponding latest, safe or finalized head with the deposit's
applicable requirement; unequal heights alone are not conflicting evidence. Depth normally
confirms about four seconds after expected depth, with lag bounded by the current normal
probe interval (up to 64 seconds). Safe/Finalized target one [scheduled probe interval](../../docs/design/chain-reads.md).
If the fixed normal window expires only because of height lag, use
[slow lane L](../RPC.md#slow-confirmation-lane-l), not S. L probes heads every 60 seconds until
ten minutes, every ten minutes until six hours, then hourly, anchored to `first_slow_at`.
Both heads meeting the requirement permits the one full dual evidence read and credit in that
claim without waiting for the checkpoint.

L remaining non-empty for ten minutes raises the provider-lag alert. The DB-derived gauges
`topup_confirmation_slow{chain_id}` and `topup_confirmation_slow_entries_24h{chain_id}` measure
stock and exact rolling-24-hour first entries. Sum chains separately per environment. Either
sum above one raises the independent L capacity alert: pause new quotes on all routes of the
affected chain and coordinate merchant intake. Continue existing funded verification, retain
reservations and records, and count entries even after they leave L. Do not clear timestamps,
replay missed slots or restart normal/evidence allowances.

A failed or anomalous full read, changed evidence or an RPC failure that prevents proving
height-only lag enters S; checkpoint hash conflicts still freeze the chain. Follow
[confirmation/finality recovery](deposit-reversed.md#confirmation-delay-and-slow-lane-l).
Resume new quotes only after the provider incident is reviewed and both L limits, S and daily
work fit the [pilot caps](../RPC.md#pilot-limits-and-operating-modes). L does not count toward S
and has its own capacity stop action.

## First steps

1. Check `topup_rpc_endpoint_ready` by provider and chain and sanitized error classes in
   `topup_rpc_errors_total`. Compare the provider dashboard's status and quota with both
   environments' billed call counters. Keep keys and complete request URLs out of incident logs.
2. Run `topup rpc check --config /etc/topup/topup.yaml` through the deployment's compose env
   path. It validates both endpoints independently, including canonical state and complete logs.
3. For a credential failure, submit the complete sealed secret set, preserving all unchanged
   secrets. Run compose-path preflight before an owner-authorized upgrade.
4. HTTP 402 waits until UTC midnight. Do not create extra free accounts, switch endpoints or
   enlarge budgets. Fresh quote snapshots have a configured daily cap per price chain
   (production 600, staging 30, default 60); exhaustion returns retryable `price_unavailable`,
   and the UTC day resets that budget.
   `RpcPriceSnapshotBudgetExhausted` and `RpcHintBudgetExhausted` compare
   `topup_daily_budget_used{name}` against the matching `topup_daily_budget_limit{name}`,
   including all deployment scrape labels, and fire at exactly the configured cap. Hint tasks
   use production 300, staging 20, default 80 per environment per UTC day. When importing the rules,
   verify with the operator's evaluator that cap−1 does not fire and cap does for both environments.
   Older binaries lack the limit gauge; retain their original rules for rollback. Exhausted hints
   keep their quiet acknowledgement and fall back to scanning; they cannot establish negative coverage.
5. On disagreement, preserve decoded evidence and wait. Never pick one source or manually
   advance coverage. A checkpoint conflict or progressed evidence mismatch uses the existing
   [chain freeze gate](chain-frozen.md) and audited lift.
6. Verify readiness restored, coverage advancing at its actual scanned end, lagging addresses
   catching up, and finality and credit resuming. Other chains and the API remain available.

## Metrics refresh failure

Coverage and daily budget gauges are read from durable tables on authenticated metrics scrapes.
An encoding or database failure fails the scrape; inspect database availability and capacity.
Do not replace an unavailable sample with zero or infer negative payment evidence from metrics.
Before raising pilot volume, add suitable indexes for the deposits `first_unresolved_at` and
`first_slow_at` stock/rolling-entry scans, which currently lack timestamp indexes, and verify
query plans against representative retained history. The daily quota monitor adds an endpoint/method/day usage table and a deposit observation-time index.

## Confirmation slow lane

`RpcConfirmationProviderLag` means height-only confirmation lag has kept L non-empty for ten
minutes. Read `topup_confirmation_slow{chain_id}` and the DB-derived
`topup_confirmation_slow_entries_24h{chain_id}`. Ordinary differing heights are not S anomalies.
L uses one head method per endpoint on the 60-second/ten-minute/hourly schedule. When both
qualify, it confirms and values within the same lease without waiting for checkpoint.

If `sum(topup_confirmation_slow) > 1` or `sum(topup_confirmation_slow_entries_24h) > 1`, pause
new quotes on affected chains using the existing route pause procedure and coordinate with
merchants to stop new payment load. Each environment has one stock and one rolling-entry
allocation. Continue verifying received funds, keep reservations, and retain every excess row.
Do not reset history/counters or speed polling up. Resolved entries stay in the rolling window
until 24 hours after first entry. Resume new load only after stock and rolling entries both
return to at most one, both endpoints recover, and existing payments resume confirmation.
Production deposits/day is 132 and staging 10; include both in shared quota checks.

Receipt absence, disagreement, evidence changes and RPC failures instead enter S, which has
its own stock/entry alerts and one-hour age alert. Follow the existing
[deposit incident procedure](deposit-reversed.md). An old `final_at` on a detected S row is not
credit or reversal proof; the watcher must acquire fresh dual terminal evidence created at or
after `first_unresolved_at`, matching `(to, token, from, amount, tx_from, tx_nonce)`. A mismatch
follows S or reversal. Price retries may reuse only the complete versioned proof linked to the
current final marker by `confirmation_terminal_transition_id`, never a pre-S proof. They never
restart normal confirmation quotas. See the [proof recovery rules](deposit-reversed.md#confirmation-delay-and-slow-lane-l).

## Incomplete custody coverage

`TopupCustodyCoverageIncomplete` means a custody sweep excluded caught-up forwarders because
one or more deposits at the canonical pin remain non-final and non-reversed. The event reports
`excluded_forwarders` once per chain and route, without per-forwarder alert groups. The default
age bound is 24 h (`topup run --custody-unsettled-alert-after-s`, default `86400`), measured from
the unsettled deposit's durable creation time. An already-old deposit alerts on the first sweep
that excludes it. Sweeps run every six hours by default (`--custody-interval-s`), so an age-bound
crossing may take one further sweep interval to alert.

1. Inspect the alerts API or Sentry event's chain, route and count. Check the authenticated daily
   report and RPC readiness/coverage metrics for that chain, then follow
   [provider disagreement](provider-disagreement.md) or [deposit finality](deposit-reversed.md).
2. Restore both endpoints' availability and independent evidence, and let the finality watcher
   settle or reverse the deposits. Do not set final markers manually, omit forwarders, or infer
   that a partial custody sweep proved a clean ledger. Eligible forwarders continue to be read.
3. Run the existing manual reconciliation procedure from [reconciliation mismatch](reconciliation-mismatch.md)
   after finality recovers, or wait for the next scheduled sweep. Confirm the alert no longer
   recurs. This event-only alert remains in the alerts API until an operator resolves it through
   the [alerts procedure](README.md#manage-alerts).

## Custody opening unavailable

`TopupCustodyOpeningUnavailable` means an issued forwarder lacks an independently verified
opening balance at its inclusive discovery start minus one block. Alerts group only by chain and
route and report `excluded_forwarders`; `reason` is a stable category, without provider URLs.
Custody fails/incompletes for those forwarders and continues comparing eligible ones. This does
not by itself freeze the whole chain or prove a discrepancy. A genuine post-issuance mismatch
still freezes the chain. The normal custody detection target requires opening evidence.

New issuance starts one block after the current agreed checkpoint, so the background capture
normally reads a recent pin within a minute. Existing addresses, later-added tokens and restored
addresses with an earlier discovery boundary may require older state. Both providers must serve
that exact historical pin; a free endpoint returning recent state does not establish this.
If the token or Multicall3 was not deployed at that pin, capture also remains incomplete and
needs Engineering review; an absent or undecodable balance result is never assumed to be zero.

1. Inspect the alert's chain, route, count and the reconciler's failed custody check in the daily
   report. Restore both providers' availability and historical state support for the original
   pin, using the [RPC health checks](#first-steps). If a pin remains unavailable, escalate to
   Engineering for independent providers that retain that state; leave custody incomplete.
2. Allow the durable jobs to retry (six-hour failure backoff), or run `topup reconcile --config FILE` with the
   deployment's normal config and database environment after provider repair for an immediate retry.
   Jobs sharing a pin are batched; repeatedly failing historical jobs do not precede new jobs.
   Never insert or edit opening amounts, change discovery start to avoid a failure, use a
   current balance, or treat a missing opening as zero. Binary rollback preserves the proofs.
3. Confirm the custody check completes and the alert stops recurring. Resolve this event-only
   alert through the [alerts procedure](README.md#manage-alerts). A later-added route includes
   already recorded unsupported transfers; it must not establish an activation-time baseline.

## Daily quota pressure

`TopupRpcQuotaPressure` is generated in the service from persisted UTC-day transport attempts,
aggregated by the exact endpoint ids in `quota_alerts.rpc`. Warning is at ceil(80% of the stop
line), critical at the line. Ankr uses calls, BlockPI base RU, and Infura credits; numeric values
are alert fields, and the only grouping component is the configured allocation name. The
admin alerts API supports listing, acknowledgement and silence as for existing alerts.

At warning, reconcile both environments with the provider dashboard and stop adding onboarding,
tests, factory/Safe proofs or recovery load until the remaining allocation is understood. At
the stop line, pause new quotes on affected chains using the existing route-pause procedure;
continue handling received funds. Do not reset tallies, add accounts, or speed up polling.
Ankr's production/staging allocations are 49,950/5,050 calls; the combined account has 55,000.
The local warning boundaries are 39,960/4,040. The dashboard remains authoritative for combined
monthly billing and surcharges. See the [budget model](../RPC.md#worst-case-pilot-budget).

`TopupDepositDailyLimit` warns at D (production 132, staging 10). Count newly observed deposit
rows across all chains and modes, including rejected rows; worker retries do not increase D.
Pause intake and reconcile the remaining RPC budget before resuming. Factory/Safe attempts and
recovery still require manual tallies; D is an alert, not an automatic rejection gate.

`topup_rpc_accounting_failures_total` counts every failed or timed-out background flush; each logs
`RPC usage flush failed` with `reason` `timeout` or `database`. `TopupRpcAccountingFailed` means four
in a row failed (two minutes), or a call could not be counted. One failed flush loses nothing,
except the final one at shutdown: it alerts at once as `final RPC usage flush failed`, and its
`unsaved` calls may be missing from that day's total, so add them when reconciling.
RPC calls update only in-memory counters; one batched upsert runs every 30 seconds with a one-second deadline on a dedicated two-connection pool. Failed flushes retain
counts for retry, and monotonic epoch snapshots prevent duplicate counting on retries. The
persisted daily total may lag; this process keeps the alert active for the observed UTC day even
if accounting recovers. A process restart resets failure tracking; reconcile any accounting
incident against the dashboard rather than treating restart as repair. Check database
availability and the accounting pool before adding load. A database probe failure must never
be read as zero usage or recovery. Committed tallies survive restarts; a crash can lose the last
flush interval with a healthy database, and outages extend that window. A bounded final flush
runs on graceful shutdown. The UTC day resets quota conditions. The upgrade day's earlier
calls, read-only restore processes and standalone CLI calls are outside the tally.

## Fresh quote discovery budget

`discovery.fresh_quote_rounds_per_day` adds 15-second read-only passes for open quotes
throughout their validity, before expiry. Passes between minute scans stop at half the allowance
(`result="fast_budget_spent"`, normal on a busy day), leaving the rest to one-minute passes.
Production F=240 and staging F=30 per payment chain and UTC day. Regular five-minute ticks replace coincident extra ticks. Empty chains make no
RPC calls or claim; failed nonempty rounds spend one claim. Overlapping quotes share rounds.
`TopupRpcFreshQuoteBudgetExhausted` and `topup_fresh_quote_rounds_total{result="budget_exhausted"}`
mean normal five-minute discovery is still running. Customers may paste a transaction hash for
the existing hint path. Do not raise F or reset/delete its `daily_budgets` rows to force speed:
review [the shared budget](../RPC.md#worst-case-pilot-budget) first. Claims survive restarts and
restore, and reset naturally on UTC rollover. Actual fresh attempts carry
`workload="fresh_quote"` and still enter existing provider tallies/80% warnings. Funded production
D=132 is the operational stop/alert threshold; H300/Q600/refunds10/10 are unchanged.

`discovery.quote_checks_per_day` funds the independent on-demand `/check` endpoint: production
100/chain/day, staging 10, with three/quote/rolling day and 15-second address spacing. Its bounded
queue coalesces concurrent address checks and retains normal scanning on overload/exhaustion.
`TopupRpcQuoteCheckBudgetExhausted` uses `quote_check:<chain>` daily usage/limits. Do not clear
`quote_checks` or daily budgets to bypass admission. History survives restart, restore and binary
rollback; the down migration preserves it. These calls use `workload="quote_check"` and remain
in the provider early-warning totals.
