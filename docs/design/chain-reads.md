# Chain reads: final design

Status: implemented in v0.10.0. This describes the adopted pilot design, not a
verification of a live deployment. Supersedes
[the RPC failover design](https://github.com/Phala-Network/phala-pay/blob/5f585cca2073b81fd7d016192940e906fef8c13e/docs/design/rpc-failover.md). Provider capabilities measured with the real keys on
2026-10-07 (§5.1).

Binding requirements: $0 for staging and the production pilot; simplest standard design, exactly
two endpoints per chain, no in-process failover, the custom RPC framework deleted; no downgrade in
money safety (chain money evidence and prices dual-source; negative payment conclusions need
dual-source complete coverage; sanctions use verified local OFAC SDN/manual lists); checkout
credit uses the independent hint fast path; a real
N-1 → N → N-1 → N rollback passes.

## 1. Model

Every configured chain has two endpoints from independent companies: **read** (Ankr Freemium)
and **verify** (BlockPI Free in production, Infura Free in staging). Production seals
`TOPUP_RPC_ANKR_KEY`, `TOPUP_RPC_BLOCKPI_ETHEREUM_KEY` and `TOPUP_RPC_BLOCKPI_BASE_KEY`;
staging seals `TOPUP_RPC_ANKR_KEY` and `TOPUP_RPC_INFURA_KEY`. The Ankr account is shared
across environments; BlockPI's two chain keys share one account quota.
Assumption: at least one endpoint is correct and synced.

- **R1 Dual evidence.** A chain fact that moves money or is permanently recorded is accepted only when
  both endpoints derive the same decoded fields independently. Disagreement = wait + alert.
- **R2 Pinning.** State reads use EIP-1898 `{blockHash, requireCanonical: true}`. Current-state
  price pins come from verify (`eth_blockNumber`, then the header at `latest − 2`);
  finalized pins use the checkpoint. "Not found / not canonical" on either side = wait, re-pin.
- **R3 Errors are never results.** A range is covered only if every request for it succeeded.
- **R4 Negative conclusions** ("no payment to address A up to block B") come only from dual
  coverage (§2.2): the chain cursor and the address's own coverage.
- **R5 Positive candidates** may come from one source (fast discovery, hints) and are recorded as
  `detected`; nothing beyond `detected` happens without R1, and a record is marked
  `dual_verified_at` only after R1 on every decision field.

## 2. Read paths

### 2.1 Fast discovery (read only, every 300 s per payment chain)

The **hot set** is addresses with any quote created in the last 24 hours (all states), or any
deposit whose chain `block_time` is within the last seven days (all states). The optional attested
`discovery.quote_window_hours` and `discovery.deposit_window_days` configure those windows.
Activity is queried afresh each round, so creating a quote makes its address eligible immediately. An extra
15-second pass covers only open, unexpired quotes during their validity, subject to a
persisted per-chain UTC-day round budget (F). Regular ticks replace coincident extra ticks;
empty sets cost zero RPC and no claim. The extra pass never advances the global fast cursor,
so other hot recipients retain full discovery. See the [fresh-quote allocation](#53-latency-and-recovery-targets).
The SQL unions recent activity through time-leading indexes and reads keyset pages of at most
1,000 addresses; it does not load the full historical address set.

`eth_getBlockByNumber(latest)`, then one `eth_getLogs` per 1 000 hot addresses over
`(fast cursor, latest]` with `topics: [[Transfer], null, [≤1000 recipients]]` (no `address`;
ERC-20 layout decoded locally; routed tokens only). Transfers at or below the route's confirmation
horizon are inserted as `detected` as today (`Evidence::Confirmed`, key
`(chain, tx, receipt log index)`, `dual_verified_at` NULL). Candidate and pending-view writes commit
per page, with pending cleanup scoped to that page's addresses. `cursors.confirmed_block` advances
only after every page succeeds; a failed page is retried from the same cursor, with existing
receipt-position deduplication. No address or dual coverage boundary advances here.

Cold addresses remain in hourly dual coverage (§2.2), and hints (§2.3) work for any address.
An unhinted payment without a recent quote or deposit can take about 70 minutes to be found,
with healthy endpoints, an agreed checkpoint and caught-up coverage. Backlog/outages extend
this target. R4 still requires both endpoints for every negative conclusion.

Immutable completion facts are shared by readers of the same endpoint client: block time by
hash, signed origin by tx hash, receipt positions and OP origin by `(tx, block hash)`. Caches
are bounded and never cross endpoints. Numbered/canonical headers and heads are never cached;
full receipt reads always check a fresh numbered canonical header. Each reader retains its own
finalized regression guard.

### 2.2 Finalized dual coverage (both endpoints, hourly per payment chain)

State: chain cursor `c = chain_coverage.through_block`; per address
`addresses.dual_covered_through` (NULL = nothing covered). An address is **caught up** when
`dual_covered_through = c`. The forward-scan set also includes markers above `c`: a newly
issued address may have an empty prefix through a newer checkpoint while global coverage lags.
Each address still filters at `max(created_block, dual_covered_through+1)`.

Initialisation: when `topup run` first starts with a chain, before the API can issue an address
on it, `chain_coverage` is set to the agreed checkpoint (§2.5). A restored or upgraded database
without a row starts at `min(created_block) − 1`, so the first range includes `min(created_block)`.

New issuance uses the current agreed checkpoint `t`: `created_block = t+1`,
`dual_covered_through = t`, `backfilled = true`. Earlier funding is outside discovery and crediting.
An asynchronous opening snapshot at `t` accounts for that funding in custody (§2.6); issuance
performs no synchronous balance RPC. Historical restore/reissue keeps its explicit earlier start.
Lowering that start atomically resets `dual_covered_through=NULL, backfilled=false,
backfilled_through=NULL`; the expanded range is rescanned and custody requires the opening at
the lowered start minus one, never the original live-issuance checkpoint.

Each round, staggered per chain:

1. Read the published checkpoint `t` from the independent ten-minute loop (§2.5), without
   repeating its RPC checks. Range end `e = min(t, c + L)`, `L` = 19 200 blocks when
   `t-c > 3 000`, otherwise 3 000. Reuse the checkpoint header when `e=t`; otherwise read the
   header of `e` on both endpoints (hash and time must agree). Durable lag selects catch-up
   immediately after a restart. Lagging address history independently uses 19 200 when
   `e - start > 3 000`, otherwise 3 000, so a caught-up global cursor never throttles backfill.
2. Snapshot address sets after step 1: forward set C with `dual_covered_through >= c`;
   lagging set G = at most 1 000 addresses
   with `dual_covered_through IS NULL OR < c`, oldest progress first (new addresses, reissued
   addresses whose `created_block` was lowered by `deposit_addresses.rs` reissue, restored
   addresses). Addresses issued after the snapshot are paid above `t` (payments before issuance
   are out of scope, as today).
3. Query on **each** endpoint, windows ≤ `max_log_blocks`: address-less Transfer logs with
   recipient chunks of 1 000, `topics: [Transfer, null, [chunk]]`, plus the configured factory's
   logs with `topics: [[ForwarderCreated, Flushed, FlushFailed]]`, filtered locally to the
   tracked forwarders (`contracts/src/ForwarderFactory.sol`). This avoids multiplying four
   event signatures by 1 000 recipients. Query C over `(c, e]`; G from
   `g = min(coalesce(dual_covered_through + 1, created_block))` to `g_end = min(e, g + L − 1)`,
   keeping only logs at or after each address's own start. Any failed request aborts the round.
4. Partition transfers before completion. Unsupported/zero/sub-floor logs require exact dual
   equality and become immutable per-address/token/block amount/count aggregates with bounded
   raw samples, not deposits or webhooks. The conservative stablecoin floor includes the maximum
   quote tolerance. See [RPC spam accounting](../../deploy/RPC.md#ignored-transfer-spam).
   **Union** both ordinary candidate sets (never equality, never intersection) and resolve:
   - new candidate → R1 by receipt, transaction and header on both: agreed present → record
     (`detected`, `flushed`, `flush_failures`, `deployed_block`;
     `Evidence::Finalized`, `dual_verified_at` set); agreed absent → drop;
   - an active deposit with `dual_verified_at` and the exact `(tx, block hash, block-wide log
     index)` → skip raw-log completion and receipt resolution on both endpoints; changed
     inclusion or positions are completed normally;
   - every deposit of the covered addresses in the covered range with `dual_verified_at` NULL,
     whether or not it is in the union (fast-path rows, N-1 rows) → R1 on every decision field
     including `block_time` and nonce: equal → set `dual_verified_at`; both agree on other
     evidence → correct it while `detected` (existing provisional rule), otherwise freeze the
     chain (`reconciliation_blocks`, `check_name = 'unverified_evidence_mismatch'`); both agree
     the receipt or log is absent → left to the finality watch (the `detected` row keeps holding
     its quote);
   - factory logs identical on both endpoints and matching all stored insert-only facts → use
     that dual log evidence directly; omissions, conflicts or differing stored facts → full
     independent factory receipts; contradictions still freeze;
   - any disagreement → no commit, alert.
5. One transaction: records and markers; `chain_coverage` → `(e, hash(e), time(e))`; C's
   `dual_covered_through = e` for addresses whose own start is ≤ `e` (an issuance prefix ahead
   of `e` retains its marker); G's `dual_covered_through = g_end` for addresses whose start
   ≤ `g_end`; `backfilled = true, backfilled_through = e` only for addresses now caught up;
   pending-view rows ≤ `e` deleted. The N-1 compatibility cursor advances only to the common
   complete boundary across addresses. When it lags `e`, both endpoints supply an extra agreed
   header for that boundary; it never jumps to the checkpoint ahead of coverage.

Factory-history lookup and guarded progress updates are set-based over each address's actual
covered range. Commit validation compares only covered address rows and the covered active
unverified deposit set. Uncovered insertions/restores do not invalidate existing RPC evidence.
After writing covered progress, recompute the all-address common boundary under the DB-only
lock. If unrelated work changed that boundary and no dual header timestamp was prefetched,
store a NULL compatibility timestamp and fill it in a later round; no missing proof is inferred.
Per-address negative conclusions still require that address's complete dual coverage.

This replaces the single-source finalized backstop and the reconciler's missing-deposit pass.

### 2.3 Transaction-hash hints (checkout fast path)

```text
POST /v1/quotes/{id}/transactions?client_secret=…             {"transaction_hash":"0x…"}
POST /v1/deposit_addresses/{id}/transactions?client_secret=…  {"transaction_hash":"0x…","chain_id":84532}
```

Authenticated by the object's `client_secret` (the Stripe browser pattern the read routes already
use; it grants nothing beyond this object) or a merchant key with `quotes:write` /
`deposit_addresses:write` (server forwarding). `chain_id` is required for deposit addresses and
must be one of the object's networks; the recipient is always derived server-side. Admitted
requests return `202 {"object":"transaction_submission","transaction_hash":…,"status":"received"}`
(no oracle). Global API overload returns retryable `503 unavailable` before reading the body.
Only the hash and that chain id are used.

Task (in process; deduplicated by `(chain, tx, object)`; insertion dedupes by receipt position):

1. Claim one unit of today's hint budget (§2.3 caps); none left → stop (scanning covers it).
2. Poll the receipt on read (1, 2, 4, then every 4 s on Ethereum chains; every 1 s on Base).
3. Poll confirmation heads independently; only once both have reached the route's depth, refresh
   receipts on both endpoints, allowing for receipt lag or a confirmation-time reorg. Complete
   receipt, transaction and header evidence independently and compare every decision field (§2.4).
4. Quiet stop unless successful evidence contains a routed transfer paying the object's address.
   Insert through the scanner's insert function (`Evidence::Confirmed`, `dual_verified_at` set).
   Persist both completed receipts and captured heads as separate hint confirmation evidence.
   The pump prefers terminal proof, then reuses a hint only after exact identity/current-policy
   validation and fresh matching dual numbered inclusion headers. Otherwise clear it and use
   full dual confirmation. Identity/inclusion/unresolved changes invalidate it in SQL. Depth
   hints never establish finality: persisted finalized horizons are zero, terminal is false,
   and the pump explicitly suppresses hint-sourced finality. Finalized-policy hints store no
   handoff proof and the pump takes the normal fresh dual path.
   The normal pipeline follows.
5. The whole task, head polls included, is bounded by **12 read calls, 8 verify calls and a
   deadline** (90 s Ethereum chains, 30 s Base chains); hitting either ends the task (scanning
   covers it).

Caps: quotes allow at most 3 submissions per rolling 24 hours; reusable deposit addresses keep
3/min and 10/day (`api/rate_limit.rs`). Tracking is bounded to 4,096 objects and at most three
instants per quote. Hint processing has no per-IP task limit; merchant-key authentication uses
the transient failed-auth bucket and PROXY v2 client source. The shared API concurrency gate
admits at most 256 requests, and reads at most 64 hint bodies at once; hint workers run at most 4 tasks in flight. The configurable daily
task cap (default 80, production 300) is enforced by an atomic
`daily_budgets` row (`UPDATE … SET used = used + 1 WHERE day = $today AND name = 'hints' AND
used < $limit`), because the governor buckets refill. Endpoint not ready → park in a bounded
in-memory queue (256 entries, 15 min TTL); overflow dropped.

SDK: `@phala/pay` gains `submitTransaction(...)`; `payWithWallet` (`sdk/js/src/wallet.ts`) calls
it when `writeContract` resolves, so `@phala/pay-react` Checkout needs no change;
`@phala/pay-server` gains `quotes.submitTransaction` and `depositAddresses.submitTransaction`.
Documented in `docs/integration.md` §1 and the reference.

A hint record is a dual-verified positive fact at the route's confirmation: it can only hold a
quote open or refuse a cancel, never produce a negative conclusion. Later fast discovery and
coverage meet the same key (`ON CONFLICT DO NOTHING`; marked rows are skipped by §2.2).

### 2.4 Money evidence (both endpoints)

- **Confirm**: probe each endpoint's required head first; once both meet the requirement, read
  full receipt, transaction and canonical header evidence once per endpoint in the same claim;
  equal fields required: chain, tx hash, receipt status, block number and hash, receipt log
  index, token, from, to, amount, block time, sender nonce (OP-stack `0x7e`: receipt `from` and
  `depositNonce`), confirmation reached on each. Read's detection values are never passed to
  verify (removes `KnownTransfer` reuse in `evm/mod.rs` `receipt_lookup` and
  `steps/confirm.rs` `confirmed_evidence`). Success sets `dual_verified_at`.
- **First finality check**: for a dual-verified unfinal deposit outside unresolved stock S at or
  below the agreed checkpoint, read its numbered inclusion header afresh on both endpoints.
  Matching stored hash/time proves ancestry; any mismatch or error falls back to full dual
  receipts. Subsequent S/L recovery and positive replacement requirements are unchanged.
- **Sanctions**: verified local OFAC SDN snapshots and audited manual supplements at decision
  time, with no RPC call. An active-list hit denies even when stale or another list read fails;
  a negative answer clears only with a fresh snapshot and successful list reads. Evidence
  records snapshot provenance and screening time. Refund destinations use the same rules;
  hourly publication checks and destination re-screening are independent of scan cadence.
- **Prices**: one Multicall3 `aggregate3` per snapshot per endpoint at one pin: all Chainlink
  feeds of the chain (`latestRoundData`, `decimals`), Base sequencer uptime, or the Uniswap V2
  pair state with `getCurrentBlockTimestamp`. Bytes must match; existing freshness, heartbeat,
  peg, liquidity, continuity and jump checks unchanged. Quote reuse stays 12 s; confirm always
  takes a fresh snapshot. Fresh quote snapshots are capped (§5.2) by a `daily_budgets` row per
  `(price chain)`; when exhausted, quotes needing that chain fail closed with a retryable
  `price_unavailable`. Staging PHA TWAP sampling: `uniswap_v2.rs` `SAMPLE_INTERVAL_S` 60 → 300
  (continuity and jump limits re-derived for staging's 300 s interval).
- **Refunds** (`refunds.rs`): persisted event-driven phases. Inclusion probes use read receipt
  only at 0, 1, 2, 5, 10 minutes, every ten minutes through two hours, then hourly, with hourly
  verify fallback. After 24 hours of absence both probe every six hours. While absent, at most
  three durable dual-origin reads at 0, 10 minutes and one hour capture sender/nonce before
  eviction, stopping on agreement. An observed inclusion
  waits without RPC for the shared `FinalizedHeads` checkpoint publication. Then each endpoint
  independently reads receipt and header(b), plus original origin once; no checkpoint header
  reread. Identical finalized receipts at/below the checkpoint are required. Reorgs return to
  inclusion/checkpoint waiting; unresolved evidence retries after ten minutes, hourly, then
  every six hours after day one. Reserve 80 logical methods/endpoint on day one, 12/carried day.
  Missing receipts and nonce changes never release the reservation. One explicit replacement
  candidate can resolve it only with dual finalized receipts and the original's verified
  sender/nonce, captured by dual agreement or recovered locally from a signed original whose
  keccak256 matches the attachment. Signed legacy and EIP-2930/1559/4844/7702 envelopes are
  supported with zero RPC. Recovery proof reads use the extra-operation reserve. Each explicit candidate
  has eight durable passes per epoch (at most 40 extra methods/endpoint), then stops. Only an
  explicit POST after exhaustion and 24 hours renews the epoch, at most once per 24 hours per
  attachment; the same late-finalized hash can be retried. Earlier identical POSTs are no-ops.
  Conservatively reserve 80 extra methods/endpoint for a rolling day crossing two epochs. Environment-wide
  concurrent/rolling attachment caps (§5.2) are joined by a per-account concurrency cap across
  modes (default one). See [RPC accounting](../../deploy/RPC.md) for the complete bound.
- **Treasury EIP-1271** (`treasuries/proof.rs`): dual calls at the same canonical pin.
- **Flush records**: only from §2.2 step 4.

#### Confirmation waits and slow lane L

Normal head probes are bounded and persisted independently of the one full evidence read.
For Depth, with the chain's block time T (12 s on Ethereum, 2 s on OP Mainnet, 200 ms on Base):

```text
B = deposit.block_number + required_depth − 1
t0 = completion time of the first dual head probe
h_i, s_i = each endpoint's returned height and timestamp
e_i = t0 if h_i >= B, otherwise s_i + (B − h_i) × T
a = max(t0, min(e_read, e_verify))
```

Probe immediately, then at `a + 4, 12, 28, 60, 124 s`: six probes total. Estimation schedules
wake-ups only; both actual heads must satisfy the actual receipt's applicable policy. Anchor
and deadline never extend. Skip missed slots instead of replaying them; recovery executes at
most one current probe. Safe probes immediately and every 384 s, at most three probes in
768 s; Finalized allows seven probes in 2,304 s. Head differences alone do not prove disagreement.

If the normal window expires solely because the required height is still missing, enter L.
Do not wait for the checkpoint or set `first_unresolved_at`. L uses `first_slow_at`, set once
and never cleared, with 60 s checks until ten minutes, ten-minute checks until six hours, then
hourly. The last normal probe already paid for entry; the first L probe is 60 s later. Each
probe reads just one corresponding head per endpoint. Once both satisfy the requirement, read
the full evidence set in that claim and continue credit immediately, without a checkpoint wait.
Discovery/hint evidence cannot replace this full read.

Normal and L together allow only one full confirmation-evidence read per endpoint. A missing
transfer, disagreement, changed receipt evidence, or an RPC failure that prevents proving
height-only lag enters S; it never reopens the normal window. A persisted checkpoint conflict
still freezes the chain. L does not count toward S.

Current L stock and rolling-24-hour first entries are each ≤1 per environment, summed across
payment chains. `topup_confirmation_slow{chain_id}` counts current L; moving to S, confirming or
terminating removes its stock slot. `topup_confirmation_slow_entries_24h{chain_id}` is the exact
DB-derived first-entry count, including deposits that left L. L remaining non-empty for ten minutes
raises a provider-lag alert. Either environment-scoped sum above one raises the L capacity
alert: pause new quotes on the affected chain and coordinate merchant intake. Keep funded work,
verification and reservations; never drop excess entries to fit the allowance.

Normal/L pump reads and S/first-finality watcher reads use one atomic claim, lease and shared
chain-read due time. Consume counts and advance due time in the atomic claim before RPC.
Run RPC outside the database transaction and chain lock; commit evidence only with the valid
lease token and record version. Failure/crash does not refund counts;
restarts, handoffs and price retries cannot reset them. S follows re-inclusion until finality
without handing back to a fresh normal window. Finalized watcher evidence goes to common
confirmation/valuation in the same claim without a second receipt read. A deposit that has not
entered S may reuse its complete persisted terminal proof for price retries. Entering S
invalidates pre-entry proof: only fresh watcher terminal evidence created at or after
`first_unresolved_at` can establish finality, even if an old `final_at` exists. The transfer
identity (`to`, `token`, `from`, `amount`, `tx_from`, `tx_nonce`) must match the deposit;
otherwise follow the S or reversal path. `confirmation_terminal_transition_id` links the exact
transition that established the current final marker; its versioned, complete dual proof may
then serve price-only retries. Provisional reappearance stays in S. Non-final evidence retains
watcher eligibility and cannot prove credit forever. N-1 migrations preserve fields/history,
but its binary needs its own operating budget.
Normal probe slots use `confirm_head_checks` (default 0), the single complete read uses
`confirm_receipt_checks` (default 0), and the fixed window uses nullable `confirm_deadline_at`;
`first_slow_at` is nullable. The shared chain-read
due time is `finality_check_at`. `first_slow_at` remains separate from `first_unresolved_at`.

### 2.5 Checkpoint, reorgs, reversal

An independent ten-minute loop per payment chain checks and publishes
`chain_checkpoints(number, hash)`. It advances when read's `finalized` hash at
`number` equals verify's header at `number`, `number ≤` verify's `finalized`, and the previous
checkpoint height still has the stored hash on both. A conflict inserts a chain-scope
`reconciliation_blocks` row (`'finalized_checkpoint_conflict'`); the existing freeze gate halts
the chain until the audited admin lift. Finality, reversal and refund consumers use these
published advances independently of hourly log coverage. A deposit enters S at its first
unresolved check, persisted as `first_unresolved_at`. This includes a `detected` deposit whose
transfer both endpoints agree is absent during confirmation, without waiting for the checkpoint.
The pump and finality watcher share one persisted backoff anchored to `first_unresolved_at`:
every 60 s until ten minutes, every ten minutes until six hours, then hourly, with exactly one
reader per due time. Ordinary height lag uses normal confirmation/L rather than S. The separate
one-hour pending-after-reorg alert remains; verification and
reservations continue. The operational stock allowance is S=1 summed across payment chains per
environment, with at most one new unresolved entry per environment in any rolling 24 hours.
Resolved entries still count in that window. Quote pause and escalation apply above either
limit (§5.2).

Reversal requires positive evidence on both at or below the checkpoint: (a) the deposit's
receipt without its transfer at its position (successor recorded as today), or (b) a directly
evident replacement: exactly one transaction already known to the service with the same chain,
sender and nonce and another hash, finalized and agreed on both. When both original receipts
are missing, read only that one candidate (K=1). With multiple candidates, read none, raise an
anomaly alert and keep the deposit unresolved in S for operator resolution; make no reversal.
Otherwise wait and alert
(`TopupDepositPendingAfterReorg`, new `TopupDepositReversalUnproven`). No nonce search (EIP-7702
authorizations also increment nonces). Refunds' nonce-based "dropped" verdict is removed.

A reversal that releases a quote (`finality/mod.rs` quote reopen, today
`CASE WHEN … expires_at > now()`) always restores `status = 'open'`,
`exposure_reserved = true`, `consumed_by = NULL`, `closed_at = NULL` and emits nothing; the
coverage-driven flow (§2.6) then expires or cancels it.

### 2.6 Negative decisions

- **Expiry and reservation release** (`locks/mod.rs` `expire_once`): require the quote address
  caught up (`dual_covered_through = chain_coverage.through_block`) and
  `chain_coverage.through_time > expires_at`, plus today's "no in-window `detected` deposit".
  Final status `cancelled` + `quote.canceled` when `cancel_requested_at` is set, else `expired` +
  `quote.expired`.
- **Cancel** (`POST /v1/quotes/{id}/cancel`): accepted while the quote is open, before
  `expires_at`, with no deposit row (positive check, as today); sets
  `cancel_requested_at = now()`, `expires_at = now()`, audit row; returns the quote still `open`.
  An in-window payment found later consumes it normally. API docs and SDK types gain
  `cancel_requested_at`.
- **Custody balance** (reconciler): on startup and every six hours by default
  (`topup run --custody-interval-s`, positive seconds, default `21600`), at
  `B = min(checkpoint, chain_coverage.through_block)`, only for caught-up forwarders. Both endpoints
  independently read the full balance vector at B's canonical hash, including idle and
  swept-to-zero forwarders, in `ceil(N / 1000)` Multicall3 aggregates per route and endpoint
  within that sweep before accepting equality or freezing on mismatch. Selection is set-based.
  Expected balance is an immutable opening at `created_block-1`, plus non-reversed deposits minus
  finalized `Flushed` amounts from `created_block` through B. Genesis discovery has opening zero.
  A supervised follow-up worker polls every minute, claims at most 1,000 missing openings per
  route, groups by discovery start, agrees the numbered header on both endpoints below the
  checkpoint, then reads both complete vectors with EIP-1898 `requireCanonical:true`. The
  `(address, token, start_block)` proof is insert-only; failed reads retry after six hours and new
  jobs take priority over repeatedly failing ones. Manual reconciliation retries immediately.
  Legacy addresses and later-added tokens use the same original pin, never a current balance.
  Missing/unavailable/disagreeing evidence excludes the affected forwarder, fails the custody
  check and raises `TopupCustodyOpeningUnavailable` with chain/route tags and a count; other
  forwarders still run. Lowering discovery start requires a new proof. The target below applies
  once opening evidence exists. A token route added later already has post-issuance history:
  coverage records exact finalized ignored-transfer aggregates for unsupported tokens, and custody
  includes those amounts as soon as the token is routed. Legacy rejected deposits still count. No route-activation balance reset occurs.
  A forwarder with a non-final, non-reversed deposit at B is deferred until settled. Each sweep
  alerts `TopupCustodyCoverageIncomplete` with the count per chain/route when an excluding
  deposit is at least 24 h old (`--custody-unsettled-alert-after-s`, default `86400`). An
  independent timer keeps custody due when checkpoint progress stalls. The default detection
  target is checkpoint ≤10 min + coverage ≤60 min + custody ≤360 min, plus sweep runtime
  (about 7 h 10 min after finality with healthy endpoints and eligible forwarders).

## 3. Endpoints, retries, readiness, deploy

- Per endpoint: Alloy HTTP provider, redirects disabled, request timeout, CountingLayer,
  redaction, and one `RetryBackoffLayer::new_with_policy` that retries HTTP 429/503 and JSON-RPC
  throughput errors with backoff and **never retries Infura HTTP 402** (daily credit limit);
  402 marks verify not-ready until 00:00 UTC (5:00 PM PDT, 4:00 PM PST). No `FallbackLayer`; callers' loops
  are the only outer retry.
- A failing endpoint makes only its chain (or the price feature of routes observing it)
  not-ready (`topup_rpc_endpoint_ready`); `/healthz`, the API and other chains keep running;
  never a crash loop.
- Startup self-test = `topup rpc check`, both endpoints of every chain, real typed calls:
  `eth_chainId`; `latest`/`finalized` headers; typed transaction and receipt from the finalized
  block or up to seven earlier finalized blocks; `eth_getLogs({blockHash})` returning a log of
  that receipt (equality ignores only optional `blockTimestamp` metadata). If no log sample
  is found within that bound, only this sample probe passes without evidence; the
  remaining checks are still required: the real `coverage_logs` queries (1 000 synthetic
  recipients, `max_log_blocks`); EIP-1898 `requireCanonical` calls (token `decimals`,
  factory and Multicall3 code, price feeds) at the checkpoint; state at
  2 × the observed finalized lag. Contract identity and preflight boundaries use
  `min(read.finalized, verify.finalized)`, then read both numbered headers and require matching
  hash and timestamp. A height-only lag is not a disagreement in these checks. The runtime
  checkpoint advancement rule (§2.5) is unchanged.
- Deploy preflight runs that check through the real compose env path
  (`docker compose --env-file <candidate sealed env> -f <rendered compose> run --rm --no-deps
  topup topup rpc check …`, also for `restore-check`), replacing `docker run -e` in
  `deploy/preflight.sh`. A configured `sealed_key` missing from the sealed env or the compose
  mapping blocks the deploy. Sealing always submits the complete secret set.

## 4. Config schema

```yaml
max_attached_pending_refunds: 1           # required positive deployment cap; production uses 10
# hints_per_day: 80                     # optional; integer 1..1,000,000; production 300
# quote_snapshots_per_day: 60           # optional; same bounds; production 600
rpc:                                    # one entry per chain used by a route or a price source
  - chain_id: 11155111                  # u64, unique
    read:                               # required
      id: ankr-sepolia                  # [a-z0-9-]{1,40}, unique; metric label
      url: "https://rpc.ankr.com/eth_sepolia/{key}"   # https; {key} = one whole path segment or query value
      sealed_key: TOPUP_RPC_ANKR_KEY    # TOPUP_RPC_[A-Z0-9_]+_KEY
      max_log_blocks: 3000              # u32 ≥ 1 (measured)
    verify:                             # required; host ≠ read host
      id: infura-sepolia
      url: "https://sepolia.infura.io/v3/{key}"
      sealed_key: TOPUP_RPC_INFURA_KEY
      max_log_blocks: 3000
```

Staging also configures `84532` (`rpc.ankr.com/base_sepolia/{key}`, `base-sepolia.infura.io`),
`1` (`rpc.ankr.com/eth/{key}`, `mainnet.infura.io`) and `8453` (`rpc.ankr.com/base/{key}`,
`base-mainnet.infura.io`); its mainnets are price-only. Production keeps Ankr read on `1` and
`8453`, and verifies with `blockpi-mainnet` / `blockpi-base-mainnet` at
`https://ethereum.blockpi.network/v1/rpc/{key}` / `https://base.blockpi.network/v1/rpc/{key}`.
Production seals `TOPUP_RPC_BLOCKPI_ETHEREUM_KEY` / `TOPUP_RPC_BLOCKPI_BASE_KEY`, with
`max_log_blocks: 1000` for BlockPI's measured free 1,024-block cap.
Hint and fresh quote snapshot budgets use the optional deployment fields above, defaulting to
80/60; their resolved values appear in `topup config show`. Address and environment-wide
refund attachment caps use required positive deployment settings. The optional per-account
attached-pending concurrency cap defaults to one across modes. Cadences remain code constants. Older parsers reject the new H/Q keys, so rollback
must render the older kit with that release's verified configuration and original alert rules.
Deposit, factory and Safe limits are
operational caps with monitoring and stop actions in §5.2. Removed: `rpc_companies`,
`rpc_budgets`, `rpc_groups`, route `chain.rpc_groups`, price `rpc_group`/`rpc_group_b`,
`asset.backstop`, `--head-poll-interval-s`, `--finalized-poll-interval-s`,
`TOPUP_RPC_PROBE_DEBUG`. `topup config check` rejects missing or unknown fields, duplicate ids,
same-host pairs and bad templates.

## 5. Providers, measurements, budget

### 5.1 Verified limits and measurements

| | Ankr Freemium (shared read) | Infura Free (staging verify) |
|---|---|---|
| Quota | 200 M credits/month at 200 per EVM call = 1 M calls/month | 3 M credits/day; 80 per call, 255 per `eth_getLogs`; batch items billed each |
| Throughput | ≈1 800 req/min guaranteed | 500 credits/s (HTTP 429) |
| Exhausted | response not documented → generic errors → not-ready | HTTP 402, halted for the rest of the UTC day |
| Keys | 1 personal token → shared by both environments | API key limit 1 → staging only |
| Terms | Freemium "to try out premium features"; no production prohibition found (full ToS unverified) | Consensys terms forbid use "intended to avoid … usage limits or quotas"; no free-tier production prohibition found |

Sources: ankr.com/docs/rpc-service/service-plans; infura.io/pricing;
docs.infura.io/how-to/avoid-rate-limiting; docs.metamask.io credit-cost table; metamask.io/terms-of-use.

Keyed measurement, 2026-10-07 ~9:20 AM PDT, from an operator host, both providers on Sepolia,
Base Sepolia, Ethereum and Base, all passed: `eth_chainId`; `finalized`; token-scoped
recipient-topic logs over 1 000 blocks; address-less recipient logs over 100 blocks; EIP-1898
`eth_call` with `blockHash` + `requireCanonical` at finalized; state at finalized − 200 (Ethereum
chains) and − 1 300 (Base chains); a 1 000-recipient OR-list (returned the real Sepolia deposit);
3 000-block logs; full transaction fields (`accessList`, `yParity`). Infura serves Base finalized
state, so there is no third provider. Not yet measured: the staging CVM's egress, Ankr's
exhaustion response, address-less logs over 3 000 blocks (self-test covers it).

Measured with real keys, 2026-10-13: Ankr limits topic alternatives to ≤1,000 per position and
`topic0×topic2 ≤1,024`; coverage uses separate Transfer-recipient and factory-address queries.
Infura showed 429 bursts when shared with live staging. BlockPI free serves mainnets only,
requires a key for each chain in one account, and rejects log windows above 1,024 blocks
(despite the advertised 5,000). Production Ankr/BlockPI preflight passed five consecutive runs
at a configured 1,000-block window with archive mode off. dRPC free has a 101-block log cap and
staging preflight passed only 1/5; it is not part of the launch allocation.

BlockPI pricing pages specify 50M RU/month, 20 requests/s and 400 RU/s per endpoint; its RU
table and response-size surcharges are in [RPC operations](../../deploy/RPC.md#worst-case-pilot-budget).
See [RPC providers](../../deploy/RPC-PROVIDERS.md#measured-with-real-keys-2026-10-13) for the dated
measurement record, separate from pricing-page claims.

### 5.2 Worst-case daily budget (staging + production combined)

[RPC operations](../../deploy/RPC.md#worst-case-pilot-budget) is the authoritative budget:
five-minute read discovery, ten-minute dual checkpoints, hourly dual coverage, adaptive
19,200-block recovery (57,600 on Base), seven six-hour custody routes, opening captures, prices, deposits,
hints, factory receipt fallbacks, Safe proofs, refunds and S/L stock/turnover. Steady-state
coverage is `24·(k+1)` per Ethereum chain/endpoint; Base's hourly 18,000 blocks need seven times
that on Ankr/Infura and nineteen times on BlockPI.
New addresses start caught up; no daily lagging chunk or four daily catch-up rounds are billed.
An explicit 9,000-method/account/month recovery reserve replaces those terms.

Production uses 12,000 historical addresses on Ethereum but budgets at most 2,000 hot recipients,
and 1,000 on Base;
staging's historical cap is 1,000. The hot set counts addresses quoted in the last 24 hours or
with a deposit in the last seven days, across all states. Quotes can share snapshots, so Q does not
bound hot recipients. Per-chain DB gauges/alerts detect hot-set growth above 2,000 and rolling
issuance above 50 production/10 staging; pause new quotes/issuance or reduce discovery windows
without going below any route's maximum quote TTL. Opening captures reserve 300 production and
80 staging methods/endpoint/day at the full unbatched bound, separately from the extra-operation
reserve. See the
[runbook](../../deploy/runbooks/rpc-health.md#hot-set-and-issuance-budgets).

Normal Depth uses at most six head probes, three complete-evidence methods and one first
ancestry check/endpoint; Safe uses 3+3+1, Finalized 7+3+0. Two fresh valuation snapshots plus
cold discovery yield 15 Ankr or 19 verify methods/deposit. Full first-finality fallback consumes
recovery; later S rechecks retain the four-method bound and 86 checks/environment/day.
L retains 86 head methods/environment/day and its independent stock/entry limits of one.
Hints are charged separately in full despite their confirmation-only handoff savings; hint
proof never establishes final_at and Finalized policy keeps the normal full path.

Production D132/H300/Q600/F240/refunds10/10 and staging D10/H20/Q30/F30/refunds1/1 leave modeled
headroom of 11.21% Ankr, 66.22% Infura and 57.95% BlockPI, including monthly recovery.
D, issuance, factory and Safe limits remain operational; H/Q and historical address/refund caps
are atomic admission limits. Non-refund work uses ×1.1, refunds reserve all three transport
attempts; this is not headroom when every non-refund method exhausts retries. Keep provider
stop lines, monthly recovery ledger and the
[approved retry caveat](../../deploy/RPC.md#worst-case-pilot-budget) in force.

### 5.3 Latency and recovery targets

[RPC latency and recovery targets](../../deploy/RPC.md#latency-and-recovery-targets) define the
healthy-operation SLOs and backlog exceptions:

| Path | Scheduling target |
|---|---|
| Manual transfer | Discovery in 0–15 s for a fresh open quote in the first half of F, 0–60 s in the second; otherwise 0–5 min, then confirmation and processing |
| Admitted checkout hint | Instant processing path; seconds at route confirmation |
| Depth confirmation | About 4 s after expected depth when healthy; lag waits up to the current normal probe interval, at most 64 s, then L |
| Safe / Finalized confirmation | One 384 s epoch interval after the corresponding head meets the requirement, within the normal window |
| L confirmation after heads recover | Current 60 s / ten-minute / hourly interval by age, then processing; no checkpoint wait |
| Quote expiry / cancel / unpaid reservation release | ≤ about 70 min after qualifying finality |
| Known-deposit reversal / checkpoint conflict | ≤10 min, plus watch/RPC processing |
| Custody discrepancy | ≤ about 430 min (7 h 10 min) after finality, plus sweep runtime at the default six-hour cadence; settled, caught-up forwarders |
| Recovery from ≤24 h equivalent backlog | ≤12 h continuous healthy operation, within work allowances |

Fresh open quotes get an extra read-only discovery tick every 15 s while still before expiry.
Ticks between minute scans may only claim while under F/2, so a busy day keeps one-minute rounds for
its later quotes. The regular five-minute tick replaces the coincident fresh tick. An empty per-chain
set makes no RPC calls or budget claim. Persisted `daily_budgets` claims (`fresh_quote:<chain>`)
limit extra rounds to F=240/production chain/UTC day and 30/staging chain; failure consumes a
claim, restart does not reset it, and exhaustion silently falls back to normal discovery. F240
covers about 32 minutes of active quotes at 15 s, then two and a half hours at 60 s. Fresh rounds use
the same token/topic filtering, provisional insert and pending-view path. They re-read from the
normal fast cursor and never advance it, preserving five-minute discovery of all other hot
recipients. Only the existing dual-confirmation/coverage pipeline can publish dual evidence.
Actual fresh attempts have `workload="fresh_quote"` in `topup_rpc_calls_total` and still count
in existing persisted quota usage and the 80% business warning. Round outcomes and durable F
usage/limits expose empty/exhausted ticks; the business detector reports F exhaustion too.

`POST /v1/quotes/{id}/check` accepts an object client secret or merchant write key and quietly
acknowledges with 202. Only an open, unexpired quote qualifies. A bounded queue coalesces checks
by address, admits three/quote/rolling day with 15-second address spacing, and atomically claims
its own persisted UTC-day budget (production 100/chain, staging 10) before RPC. Failure consumes
admission; restart/restore retain it. The one-address read pass reuses the same filtering and
provisional pipeline, never advances the normal cursor, and adds no verify calls. Exhaustion
silently leaves normal discovery running. Actual `workload="quote_check"` calls remain in the
provider quota tallies. See [the merchant endpoint](../integration.md#on-demand-quote-checks).

Hint readiness, task budgets and confirmations still apply. Already unresolved deposits follow
the age-dependent recheck cadence; later-day evidence can wait up to an hour for the next check.
The ten-minute reversal target concerns newly due deposits. Conflicts visible only in full logs
may wait for hourly coverage. Payment windows and negative-evidence gates are unchanged:
in-window qualifying payments retain quote terms; late, partial and other unmatched payments
use fresh processing-time prices and screening uses the verified local lists at decision time.

## 6. DB changes and N-1

Fresh rounds use the existing daily budget table; on-demand check admission adds the expand-only
`quote_checks` history table, with SELECT/INSERT application grants and retained rollback history. The compatibility
floor remains `20261112000000` (production v0.13.5). For binary rollback use v0.13.5's retained
configuration without `discovery.fresh_quote_rounds_per_day` or `discovery.quote_checks_per_day`; rollback/restore does not erase F
usage, and re-upgrade continues from persisted claims.

Schema additions are expand-only with safe defaults/nullable confirmation fields and preserve
N-1 reads and writes; compatibility floor = N-1's maximum migration. The chain-read schema is:

```sql
CREATE TABLE chain_checkpoints (
  chain_id bigint PRIMARY KEY CHECK (chain_id > 0),
  block_number bigint NOT NULL CHECK (block_number >= 0),
  block_hash text NOT NULL, block_time timestamptz NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now());
CREATE TABLE chain_coverage (
  chain_id bigint PRIMARY KEY CHECK (chain_id > 0),
  through_block bigint NOT NULL CHECK (through_block >= 0),
  through_hash text NOT NULL, through_time timestamptz NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now());
CREATE TABLE daily_budgets (
  day date NOT NULL, name text NOT NULL, used integer NOT NULL DEFAULT 0 CHECK (used >= 0),
  PRIMARY KEY (day, name));
ALTER TABLE addresses ADD COLUMN dual_covered_through bigint CHECK (dual_covered_through >= 0);
ALTER TABLE deposits  ADD COLUMN dual_verified_at timestamptz;
ALTER TABLE quotes    ADD COLUMN cancel_requested_at timestamptz;
GRANT SELECT, INSERT, UPDATE ON chain_checkpoints, chain_coverage, daily_budgets TO topup_app;
```

Cursor updates are monotonic (`WHERE … < $new`). New tables go into the privileges test and
restore's table set; a restore without them restarts coverage at `min(created_block) − 1` with
every `dual_covered_through` NULL. `custody_opening_balances` and `custody_opening_jobs` are
also backed up and counted by restore checks. Opening proofs survive binary rollback; an
N-1 issuance is captured lazily at its own `created_block-1` on upgrade.

N-1 safety:

- N-1 never reads the new tables or columns. Rows N-1 inserts get NULL markers, so N re-covers
  their addresses and re-verifies their deposits. A cancel-requested quote is `open` with a past
  `expires_at`; N-1 expires it as `expired` (no money effect).
- N writes no `rpc_*` table and keeps `cursors.scanned_block/time` at the common complete
  boundary across addresses, never ahead of coverage,
  `confirmed_block` = fast cursor, `backfilled`/`backfilled_through` only for caught-up addresses,
  deposits, `flushed`, `flush_failures` with today's semantics; N-1's own sweeps, reconciliation
  cursors, watermarks, reviews and reorg ranges are untouched and stay valid for it.
- N refuses to start while any configured chain has `rpc_chain_state.frozen`, `awaiting_anchor`
  or `recovery_pending` (resolve with N-1 first).
- Proven by `deploy/local/rollback-drill.sh` (CI gate in `deploy-rollback.yml`), Anvil with two
  hostnames: real N-1 image → payments, credit, reconcile → N (migrate) → payments with and without
  hints, credit, finality, flush, a cancel, an expiry, a deposit-address **reissue with a lowered
  `created_block` and a historical payment to it**, a coverage round killed mid-way → N-1 → new
  payment credited, the historical payment recorded once, no duplicate events, finality, sweep,
  reconciler clean → N again: the reissued address is backfilled dual-source from its
  `created_block`, N-1-era deposits get `dual_verified_at`, same assertions.

## 7. Deleted and kept

Deleted:

- `crates/adapters/src/chain/evm/group/` (`mod.rs`, `tests.rs`, `budget.rs`, `rules.rs`,
  `transport.rs`, `metrics.rs`), `chain/evm/window.rs`; `EvmClient::from_group*`, `group()`,
  `independent_review_available`, `read_window`, member pinning, `KnownTransfer` reuse.
- `crates/topup/src/rpc_groups.rs` (and `psl`); `rpc_runtime.rs` probes, acceptance, anchors,
  recovery, availability monitor; `db/rpc.rs` except the `rpc_chain_state` start check and
  `sweep_epoch`; CLI `topup rpc recover`/`resume`.
- `scanner/mod.rs` single-source backstop, review loop and address sweeps; `scanner/head.rs`
  phase-locked head loop and reorg-range replay; `reconciler/mod.rs` `missing_deposits*`;
  `pricing/chainlink.rs` `confirm_block`/`agreed_block`; refund `finalized_nonce` "dropped" path;
  nonce-based reversal and the wall-clock quote expiry in `finality/mod.rs`.
- Tests `crates/topup/tests/{rpc_groups,rpc_entrypoints,rpc_query_plans}.rs` and group tests.
- Metrics: every `topup_rpc_*` except `topup_rpc_calls_total` and `topup_rpc_calls_since_seconds`.
- Config and flags in §4; `docs/design/rpc-failover.md` (replaced by `docs/design/chain-reads.md`).

Kept: `cursors`, deposit identity and insert rules, confirm/screen/credit/finality pipeline,
refund and treasury dual verification, other reconciler checks, `reconciliation_blocks` and its
lift, pending view, URL template and sealed-key rules, redaction, CountingLayer,
`api/rate_limit.rs`, governor.

Added: `ChainRpc {read, verify}`, coverage rounds, checkpoint, hint endpoints and task, daily
budgets; metrics `topup_rpc_errors_total{provider,chain_id,method,class}`,
`topup_rpc_endpoint_ready`, `topup_coverage_lag_seconds{chain_id}` (now − `through_time`),
`topup_addresses_lagging{chain_id}`, `topup_hint_total{result}`, `topup_daily_budget_used{name}`,
`topup_daily_budget_limit{name}`,
`topup_finality_unresolved{chain_id}` (current-stock gauge),
`topup_finality_unresolved_entries_24h{chain_id}` (DB-derived rolling-entry gauge: deposits
whose persisted `first_unresolved_at` is within the last 24 hours, including resolved ones).
L adds `topup_confirmation_slow{chain_id}` and `topup_confirmation_slow_entries_24h{chain_id}`,
both DB-derived gauges, using persistent `first_slow_at` for first entries.
Alerts: endpoint not ready 5 min, any disagreement, coverage lag > 2 h, reversal unproven,
quota run-rate (recording rules over `topup_rpc_calls_total` × provider cost tables, both
environments summed). Finality alerts separately sum each environment's chains: current stock
above one, `sum(topup_finality_unresolved_entries_24h) > 1` new entries, and
the existing one-hour age alert. Current stock uses `sum(topup_finality_unresolved) > 1`.
Scope selectors to one environment using scrape labels; either stock or rolling-entry alert
requires the quote-pause stop action (§5.2). Use the rolling-entry gauge directly for the exact
DB count; rechecks do not add entries, and resolution does not remove deposits from the window.
L has an independent ten-minute provider-lag alert and capacity alert when either environment's
current-stock or rolling-entry sum exceeds one; pause that chain's new quotes. It never uses
the S anomaly stop rule merely for height lag (§2.4).

Docs: architecture §0, §2 rule 7, §7, §8, §9 (cancel, snapshot cap), §13;
`docs/configuration.md`; `docs/integration.md` (hints, cancel, latency); `deploy/RPC.md`;
`deploy/rpc-alerts.yaml`; `deploy/phala.md`; environment `topup.yaml`/`compose.yaml`;
`deploy/preflight.sh`, `deploy/preflight-rpc.sh`, `deploy/local/*`, `deploy/tests/*`.

## 8. PR sequence

1. **docs(design): chain reads** — this document as `docs/design/chain-reads.md`.
2. **feat(rpc)!: read/verify endpoints, dual coverage, checkpoint** — §1–§4, §6, §7 server side,
   migration, rollback drill, compose-path preflight, env configs, docs, alerts, CHANGELOG
   `### Breaking (operators)` (config schema, cancel semantics, quote snapshot cap).
3. **feat(api,sdk): transaction-hash hints** — endpoints, task, caps, `@phala/pay`,
   `@phala/pay-react`, `@phala/pay-server`, `docs/integration.md`. Released together with PR 2.
4. **Staging adoption** (operator-authorised): seal the complete secret set with
   `TOPUP_RPC_ANKR_KEY` and `TOPUP_RPC_INFURA_KEY`, compose-path preflight, Deploy upgrade, §9.
5. **Production pilot config**: Ankr read + BlockPI verify with two chain-specific keys,
   after staging acceptance; staging retains Ankr + Infura.

## 9. Acceptance

Automated:

- Each R1 field forged on either endpoint (including `block_time` and nonce) → no credit;
  agreement → credit and `dual_verified_at`.
- Coverage: one endpoint omits a log → union records it; any request error → no commit;
  disagreement → no commit; coverage, markers and pending cleanup end at the scanned boundary,
  never the checkpoint ahead of it; the compat cursor uses the common complete boundary, with
  dual header evidence if it lags. First range includes `min(created_block)`; empty chain
  initialised before issuance.
- Unverified existing deposit in range (fast-path or N-1 row with forged `block_time`) →
  re-verified; mismatch after `detected` freezes the chain; marked rows are skipped.
- Reissued address with lowered `created_block` → dual backfill from it; only completed addresses
  marked; its quotes cannot expire until it is caught up.
- Expiry and cancel completion only after the address is caught up and coverage passes
  `expires_at`; reversal reopens the quote and reservation, then coverage closes it.
- Hints: deposit-address `chain_id` outside its networks → quiet 202; unmined, unrelated, other
  address, reverted → quiet, no record; duplicates and scanner-seen → one deposit; task call cap
  and deadline end the task; 81st task of a UTC day refused by `daily_budgets`; not-ready parks;
  shared API overload returns retryable 503 without reading the hint body.
- Quote snapshot cap → `price_unavailable` (retryable); never a stale price beyond 12 s.
- Retry policy: 429 retried; Infura 402 not retried, not-ready until 00:00 UTC; other chains
  and `/healthz` unaffected. Config check and compose-path preflight reject missing keys.
- Rollback drill N-1 → N → N-1 → N passes (§6).

Staging (48 h, real PHA/USDC/USDT payments on Sepolia and only USDC on Base Sepolia, checkout
and manual):

- Checkout hints use the independent fast path and credit in seconds at route confirmation;
  unhinted transfers are discovered in 0–5 min plus confirmation/processing. Verify the §5.3
  release, reversal and custody targets with healthy endpoints and caught-up addresses.
- Coverage lag ≤ 2 h in healthy steady state; no lagging addresses older than one day; zero disagreements;
  reconciler clean; every deposit final and `dual_verified_at` set.
- Shared Ankr, staging Infura and production BlockPI usage below their stop lines under §5.2
  caps and retry assumptions; provider
  dashboards agree with the recording rules and operational tallies include recovery work.
- Fault drill: wrong verify key → that chain not-ready, credit pauses, service up; restored →
  resumes. Recover ≤24 h equivalent backlog within the twelve-hour target in §5.3.

## 10. Operator accounts and keys

| Account | Key | Sealed name | Environments |
|---|---|---|---|
| Ankr (Freemium, one account) | the single personal token | `TOPUP_RPC_ANKR_KEY` | staging and production (shared quota) |
| Infura / MetaMask Developer (Free, one account) | the single API key; Ethereum, Sepolia, Base, Base Sepolia enabled; usage emails on | `TOPUP_RPC_INFURA_KEY` | staging only |
| BlockPI (Free, one account) | one key for Ethereum and one for Base; archive mode off; 1,024-block log cap, configured 1,000 | `TOPUP_RPC_BLOCKPI_ETHEREUM_KEY`, `TOPUP_RPC_BLOCKPI_BASE_KEY` | production only (shared account quota) |

No keyless endpoints. Do not open extra free accounts to raise quota.

## 11. Rejected alternatives

- Current A/B group framework: safety kept by R1–R5; scheduling, budgets, probes, watermarks and
  reviews deleted.
- Paid providers (Alchemy PAYG, Infura Developer): violate the $0 requirement.
- Alchemy free (10-block logs): unnecessary; Infura serves Base finalized state (measured).
- PublicNode (no state beyond ~128 blocks on mainnet/Base, no address-less logs), dRPC free
  (public-node pool, ~100-block range, batch ≤ 3), Chainstack Developer (100 blocks, no archive),
  QuickNode (1-month trial), 1RPC (relay with random upstreams and caching), Tenderly (Node RPC
  not in the free plan).
- Third source, quorum or in-process failover: excluded by the two-endpoint rule.
- Lower price-snapshot cadence or longer quote reuse: would weaken quote freshness; a hard daily
  snapshot cap with fail-closed quotes keeps the 12 s bound.
- Helios, own node, indexers/streams/webhooks, hot/cold address tiers: not needed within the
  pilot limits.
- Nonce binary search for reversals: not proof under EIP-7702.
