# Database migrations

Migrations run as the trusted database owner: `topup migrate` reads `DATABASE_URL` and refuses to
run unless that login owns the database (or is a superuser), so the application login never
migrates. Migrations are additive: never edit an applied
migration, and never squash again once any environment holds data.

## Concurrent queue indexes

The `20261028000000`–`20261028000002` RPC queue index migrations use SQLx 0.9's first-line
`-- no-transaction` directive and one concurrent DDL statement per up/down file. Multiple
statements in one message would still open a PostgreSQL implicit transaction. The replacement
review index is valid before the old index is dropped. Normal Deploy/`topup migrate` retries
recover only matching invalid indexes owned by these pending migrations, under the existing migration
advisory lock. Matching valid builds retain their OID; unrelated definitions fail closed. The cutover's
outer transaction commits before these concurrent operations. See the
[plan evidence and CLI recovery tests](../../../docs/design/db-api-query-plans.md).

## Scale cursors and indexes

The `20261029030000` migration adds scanner sweep and reconciliation work cursors without
changing existing rows or constraints. Scanner sweeps pin a block range, keyset position, and
RPC epoch; chain recovery invalidates a sweep by changing that epoch. A crash between a page's
ledger commit and its cursor save replays the page through the existing deposit identities.
Historical credit, address derivation, custody, and flush checks wrap their cursors after each
complete pass, so old rows remain eligible for verification. Post-restore row checks drain each
check's pages before reporting completion.

The `20261029030001`–`20261029030005` indexes build concurrently, one statement per migration.
Normal migration retries validate their definitions and recover interrupted builds using the
same mechanism as the RPC queue indexes. Previous service binaries can keep reading and writing
the existing schema while these additive migrations run.

The `20261029040000`–`20261029040002` account-scoped list indexes follow the same concurrent
build and retry protocol. They are expand-only and retain reads and writes from v0.9.2, whose
maximum migration is `20261029030005`, the compatibility floor for these additions.

The `20261029040003` heartbeat timestamp index follows that protocol and floor, preserving
`max(recorded_at)` and timestamp-ordered restore reads without assuming identity/time ordering.

The `20261106000000`–`20261106000001` discovery activity indexes use the same concurrent
build/retry protocol. Quote creation time and per-chain deposit block time bound the hot-set
activity union; keyset address pages contain at most 1,000 addresses. Every state is eligible.
These additions preserve the current compatibility floor and old reads/writes; binary rollback
keeps the indexes and uses its retained configuration and full-address RPC budget.

The `20261111000001` deposit observation-time index follows the same concurrent build/retry
protocol for the UTC-day D tally. `20261111000000` stores RPC day/endpoint/method cumulative
epoch counters. Monotonic upserts make background flush retries idempotent; daily usage sums
all process epochs, including those before a restart. These additions are expand-only; this
release's ignored-transfer accounting boundary below still requires restore-only rollback.

## Ignored transfer accounting

`20261110000000` records exact dual-agreed finalized amounts/counts per address/token/block,
including unsupported tokens that might gain a route later. Custody includes these immutable
totals through its pinned block, respecting the original issuance/opening boundary. Raw samples
are capped at 20 per address/token/UTC observation day; samples and daily counters expire after
30 days in bounded cleanup batches. Accounting totals follow the financial-record retention
policy and cannot be deleted while custody needs them. Growth remains proportional to distinct
tokens × addresses × blocks. The signed admin report exposes totals and available samples.

This release raises `COMPATIBILITY_FLOOR` to the combined schema maximum `20261112000000` and
declares restore-only rollback:
v0.13.4 cannot read the accounting totals. Its required Compose migration step rejects the floor;
bypassing the gate would cause custody mismatch, freezing the chain and stopping crediting.
The down migration preserves evidence. Recover using the pre-upgrade backup, its matching
image/config, and delivered-event reconciliation as described in the
[restore runbook](../../../deploy/RESTORE.md), then unfreeze after verification.

## Roles and privileges

