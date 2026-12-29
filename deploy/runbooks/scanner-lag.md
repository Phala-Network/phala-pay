# Scanner lag

**Trigger:** `topup-fast-scanner-<chain_id>`, `topup-checkpoint-scanner-<chain_id>` or
`topup-coverage-scanner-<chain_id>` Sentry Crons,
`RpcCoverageLag` (>2 hours), or persistent `RpcAddressBackfillLag`.

**Impact:** fast discovery runs every 300 seconds on read over recent quote/deposit recipients
(the configured hot set). Cold addresses remain in hourly dual coverage and may normally take
about 70 minutes without hints; this alone is not fast-scanner lag. A separate dual checkpoint check
runs every 600 seconds; full dual log coverage runs every 3,600 seconds, with catch-up
(19,200 blocks, or 57,600 on Base and Base Sepolia) whenever the persisted cursor is more than 3,000
blocks behind the checkpoint. Base makes 18,000 blocks an hour, so its ordinary rounds are catch-up
rounds of about 18,000 blocks, and it recovers 39,600 blocks (2.2 hours) of backlog per round. Each lagging
address range selects the same bound from its own backlog, even when the global cursor is caught up. Admitted checkout hints use their independent instant
processing path. Missing fast discovery delays unhinted credits until coverage discovers the
payment. Failed coverage delays negative decisions: quote expiry/cancel completion and hourly
custody checks require complete coverage. Expiry/cancel has a conditional target of about
70 minutes after qualifying finality, with healthy endpoints and caught-up addresses; backlog
can extend it. A not-ready or frozen chain pauses issuance and credit, while the API and other
chains continue.

Height lag during confirmation is separate from discovery/coverage lag. The bounded normal
window probes heads first; if it expires solely because the required height is missing, the
deposit enters [slow lane L](../RPC.md#slow-confirmation-lane-l). It can confirm and credit once
both corresponding heads satisfy the requirement, without waiting for the checkpoint. L does
not count toward unresolved stock S.

## First steps

Inspect the relevant chain's readiness and coverage metrics, the Crons check-ins, and its blocks:

```sh
admin GET /v1/admin/metrics | grep -E '^topup_(rpc_endpoint_ready|coverage_lag_seconds|checkpoint_failures_total|rpc_calls_total)\{'
admin GET /v1/admin/reports/daily | jq '.reconciliation_blocks'
cast block latest --json --rpc-url "$RPC_PROVIDER_A_URL" | jq '(.data // .) | {number,hash}'
cast block finalized --json --rpc-url "$RPC_PROVIDER_A_URL" | jq '(.data // .) | {number,hash}'
cast block finalized --json --rpc-url "$RPC_PROVIDER_B_URL" | jq '(.data // .) | {number,hash}'
```

For finalized chains, check the [per-chain coverage age and RPC budget](rpc-health.md#discovery-during-a-stall)
even if all three monitors report success.

The fast monitor expects a five-minute interval, two-minute margin and three failures before
alerting. Checkpoint checks expect a ten-minute interval; coverage expects one hour. Both have
a two-minute margin and alert on one failed round. All three monitors have per-chain
slugs; success on another chain cannot hide this chain's failure. Check independent ten-minute
checkpoint progress and finality/refund progress even while hourly coverage is waiting.

A failed checkpoint round logs `checkpoint waits` with its `endpoint` (`read`, `verify`, `both`) and
`reason`, also counted in `topup_checkpoint_failures_total{chain_id,endpoint,reason}`:

- `finalized_regressed`: the gateway answered a head below its own earlier one twice, two seconds
  apart. Occasional rounds recover alone; a persistent one is a provider fault to report.
- `missing_header`: the endpoint did not have a block the other already finalized.
- `timeout`, `transport`, `not_ready`: follow [RPC health](rpc-health.md).
- `disagreement`: the hashes differ and the chain is frozen; follow [Chain frozen](chain-frozen.md).
- `database`, `other`: read the logged error.

Inspect `topup_confirmation_slow` and `topup_confirmation_slow_entries_24h` across all payment
chains, summed separately per environment. L remaining non-empty for ten minutes raises the provider-lag
alert. Current L stock or rolling-24-hour entries above one raises the independent capacity
alert: pause new quotes on the affected chain, coordinate merchant intake, and preserve funded
work and reservations. Entries still count after leaving L.

When lag is material, pause quotes:
`admin POST "/v1/admin/routes/$ROUTE/pause" '{"scopes":["quotes"]}'`.

## Decide

- Endpoint unavailable or throttled: follow [RPC health](rpc-health.md). Three consecutive final
  request failures mark it not-ready; short head probes run at most every five minutes to recover.
  Infura 402 waits until UTC midnight. Never select a substitute endpoint in process.
- Evidence disagrees: follow [provider disagreement](provider-disagreement.md). A round cannot
  advance coverage until both sources verify every candidate and the actual scanned end.
- Heads behind but consistent: follow [RPC provider lag](rpc-health.md#confirmation-provider-lag)
  and [confirmation recovery](deposit-reversed.md#confirmation-delay-and-slow-lane-l).
  Healthy Depth confirmation targets about four seconds after expected depth; normal lag waits
  up to the current probe interval, at most 64 seconds, then L uses 60-second, ten-minute or
  hourly probes by age. Safe/Finalized target one 384-second epoch interval. Do not turn height
  differences into a disagreement or restart windows to force faster probes.
- Chain frozen: follow [Chain frozen](chain-frozen.md); a code, checkpoint or verified-evidence
  conflict requires cause repair and an audited lift. Repeated requests do not lift it.
- Historical backfill: each successful round advances at most 3,000 blocks normally or, when that
  range’s own backlog exceeds 3,000 blocks, 19,200 (57,600 on Base and Base Sepolia), in provider-sized log windows, and processes at most 1,000 lagging addresses.
  New, reissued and restored addresses remain lagging until their own history catches up.
  Let the bounded rounds finish; never bulk-mark them. The target for at most 24 hours of
  equivalent backlog is recovery within 12 hours of continuous healthy operation, subject to
  the work allowances in [RPC recovery targets](../RPC.md#latency-and-recovery-targets).
- Healthy endpoints but missing check-ins: escalate the worker issue. **HUMAN-ONLY:** restart
  the CVM only after preserving Sentry evidence (`deploy/phala cvms restart "$TOPUP_CVM_ID"`).
  Durable checkpoints and coverage survive a restart; interrupted rounds do not advance them.
  Catch-up selection uses durable cursor and address-history lag and survives restarts.

## Done when

All three per-chain scanner monitors check in at their periods, independent checkpoints advance,
coverage lag drains below two hours, address backfill completes, and payments appear once.
Resume quotes only when pending inventory and daily work fit the
[pilot limits](../RPC.md#pilot-limits-and-operating-modes), including production D=132, staging
D=10 and each environment's independent L stock/rolling-entry limits of one. Confirm delayed
expiry/cancel decisions
complete only after the address catches up, dual coverage passes its expiry time, and no
in-window deposit remains pending; elapsed wall-clock time alone never releases a reservation.