`20261112000000` adds nullable, immutable `quotes.pricing_mode` (`stablecoin`/`spot`). New quotes
copy the attested route's mode. Historical, restored and old-binary rows retain `NULL` and stay
in the customer exposure sum; they cannot be backfilled. Unconsumed stablecoin quotes after
replacement/cancel request leave only the customer amount sum, retaining account/count
reservations. The expand-only down migration retains the field and trigger; the restore-only
floor above covers the combined release's schema maximum.

`20261105000000_alerts` adds the platform's durable alert instances and list/retention indexes.
It is expand-only and preserves the previous release's schema compatibility floor. Its down
migration drops only the new table. Resolved instances are pruned after 30 days in bounded
batches; active alerts and the append-only admin audit history are retained.

The service runs through the login role configured by `DATABASE_URL`. That login role must be a
member of the migration-created `topup_app` NOLOGIN role. Table owners and PostgreSQL superusers
remain trusted migration/operations identities. `BEFORE UPDATE OR DELETE` triggers on
`transitions`, `audit`, and `reconciliation_findings` stay in place as defense in depth against
accidental owner-side mutation.

Default privileges grant `SELECT`, `INSERT`, `UPDATE`, and `DELETE` to `topup_app` on every table
the owner creates; no application table grants `TRUNCATE`. The migration narrows that grant:

| Tables | `topup_app` |
|---|---|
| `sanctions_list_snapshots`, `sanctions_manual_entries` | `SELECT`, `INSERT`, `UPDATE` (verified snapshots and audited operator entries; retained on rollback) |
| `sanctions_list_addresses` | `SELECT`, `INSERT` (immutable publication identifiers) |
| `price_twap_observations` | `SELECT`, `INSERT` (immutable samples, isolated by safety policy) |
| `topup_migration_compatibility` (owner-written rollback ledger) | None |
| `transitions`, `audit`, `reconciliation_findings`, `heartbeat`, `events`, `quote_checks` | `SELECT`, `INSERT` (append-only) |
| `custody_opening_balances` | `SELECT`, `INSERT` (immutable dual-verified state before discovery) |
| `ignored_transfer_totals` | `SELECT`, `INSERT` (immutable finalized custody amounts) |
| `ignored_transfer_samples` | `SELECT`, `INSERT`, `DELETE` (bounded operational samples) |
| `ignored_transfer_daily` | `SELECT`, `INSERT`, `UPDATE`, `DELETE` (retained daily volume) |
| `custody_opening_jobs` | `SELECT`, `INSERT`; `UPDATE` of `attempts`, `next_attempt_at` only |
| `flushed`, `flush_failures` | `SELECT`, `INSERT` (finalized chain facts) |
| `reconciliation_blocks`, `deposit_address_client_secrets` | `SELECT`, `INSERT`, `DELETE` |
| `restores` | `SELECT`, `INSERT`, `UPDATE` |
| `restore_delivered_credits` | `SELECT`, `INSERT`; `UPDATE` of `discarded_at`, `discarded_by`, and `discard_reason` only |
| `restore_timeline` | `SELECT`, `UPDATE` |
| `restore_delivered_events`, `restore_deposit_tombstones` | `SELECT`, `INSERT` |
| `payment_settings_revisions` | `SELECT`, `INSERT` (append-only) |
| `payment_settings_cutover` | `SELECT`, `UPDATE` |
| `rpc_daily_usage` | `SELECT`, `INSERT`, `UPDATE` (monotonic epoch counters) |
| `rpc_chain_state` | `SELECT`, `INSERT`; `UPDATE` of `frozen`, `reason`, `awaiting_anchor` only |
| `rpc_window_reviews` | `SELECT`, `INSERT`; `UPDATE` of `reviewed_at`, `reviewed_by`, `replayed_at` only |
| `rpc_reorg_ranges` | `SELECT`, `INSERT`; `UPDATE` of `replayed_through` only |
| `rpc_recoveries` | `SELECT`; recovery audit writes require the owner |
| `_sqlx_migrations` | `SELECT` |
| `reconciliation_work_cursors` | `SELECT`, `INSERT`, `UPDATE`, `DELETE` |
| every other table | `SELECT`, `INSERT`, `UPDATE`, `DELETE` |

A migration adding a table that should not get the full operational grant must narrow it in the
same migration. `topup_app` also has `USAGE, SELECT` on `heartbeat_id_seq`. The database test
`application_role_privileges_match_the_documented_grants` checks every `public` table against its
list, so a new table fails it until it is listed there and, if narrowed, here.

## Tenancy

Every tenant table (`customers`, `quotes`, `deposit_addresses`, `addresses`, `deposits`,
`refunds`, `api_keys`, `webhook_endpoints`, `events`, `idempotency_keys`, `account_limits`,
`retiring_webhook_keys`, `payment_settings_revisions`, `payment_settings_state`, and the
account-owned `treasuries`)
carries `account_id`, and the mode-bearing ones `livemode`. Merchant queries are built from a
server-side scope of both (`crate::tenancy::Scope`); the chain workers and the admin API act for the
platform and read across accounts. Composite foreign keys, `(parent_id, account_id, livemode)`
referencing a unique key of the parent, make a quote agree with its customer, an address with its
quote or deposit address, a deposit address with its customer, a deposit with its address and
customer, and a refund with its deposit, so no write can join
two accounts or two modes. `transitions`, `pending_transfers`, `flushed`, `flush_failures`, and
`webhook_deliveries` have no `account_id` and are reached only through their scoped parent.

The permissions each API key kind holds are in code (`crate::tenancy::Principal`, design D13),
beside the routes that require them; `20261021120000_atomic_idempotency` dropped the
`permissions` table that held them.

## Points the schema does not show on its own

- `accounts.public_id` is generated from `id`: `acct_` and its 32 hex digits.
- `addresses.treasury` is the forwarder's clone argument, the only address it can pay: the
  account's current treasury of the chain when the address was issued, kept for good.
- `addresses.created_block` defaults to zero, which makes the first scanner pass check the full
  chain history before setting `backfilled`. Quote creation sets it from the chain's committed
  cursor instead.
- `deposits.confirmations_at` is when the transfer reached the required confirmation and was
  recorded; `final_at` when both providers showed it at `finalized`.
- `events.data` is rendered in the transaction that changes its object, a snapshot of the object
  when the event happened, with `previous_attributes` on `*.updated` events; it is never
  re-rendered, so every endpoint, retry, resend, and read gets the same body.
- `pending_transfers` is display-only, written by the head scan and cleared by the finalized
  scanner's cursor advance. Nothing that affects money reads it.
- `quotes.metadata`, `deposits.metadata`, and `refunds.metadata` (`20261006080000_metadata`) are
  Stripe's metadata, checked by `metadata_is_valid(jsonb)`: an object of at most 50 strings with
  keys of 1 to 40 characters without `[` or `]` and values of 1 to 500 characters (an empty value
  unsets a key, so none is stored). A deposit is inserted with its quote's metadata. The same
  migration grants `deposits.write` to every holder of `quotes.write`.
- The heartbeat RPO target is the code constant `topup::heartbeat::RPO_SECONDS`, not a column.
- A `chain` reconciliation block written by the address-derivation or the per-forwarder custody
  check freezes that chain at runtime: pumps leave its deposits waiting, its scanner pauses, and
  quote creation answers `400 chain_frozen`; the service keeps serving other chains. No check
  writes the `address` scope since the flusher is gone. An operator lifts a block with the
  admin-signed
  `POST /v1/admin/reconciliation_blocks/{block_key}/lift` and a `reason`: it deletes the row and
  writes an `audit` row carrying the removed block in one transaction.

## Migration history

Each migration, in the order it applies.

`20261004000000_multi_tenant` is the base schema: docs/design/multi-tenant.md §14 on top of
docs/architecture.md §6. The pre-tenancy history (`20260922000000_initial_schema` through
`20261003000000_fast_credit`) was squashed into it without a data migration, because no
environment holding that history is kept: Phala's staging was reset for it
([deploy/phala.md, "Staging reset"](../../../deploy/phala.md#staging-reset-human-only)) and
production was never deployed. It runs only on an empty database; on a database that still holds the old history the
migrator refuses to start, because the applied versions are missing from the binary.

`20261005040000_chain_sourced_sweeps` (design PR 4) removes the operator flusher: `flushes`,
`flush_exclusions`, `deposits.flush_id`, the `flush` pause scope, and the treasury-inflow totals
of `reconciliation_custody_cursors`. It recreates `flushed` as the chain-sourced record of design
§14, adds `flush_failures` and `addresses.deployed_block`, and indexes credited deposits by
address for the sweep linkage.

`20261006000000_operator_onboarding` applies the 2026-09-28 amendment of the design (operator
onboarding, API only; design PR 5): it drops what `20261004000000` created for the dashboard
(`users`, `identities`, `passkeys`, `recovery_codes`, `memberships`, `invitations`, `sessions`,
the `role:*` grants, `accounts.business_profile`, `country`, `tos_acceptance`, `live_access`, and
the `user` audit actor), drops `request_signing_keys` and the per-object `quotes.idempotency_key`
and `refunds.idempotency_key`, and adds `accounts.contact`, `accounts.due_diligence`,
`events.actor`, and `api_keys.created_by` as the creating key id or `admin`.

`20261006080000_metadata` adds Stripe's metadata to quotes, deposits, and refunds, and grants
`deposits.write` to every holder of `quotes.write`
([schema notes](#points-the-schema-does-not-show-on-its-own)).

`20261007000000_deposit_addresses` restores deposit addresses (docs/design/multi-tenant.md §5a):
`deposit_addresses`, `addresses.deposit_address_id` with `addresses.quote_id` now nullable and
exactly one of them set, `account_limits.max_active_deposit_addresses`, and the
`deposit_addresses.read` and `.write` permissions. Its down migration refuses to run once a
deposit address exists.

`20261009000000_merchant_refunds` (design PR 9) replaces the operator refund workflow with the
merchant's two-step flow (design D5): statuses `pending`, `succeeded`, `failed`, `canceled`;
`chain_id`, `destination_address` (was `to_address`), `log_index`, and `failure_reason`; one
refund per transfer log (`refunds_transfer_unique`, over pending and succeeded refunds). It drops
`requested_by`, `approved_by`, `route`, `tx_version`, `confirmed_at`, the natural-key replay index,
and `refund_payment_claims`. Existing rows map `confirmed` to `succeeded` and every other status to
`pending`.

`20261010000000_one_deposit_address` applies the owner's 2026-09-28 decision of one deposit
address per customer across all chains and assets: it drops `deposit_addresses.chain_id`, `asset`,
and `route`, makes the version and the active address unique per customer, lets a deposit address
own one `addresses` row per chain (at most one without `superseded_at`, the current network), and
adds `addresses.superseded_at` for a network replaced after a treasury change, which stays watched
and credited. It refuses to run, and so does its down migration, while any deposit address exists
(none was issued in the per-chain shape). It is numbered after `20261009000000` so that it applies
after the refunds migration on a database that already has it.

`20261011000000_webhook_keys` (design PR 6) adds per-account, per-mode webhook keys (design D11):
`retiring_webhook_keys` keeps a rolled key version signing beside the new one until its
`expires_at`, and `accounts.webhook_key_version` is checked to hold a positive integer per mode.
No secret is stored: every key is derived from dstack at `settlement/{acct}/{live|test}/v{n}`.

`20261012000000_treasuries` (design PR 7) puts the `treasuries` table of `20261004000000` to use
(design D10): it adds `livemode`, `kind` (`eoa` or `contract`), and the lifecycle `applied_at` and
`replaced_at` (with `canceled_at` and its `cancellation_reason`, `requested` or `sanctioned`: pending,
current, replaced, canceled), indexes current treasuries by `screened_at` for the daily
re-screening, makes the proof and
`created_by` columns required, and allows one pending change and one current treasury per account,
mode, and chain. `treasury_challenges` holds the single-use EIP-4361 nonces, bound to the account,
mode, chain, and address, with the message issued. It indexes deposit address networks by account,
mode, and chain for the replacement a treasury change makes, and allows `treasury` event objects.
It refuses to run, and so does its down migration, while any treasury exists.

`20261013000000_webhook_endpoints` (design PR 8, numbered after design PR 7's
`20261012000000_treasuries`) lets merchants manage their endpoints:
`webhook_endpoints.description`, `metadata` (Stripe's, `metadata_is_valid`), and `deleted_at` (a
deleted endpoint is kept for the notice of its deletion), `disabled_reason` limited to `gone` (a failing
endpoint is never disabled), and one to 100 `enabled_events`. `webhook_deliveries` gains
`failed_at` (delivery stopped: a `410`, or the endpoint disabled or deleted), and `url` (an
endpoint's notice of its own change, sent to its previous URL whatever its status), with the
pending index per endpoint. `events.object_type` admits `webhook_endpoint` beside PR 7's
`treasury`, and
`events_scope_type_created_idx` serves `GET /v1/events?type=`. Its down migration discards
endpoint events and deleted endpoints.

`20261014000000_api_vocabulary` (design PR 10) adds `accounts.self_paused_scopes`, the merchant's
own `quotes` pause through `POST /v1/account/pause` (design §12), kept apart from the operator's
`paused_scopes` so a merchant's resume never lifts an operator pause;
`deposit_address_client_secrets`, the SHA-256 of the newest client secrets of each deposit address,
which read its public view (scoped through `deposit_addresses`, never updated); `flushed.id`, a
generated UUID of each event's identity that is the sweep's API id; and the `forwarders.read`
permission of `GET /v1/forwarders`. Its down migration folds a merchant's own
pause into `paused_scopes`.

`20261015000000_api_conformance` (the design's "API conformance" amendment) makes events
snapshots written once: `events.request_id` and `idempotency_key` record the API request behind an
event (`NULL` for the service's workers), a `NOT VALID` check requires `data.object` on every new
row, and `topup_app` loses `UPDATE` and `DELETE` on `events`. It renames the treasury events
`account.treasury.pending|updated|canceled` to `treasury.created|updated|canceled`, in stored
events and in endpoints' `enabled_events`, adds `webhook_endpoints.last_attempt_at` and
`last_attempt_status` (the endpoint's delivery health), and indexes undelivered deliveries by event
for `GET /v1/events?delivery_success=false`. Its down migration restores the grants and names.

`20261016200000_funds_direction` (the design's "launch hardening" amendment) issues restricted
keys: it removes `account.write` and `endpoints.write` from `key:restricted` in `permissions`
(restricted keys never manage keys, treasuries, webhook endpoints, webhook keys, or account
settings) and checks that `api_keys.permissions` is a JSON array. It adds
`treasuries.crediting_paused_by` (`merchant`, `operator`), the per-treasury crediting pause that
holds deposits to forwarders over the address, and `events.signing_key_version`, the retired
webhook key version that signs a key roll's `account.updated` whenever it is delivered. Its down
migration revokes restricted keys.

`20261017000000_ledger_correctness` applies the ledger correctness amendment of the design: it
renames `refunds.log_index` to `receipt_log_index`, the paying log's position in its receipt (a
pending refund's named log, block-wide until now, is cleared so any matching log pays it), adds
`refunds.paid_at` and the transaction's `tx_from` and `tx_nonce` kept when first read, and the
`transaction_dropped` and `transaction_not_found` failure reasons; adds
`deposits.finality_check_at`, the finality watch's per-deposit recheck time, with the unfinal
index extended to `(chain_id, block_number, id)`; and adds `accounts.max_unfinalized_credit`
(cents, default 100 000) with an index of credited deposits not final. Its down migration returns
refunds failed as dropped or never seen to `pending`.

`20261018000000_restore_mode` adds restore mode (architecture §14, design §13):
`restore_timeline` holds the PostgreSQL timeline the service last acknowledged (first the one the
migration runs on), so `topup run` finds a restore by a newer timeline; `restores` holds each
detected restore, and the one without `unfrozen_at` is the freeze (at most one, a partial unique
index), with the restore point and each chain's restored cursor; `restore_delivered_events` marks
the events imported from merchants' records as delivered after the restore point. Its down
migration drops the three tables and leaves imported events in `events`.

`20261019000000_account_limits` reads the open-quote caps from `account_limits` (design §12)
instead of the route file: `max_open_quotes`, `max_open_minor_account`, and
`max_open_minor_customer` become nullable, a null keeping the mode's default as
`max_active_deposit_addresses` already did, and `quotes_open_exposure_idx` indexes the open
reserved quotes per account and mode for the exposure check. Its down migration writes the
defaults into null caps before restoring `NOT NULL`.

`20261020000000_resumable_backfill` adds `addresses.backfilled_through`, the last block through
which the scanner committed an address's one-time backfill (architecture §8): a failed pass, a
restart, or a provider refusal resumes the backfill after it instead of reading the address's whole
range again, so a backfill longer than one provider budget still completes and the chain's
finalized cursor moves on. Its down migration drops the column; an unfinished backfill then restarts
from the address's creation block.

`20261021030000_claimable_deposits` narrows `deposits_claimable_idx` to `detected` and
`confirmed` deposits, the only ones the pump claims: a credited deposit waits for a finalized
`Flushed` event, which the scanner and the finality watch apply, so credited deposits that are
never swept no longer sit at the head of every claim's scan. Transitions the pump wrote for
credited deposits before (`flush_not_confirmed` waits) are kept: `transitions` is append-only.
Its down migration restores the index over every non-terminal state.

`20261021120000_atomic_idempotency` makes idempotent requests atomic (architecture §12): it adds
`idempotency_keys.owner`, the request that holds a key, a fresh id per claim that a takeover
replaces, so only the owner saves a response, in the transaction of the request's changes. It also
drops `permissions`: a secret key holds every permission and a restricted key all but
`api_keys.write`, `treasury.write`, `endpoints.write`, and `account.write`, now in code. Its down
migration recreates `permissions` with those grants and drops `owner`.

`20261021130000_deposit_revisions` lets a receipt position take a new deposit after its deposit was
reversed because another transfer is final there (architecture §7): `deposits.revision` counts the
deposits recorded at the position before a row (0 for every existing one, whose id is unchanged),
`deposits_chain_event_unique` becomes `(chain_id, tx_hash, receipt_log_index, revision)`, and the
partial unique index `deposits_chain_event_live_unique` keeps at most one deposit that is not
reversed per position. Its down migration refuses to run once a deposit with a revision above 0
exists.

`20261021160000_restore_correctness` keeps a restore from changing what merchants were told
(architecture §14, design §13): `restore_delivered_credits` holds the credit of each deposit in a
signature-verified delivered `deposit.credited` or `deposit.reversed` imported after a restore,
which the confirm step values the re-derived deposit at (a deposit whose transfer contradicts it is
held until the operator discards it, `discarded_at`); `quotes.restore_id` marks a quote re-issued
from the merchant's record, whose locked price is never applied. Its down migration drops both;
run it only while no re-issued quote is open.

`20261023000000_current_invariants` makes the invariants the service assumes of its rows
constraints, so a row that breaks one fails the migration instead of a worker: a deposit carries
its transaction's `tx_from` and `tx_nonce` unless it is a reversed deposit restored from a delivered
event, every event's `data` holds its `object`, and a deposit's snapshot carries its
`receipt_log_index`, `revision`, `block_hash`, and `block_time`. Its down migration drops them.

`20261026000000_rpc_groups` adds accepted public configurations, reviewed member genesis
evidence, persistent head/cursor anchors, chain freeze/recovery epochs, immutable numeric
window selectors with independent review markers, and owner-written recovery audits. Existing
0.6 height-only cursors require A/B hash agreement before runtime progress. Recovery preserves
old evidence and repairs derived address/backfill progress under the exclusive writer lock; see
[the RPC runbook](../../../deploy/RPC.md).

## TWAP observation expansion

`20261029000000_uniswap_twap` adds independent, append-only service observations for the pinned
Ethereum PHA/WETH pair. It does not change existing rows, columns, constraints or grants.
Quote, credit and sampler workers serialize insertion by the complete guard rail policy and keep
at most one new sample per minute. Samples survive restarts and protocol-aware compatible binary
rollback; the down migration is intentionally a no-op. Compatibility floor remains `20261028000002`,
so compatible N-1 can ignore the new table and ledger entry with its previous configuration.
The inherited 0.9.0 declaration requires restore for legacy 0.8.x; its N-1 gate runs in `declared`
mode and skips old-image startup. Changing policies starts a separate window.

`20261030000000_chain_reads` adds dual checkpoints, chain/address coverage, deposit
verification markers, deferred cancel requests, and atomic UTC daily budgets. It preserves
N-1 tables, columns, defaults, and writes. Binary rollback keeps these additions; its down
migration is a no-op. The compatibility floor remains `20261029030005`, verified against
the published v0.9.2 migration set. `chain_checkpoints`, `chain_coverage`, and `daily_budgets`
grant only SELECT, INSERT and UPDATE to `topup_app`.

`20261031000000_dual_compat_cursor` is an expand-only forward repair of the cursor trigger
and existing compatibility cursors. Its down migration is a no-op; the compatibility floor
stays at `20261029030005`. The cursor is no longer monotonic: an upgrade, restore or reissue
that lowers `created_block` can expose unscanned history, so the compatibility cursor must
rebase to the boundary reached by every address and clear `scanned_block_time`. N-1 pauses
expiry while that time is NULL and rescans from the lowered cursor. N publishes an agreed
time only in the transaction that commits the corresponding dual address markers and coverage.

`20261101000000_sanctions_lists` adds only verified OFAC snapshots, their digital-currency
identifiers, and audited manual sanctions entries. The newest activation is active, and all
snapshot evidence is retained. The down migration is a no-op; the compatibility floor and
persisted `sanctioned` / `sanctions_inconclusive` values stay unchanged. v0.9.x ignored these tables
and supplements and used the stale oracle; v0.10.0 introduced verified SDN screening.
The later v0.13.0 schema break is now the
[rollback floor](../../../deploy/README.md#rollback-compatibility); going below it requires restore.
For supported rollback targets, verify snapshot freshness, supplements and re-screening before
resuming screening-dependent processing, using the retained verified configuration and kit. See the
[sanctions runbook](../../../deploy/runbooks/sanctions-list.md#n-1-rollback).

`20261103000000_confirmation_bounds` adds default-zero normal head/receipt counters and nullable,
immutable confirmation deadlines and slow-lane entry history. The shared read claim reserves
counters, due time and the existing five-minute lease before RPC; normal/L and unresolved S never
restart a budget. `confirmation_terminal_transition_id` links the current final marker to the
complete terminal proof written in the same transaction by the new evidence path. Price-only
retries retain that exact reference and marker. Reuse requires full transfer identity and a proof
created at or after the first unresolved entry, if any. An N-1 final-marker rewrite invalidates
the reference; an unlinked legacy marker or stale S proof remains watcher-owned.
Additive SQL functions share watcher eligibility and terminal-proof lookup with the pump and DB
metrics, including detected S rows with an older final marker. Its down migration keeps all
history and money state. N-1 can read/write the expanded schema but uses its old RPC allocation.

`20261104000000_fixed_address_quotes` is a declared breaking change. It backfills every
quote's required `address_id` from its historical address, introduces `(window_start, expires_at]`
and `replaced_by`, and backfills lock-priced deposits' `quote_id` (reversals included).
Historically reissued quotes get empty windows so their unsigned prices cannot apply. New quotes reuse customer
networks; historical addresses stay watched. The compatibility floor is raised to this migration.
No rollback to 0.12.2 is supported; restore a verified pre-upgrade backup to run v0.12.x.

## Event-driven refunds (`20261107000000`)

Adds durable receipt inclusion hints, hourly verify probe times, original-origin attempt state
(including up to three pre-inclusion attempts),
verification attempt counts and one optional replacement candidate with a bounded eight-pass
counter and epoch timestamp. After exhaustion and 24 hours, only an explicit POST can renew
that candidate or supply another, at most once per 24 hours per attachment. Earlier identical
re-POSTs are idempotent no-ops; the worker never renews it. Existing pending refunds
resume inclusion probing at their existing due time; no status or reservation is changed.
Replacement resolution requires dual finalized receipt and sender/nonce proof. The down migration
removes scheduling and candidate state only; terminal refund objects and evidence remain valid.
The previous release can read the added columns but resumes its older polling cadence.

## Custody opening balances

`20261108000000_custody_openings` records immutable balance evidence per address, token and
inclusive discovery start, plus durable bounded capture jobs. Only retry scheduling is mutable;
proofs and their canonical pin cannot be updated or deleted by `topup_app`. New issuances start
at current agreed checkpoint plus one and need no synchronous RPC. Existing and reissued rows
use their own historical start; a missing proof fails custody incomplete with a named alert.
The down migration preserves both tables for binary rollback and future recapture.

## Hint confirmation handoff

`20261109000000_hint_confirmation` adds optional JSON evidence holding both independently
completed Depth/Safe hint receipts and confirmation heads (finalized horizons are zero;
terminal is false). It never establishes `final_at`; the pump explicitly suppresses hint-sourced
finality. Finalized-policy hints store no proof and use normal fresh dual confirmation.
A trigger clears the hint when deposit identity/inclusion changes, unresolved state changes,
or the row leaves `detected`. The pump validates current policy and fresh dual canonical
headers before reuse and falls back to full dual reads on invalid proof. The down migration
preserves this additive column and trigger for binary rollback; N-1 ignores the evidence
and retains its previous confirmation RPC cost.

## On-demand quote check admission

`20261113000000_quote_checks` adds append-only `(quote_id,address_id,checked_at)` history with
SELECT/INSERT application grants. Address locks serialize admission across quotes; history
bounds checks to three per quote/rolling 24 h and 15-second address spacing. The existing daily
budget table holds separate per-chain caps, committed in the same transaction before RPC.
The expand-only table is included in restore counts; the down migration deliberately preserves
history. Compatibility floor stays `20261112000000` (v0.13.5); N-1 ignores the table. Binary
rollback uses its retained config without the new discovery keys and re-upgrade resumes counts.

## Legacy RPC tables

`20261227000000_drop_legacy_rpc_tables` drops `rpc_config_acceptances`, `rpc_member_validations`,
`rpc_watermarks`, `rpc_role_bindings` and `scan_address_sweeps`, the state of the RPC group framework
that chain reads replaced in v0.10.0. No release since references them, so N-1 (v0.15.0) runs on the
new schema. `rpc_recoveries` stays: it is an audit record under the retention policy. The down
migration recreates the empty tables with their constraints and grants. The compatibility floor
rises to `20261113000000`, v0.15.0's newest migration.

## Legacy deposit cursors

`20261228000000_drop_reconciliation_deposit_cursors` drops a table that no code reads or writes;
the reconciler's position is in `reconciliation_work_cursors`. N-1 (v0.16.0) does not reference it, so
it runs on the new schema. The down migration recreates the empty table with its constraints and
grants. The compatibility floor rises to `20261227000000`, v0.16.0's newest migration.
