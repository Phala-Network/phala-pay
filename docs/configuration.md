# Service configuration

This page is the reference for `topup`, the service binary of Phala Pay, self-hosted crypto payments
software: its commands, its configuration file, its flags, and the environment variables it reads. A deployment's configuration file is committed in its
environment directory in the operator's environment repository, for example
`production/topup/topup.yaml` (Phala's staging:
`deploy/environments/phala-network/staging/topup-okms/topup.yaml`), and inlined into the attested
compose. A change is therefore a pull request and a Deploy `upgrade`
([deploy/README.md, "Attested settings"](../deploy/README.md#attested-settings)). In Phala's
regular service compose, the environment variables are the database login's and the two kinds
of secret the owner seals into
the CVM's encrypted environment: `SENTRY_DSN` and the configured RPC keys. Production uses
Ankr read + BlockPI verify and seals `TOPUP_RPC_ANKR_KEY`, `TOPUP_RPC_BLOCKPI_ETHEREUM_KEY` and
`TOPUP_RPC_BLOCKPI_BASE_KEY`; staging uses Ankr read + Infura verify and seals
`TOPUP_RPC_ANKR_KEY` and `TOPUP_RPC_INFURA_KEY`
([deploy/README.md, "Sealing the secrets"](../deploy/README.md#sealing-the-secrets)). The design
is in [design/deploy-config.md](design/deploy-config.md).

## API admission limits

Topup receives the client source address through gateway and dstack-ingress PROXY v2
passthrough. Authentication uses a transient failed-auth bucket per source IP; further protection comes from the
authenticated account-and-mode limits (100 requests/s live, 25 test, and 500 test requests/s
across accounts), the `client_secret` object limits (120 reads/minute), the pre-authentication
database gate, the global limit of 256 concurrent API requests, and the Phala gateway's per-app
connection cap (configured by Phala; value not confirmed).

Well-formed, checksum-valid Bearer keys wait at most 250 ms for an authentication slot. Slots
are half the database pool, with a minimum of one, and cover the restore freeze check and API-key
lookup only. A full gate returns `503 unavailable` with `Retry-After: 1`; malformed or
checksum-invalid keys return `401` before taking a slot, subject to the source bucket below. Anonymous `client_secret` reads use
their own slots; `/healthz` and admin authentication do not use this gate. The service admission
limits are built in, with no new configuration setting.

Before database admission, each Bearer request reserves a token from its source IP's 20-token
failed-auth bucket, refilling one token every three seconds. A genuine `401` spends the token;
success, server errors, overload and request cancellation refund it. Exhaustion returns `429
rate_limit` with `Retry-After: 1`. Unknown key hashes have a 60-second negative cache; cached
misses consume no database slot. Revoked and expired keys are not cached. Committed key
creation, roll and recovery invalidate the matching entry, including a miss still in flight.
Direct repository users must call `ApiRateLimiter::invalidate_api_key` after committed issuance.
Each map has a hard 4,096-entry bound. When active sources fill the map, untracked sources
continue through the existing database auth gate; tracked sources retain their limits. A full
unknown-key cache stops adding entries until expired ones can be pruned. IPv6 sources share
one bucket per /64; IPv4-mapped IPv6 addresses use the corresponding IPv4 bucket.
Addresses are held only in memory, never logged. The bucket uses `ConnectInfo`, including the
PROXY v2 source; `X-Forwarded-For` and `X-Real-IP` cannot choose it. Requests without connection
metadata share a fallback bucket. Anonymous `client_secret` reads retain their existing limits.

Authentication shedding increments the label-free `topup_merchant_auth_shed_total` counter.
These 503 responses precede idempotency admission and do not save a result. Retry after the
advertised delay with the same `Idempotency-Key` and body; both official server SDKs already do
this within their bounded retry policy. Repeated shedding calls for checking database latency,
pool pressure and request concurrency before adjusting capacity.

Topup's private `--proxy-protocol-bind ADDR` listener (8082 in the shipped compose) is enabled
with gateway PROXY on 443; restore-check and the template leave it off.
It requires a PROXY v2 header on every connection,
reads each header concurrently with a five-second deadline (at most 256 pending headers), and
passes the source socket address into Axum's `ConnectInfo<SocketAddr>` on the same router.
LOCAL and unspecified-address headers use the peer socket address. Invalid, missing, and timed-out
headers close the connection with a generic diagnostic; topup never records client addresses in
tracing or Sentry. The existing plain HTTP listener and healthcheck on 8080 stay unchanged.

Expose the private listener only to a trusted ingress hop: PROXY headers assert an address
without authenticating it. Client-supplied `X-Real-IP` and `X-Forwarded-For` remain untrusted.
The service's attested gateway `port_policy` enables `pp:true` on 443 with `restrict_mode:false`;
gateway PROXY v2 and ingress ACCEPT/SEND must stay aligned in one app-compose update
([Custom domain](../deploy/README.md#custom-domain)).
The source address is used only for the transient failed-auth bucket described above.

Transaction-hash hint processing has no per-IP task limit. Quotes allow at most three submissions
per rolling 24 hours; reusable deposit addresses keep 3/minute and 10/day. Tracking is bounded
to 4,096 objects in total, with at most three instants per quote; new objects are ignored when
the map is full until expired entries can be pruned. Further controls are the configured
`hints_per_day` cap per environment per UTC day
(300 production, 20 staging; default 80), and at most
four tasks in flight. Request bodies are read only after the shared 256-request concurrency gate
admits the hint, at most 64 at once so that slow senders leave the rest of the gate to other
requests; overload of either limit returns `503 unavailable` with `Retry-After: 1`. Admitted hints retain
quiet `202 received` responses. Merchant-key hints share the failed-auth bucket and database authentication gate above.
dstack-ingress uses HAProxy in TCP mode and forwards to `topup:8082` with PROXY protocol;
client-supplied forwarding headers are not trusted.

## Commands

`topup --help` lists them; each takes `--help`.

| Command | Purpose |
|---|---|
| `topup run --config FILE` | The service: the HTTP API and every worker loop. |
| `topup migrate` | Applies migrations as the database owner. Incomplete payment settings cutovers must be completed on 0.9.x before upgrading. |
| `topup config check [--secrets] [--require-sentry] FILE`, `topup config show FILE` | Validates a configuration file without any secret; prints it resolved, as JSON with every route default written out and each keyed provider's URL still carrying its `{key}`. `--secrets` also checks each configured `sealed_key` against its URL and prints no value. `--require-sentry` checks `SENTRY_DSN`. |
| `topup route validate FILE`, `topup route show FILE` | The same for one route file (`examples/`, the sandbox template). `--template` permits the zero factory and implementation placeholders of a deployment template. |
| `topup rpc check --config FILE` | Checks both endpoints with typed production calls through their sealed credentials; prints endpoint ids. |
| `topup reconcile --config FILE` | Runs one reconciliation pass and exits. |
| `topup attest --nonce HEX --account acct_… [--live] [--version N]` | Prints the attestation evidence that `GET /v1/attestation` returns to that account. |
| `topup guest-info` | Prints dstack guest info. `topup guest-info serve` serves only `GET /Info` on a private network. |
| `topup alert-test --alert NAME` | Sends a synthetic alert to staging Sentry. Requires `SENTRY_DSN`. |
| `topup keys --backup-dir DIR --owner-dir DIR --app-dir DIR` | Derives the backup key and the database credentials from dstack into tmpfs files. |
| `topup heartbeat` | Records the RPO heartbeat every `--interval-s` seconds (60 by default). |
| `topup healthcheck` | Exits zero only when the local API answers `GET /healthz` with `200`. |
| `topup restore-check --config FILE [--report FILE]` | Validates a restored database and runs the post-restore reconciliation ([deploy/RESTORE.md](../deploy/RESTORE.md)). |

## The configuration file

When upgrading to serde-saphyr 3, remove quotes around numeric and boolean settings, for example
change `max_attached_pending_refunds: "2"` to `max_attached_pending_refunds: 2`. Quoted and
block scalars are strings unless explicitly typed with a standard tag such as `!!int`. Use plain
field names and run `topup config check` with the new binary before deploying.

One YAML file, parsed with unknown fields refused, holds every public setting of a deployment:

```yaml
environment: staging                       # the Sentry environment: also selects the price licensing gate
max_attached_pending_refunds: 1             # required positive deployment cap; production uses 10
max_refund_attachments_per_day: 1           # required rolling 24-hour deployment cap
# hints_per_day: 80                       # optional; environment-wide per UTC day
# quote_snapshots_per_day: 60             # optional; per price chain per UTC day
discovery:                                # optional; defaults shown
  quote_window_hours: 24
  deposit_window_days: 7
public_origin: https://pay-api-staging.phala.com
admin_key:
  id: admin/staging-v1                     # the key id admin requests sign with
  public_key: 23Y9wEJMOTySGV3UXmcTFnQsbigA9/cYTvmqdQxzmdo=   # standard base64 ed25519
rpc:
  - chain_id: 11155111
    max_issued_addresses: 1000              # required historical address cap on this chain
    read:
      id: ankr-sepolia
      url: "https://rpc.ankr.com/eth_sepolia/{key}"
      sealed_key: TOPUP_RPC_ANKR_KEY
      max_log_blocks: 3000
    verify:
      id: infura-sepolia
      url: "https://sepolia.infura.io/v3/{key}"
      sealed_key: TOPUP_RPC_INFURA_KEY
      max_log_blocks: 3000
routes:                                    # every enabled route version, as route files are written
  - route: phala-cloud-sepolia-pha-usd
    version: 3
    ...
```

`max_attached_pending_refunds` is required and must be a positive integer. The shipped production
configuration sets it to 10 and staging to 1. Production also sets the per-account cap to 3
(staging retains the default 1). It applies atomically across all accounts and modes
in the deployment. Required `max_refund_attachments_per_day` limits new attachments over a
rolling 24 hours, including already resolved refunds. It accepts integers from 1 to 1,000,000;
production uses 10 and staging, example and template use 1.
Exhaustion returns non-retryable `422 refund_attachment_limit_exceeded`, preserving the refund
reservation. Idempotent attachment retries do not consume quota; attached refunds keep being
verified. Lowering either refund cap does not cancel attached refunds or reset their timestamps.

Every `rpc` entry requires `max_issued_addresses`, an integer from 1 to 1,000,000, counting all
historical addresses on that chain across accounts and modes. Production uses 12,000 on Ethereum and 1,000 on Base; staging, example and template use 1,000. Retirement and expiry do not free capacity. Lowering the cap below historical usage blocks
new issuance; existing networks remain watched and reusable. Warnings and critical alerts fire at
70% and 90% of that chain's configured cap (rounded up). `topup config show` includes both new
required limits. Missing, zero, negative, fractional or out-of-range values fail validation.

**Rollback:** older releases reject these keys as unknown fields. Use the target release's retained
verified configuration and kit, as required by the
[rollback policy](../deploy/README.md#rollback-compatibility). Check historical address counts
against that target's limits first. If usage has exceeded 1,000, releases with the old fixed cap
cannot issue new addresses; do not roll back to them. Refund allowances must also fit the target
release's budget; a rollback never clears rolling attachment history.

- **`hints_per_day`** and **`quote_snapshots_per_day`** are optional integers from 1 to
  1,000,000, defaulting to 80 and 60 respectively. The former limits hint tasks across all
  payment chains; the latter limits fresh quote snapshots independently per price chain.
  Both use atomic persisted budgets per environment and UTC day; restarts, failures and a
  configuration change do not reset usage. Lowering a limit below current usage refuses further
  claims until the next UTC day. Hints fall back to scanning at exhaustion; quotes needing a
  fresh snapshot return retryable `503 price_unavailable`. Sampler and deposit-confirmation
  snapshots are independent. Production sets 300/600, staging 20/30; example and template keep the defaults. `topup config show` includes both resolved values.
  These limits do not enforce the operational deposit, factory or Safe tallies; see
  [production limits](../deploy/RPC.md#pilot-limits-and-operating-modes).
  **Rollback:** releases before these keys reject them as unknown fields. Render an older kit
  with that release's verified configuration and operating allocation, never the newer
  production file or `config show` output. Keep the release's compose-update path and the
  [PROXY rollback requirements](../deploy/README.md#custom-domain).
- **`twap_sample_interval_s`** optionally sets the background TWAP sampler interval and minimum
  persisted observation spacing in seconds. It accepts integers from 60 to 300, defaults to 300
  only when `environment: staging` and 60 otherwise. `topup config show` omits the key when
  it equals that environment's default, preserving compatibility with older strict parsers.
  It must be strictly less than `max_sample_age_s` on every enabled Uniswap V2 TWAP source;
  validation rejects an interval that cannot maintain fresh history. The sampler starts
  immediately, skips missed ticks and remains independent of `quote_snapshots_per_day`.
  A failure increments `price_source_refusals_total` with its stable adapter error `code` and
  actual role/source/company, and emits the existing `price-outage` alert with that code as
  `check` (for example, `twap_liquidity`, `outage`, `divergent` or `timeout`). Alert grouping
  keeps the existing route/asset/check dimensions and repeat throttle. No raw provider error
  becomes a label. Review the [sampler RPC allowance](../deploy/RPC.md#remaining-variable-allowances)
  and route freshness/jump limits before changing cadence. Older releases reject this key;
  an environment that explicitly sets it must remove it before rolling back to a release
  predating this setting. Use the target's retained verified configuration, including when
  a nondefault key came from `config show`; the target resumes its hard-coded sampler cadence.
- **`discovery`** optionally sets fast-discovery activity windows. `quote_window_hours` accepts
  integers 1–8,760 (default 24), and `deposit_window_days` accepts 1–365 (default 7). Either field
  may be omitted. `quote_window_hours × 3600` must cover `merchant.quote_ttl_seconds.max`
  on every enabled route/version; a shorter window fails config validation even if its default
  TTL fits, because an account may choose the maximum. Every quote state qualifies by creation time; every deposit state qualifies
  by chain `block_time`, including the exact cutoff. No activity cache needs refreshing.
  `fresh_quote_rounds_per_day` accepts integers 0–1,440 (default 0, disabled; omitted from resolved
  output when zero). Production sets 240 and staging 30, independently per payment chain and UTC
  day. Every 15 s (every 60 s once half the allowance is spent), excluding regular five-minute
  ticks, a nonempty set of open quotes created and still before expiry gets the same read-only
  discovery pass. It claims
  one durable `fresh_quote:<chain>` unit before RPC; failed rounds count, empty sets cost zero,
  and restart does not reset claims. Exhaustion silently falls back to five-minute discovery.
  Overlapping quotes share rounds; F240 buys about 32 active minutes a day at 15 s and
  two and a half hours more at 60 s, not an all-day guarantee.
  Candidates still require dual-provider confirmation. Actual calls retain provider quota
  accounting and add `workload="fresh_quote"`; daily usage/limits and the business exhaustion
  alert expose the cap. The funded allocation lowers production D to 132 while preserving H/Q
  and refunds; see the [budget arithmetic](../deploy/RPC.md#worst-case-pilot-budget).
  F/check claims and rolling admission history survive rollback and restore.
  `quote_checks_per_day` has the same 0–1,440 bounds/default/rollback omission and limits
  on-demand `POST /v1/quotes/{id}/check` passes independently: production 100, staging 10 per
  payment chain/UTC day. Each check also requires an open, unexpired quote, at most three
  admitted checks per quote/rolling 24 h, and 15 seconds between checks for the same address.
  Concurrent address checks coalesce in a bounded queue. History and daily admission commit
  atomically before RPC; failures consume claims. No hint budget is used. Exhaustion returns
  quiet 202 and leaves normal scanning running. Actual calls carry `workload="quote_check"`.
  The five-minute read path covers that hot set; hourly dual coverage still covers every
  historical address, and transaction hints work for cold addresses too. Without a hint, a cold
  payment can take about 70 minutes with healthy endpoints and caught-up coverage. Increasing
  windows can increase RPC load and needs a reviewed budget. `topup config show` includes resolved
  defaults. Older rollback targets use their retained config/kit without `discovery` and their
  original full-address discovery budget.
- **`public_origin`** is the public scheme and authority clients call (no path). The admin API's
  RFC 9421 signatures are verified against it plus the request path and query, and treasury
  challenges (EIP-4361) name it. Behind an ingress it must be the public URL (in a CVM, the
  [custom domain](../deploy/README.md#custom-domain)), not the internal address. The service never
  trusts `Host` or `X-Forwarded-*` headers.
- **`public_origin`** and **`admin_key.public_key`** may be left out only for `topup run` to take
  them from its environment (`--public-origin-host-env`, `--admin-public-key-env`): the Phala Cloud
  template's, whose deploy form holds them
  ([deploy/README.md](../deploy/README.md#the-phala-cloud-template-variant)). `topup run` refuses
  to start unless each has exactly one source. Every other deployment writes both, attested.
- **`maintenance_keys`** is an optional list of up to eight `{id, public_key}` entries next to
  `admin_key`, empty by default. Each public key is standard-base64 Ed25519; IDs (1–128 ASCII
  letters, digits, `.`, `_`, `/`, `-`) and public keys must be distinct from one another and from
  the admin key, including an admin key supplied at runtime. These keys authorize only
  `POST /v1/admin/instance/pause` and `POST /v1/admin/instance/resume`. Other admin routes return
  audited `403 permission_denied`; `GET /v1/admin/instance/pause` requires the full admin key.
  The same RFC 9421 origin, freshness, digest and single-use replay protections apply. The
  operator's admin key retains full access. For generation, CI configuration and overlapping
  rotation, see [planned upgrades](../deploy/README.md#planned-upgrade-admission-and-downtime).
- **`rpc`** configures exactly one read/verify pair per route or price chain. Phala uses Ankr for reads;
  verify is BlockPI in production and Infura in staging. IDs are globally unique `[a-z0-9-]{1,40}`
  labels, chain IDs are unique, both endpoints use HTTPS and their hosts differ. Each URL has one `{key}` as a whole path
  segment or query value; `sealed_key` names an explicit `TOPUP_RPC_[A-Z0-9_]+_KEY` variable.
  `max_log_blocks` is positive and measured per endpoint. Every configured sealed key must be
  present in the candidate sealed environment and in the topup/restore-check compose mapping.
  `topup config check --secrets` checks them without printing their values.
  Other cadences and work bounds remain code constants; H/Q and TWAP sampling use the fields above. No in-process
  endpoint selection or
  failover exists. The single Alloy retry layer retries HTTP 429/503 and JSON-RPC throughput
  errors; Infura HTTP 402 stops verify until the next UTC midnight.
  See [the RPC runbook](../deploy/RPC.md) and [chain reads](design/chain-reads.md).
- **`routes`** are route files, one list item each; their fields and defaults are in
  [architecture §14](architecture.md#14-configuration-and-deployment).

`topup config check` refuses a file that the service would refuse, without reading a secret.
Preflight runs it in the compose's pinned image; to run it by hand, use the release's image:

```sh
docker run --rm -i "$(jq -r '."phala-pay"' images.json)" topup config check /dev/stdin \
  <production/topup/topup.yaml
```

The files it refuses include:

- an invalid origin or admin key;
- a route that fails validation, or routes that disagree on a chain;
- a missing or unused read/verify chain pair;
- read and verify endpoints on the same host;
- duplicate chain or endpoint ids, an invalid sealed key name, or unknown fields;
- a misplaced `{key}`.

## Operator networks

Pick a [supported chain ID](self-hosting.md#adding-another-evm-network) and configure one route
per asset. Verify the issuer and contract independently. Both RPC endpoints must return the
configured atomic precision from `decimals()` at startup. A mismatch fails preflight, including
6 versus 18 on Binance-Peg assets. Price feeds must be supported on the configured observation
chain. A token symbol alone selects neither the contract nor its backing.

For example, a Polygon route for issuer-verified USDC can use the Ethereum feed. Configure
an independent RPC pair for chain 1 as well as the pair for 137.

```yaml
price:
  mode: stablecoin
  sources:
    - { source: chainlink, feed: USDC_USD, chain_id: 1, observation_chain_id: 137 }
  peg_band_bps: 100
```

The Ethereum price cannot detect a local bridge failure or a chain-specific loss of parity.
Testnet routes using this price simulate settlement.

On the finalized-only networks in the table, omit `chain.sanctions_oracle` unless preparing a
rollback. An explicit value still requires a nonzero contract address. The default stuck-deposit
alert for detected payments is the larger of 1,800 seconds and twice the estimated finality delay.

## Flags

`topup run`:

| Flag | Default | Meaning |
|---|---|---|
| `--config FILE` | required | The configuration file. |
| `--bind` | `0.0.0.0:8080` | The API's socket address. |
| `--proxy-protocol-bind ADDR` | none | Second private listener requiring PROXY v2 from a trusted ingress hop. Same router, request deadlines, and graceful shutdown, including in read-only mode. Never publish this port directly. |
| `--webhook-proxy URL` | none | The egress proxy every webhook delivery goes through, the smokescreen sidecar in a CVM ([webhook egress](../deploy/README.md#webhook-egress)). Required unless the public origin is `http` (local stacks). |
| `--read-only` | off | Serves only the read API of a database restored from backup (the restore-check variant, [deploy/RESTORE.md](../deploy/RESTORE.md)): no loop, no lease-owner lock, every write refused but the operator's restore requests (`/v1/admin/restore/…`), and Sentry reports as `<environment>-restore`. |
| `--restore-report FILE` | none | With `--read-only`, the restore-check report `/healthz` serves. |
| `--public-origin URL` | the file's | Replaces `public_origin`: the restore instance's own origin, or a local stack's. The attested service compose never sets it. |
| `--public-origin-host-env NAME` | none | When the file leaves `public_origin` out: the environment variable holding the origin's host, a lowercase DNS name served as `https://HOST` (the template's `DSTACK_APP_DOMAIN`). |
| `--admin-public-key-env NAME` | none | When the file leaves `admin_key.public_key` out: the environment variable holding the admin public key, standard base64 ed25519 (the template's `TOPUP_ADMIN_PUBLIC_KEY`). |
| `--reconcile-interval-s` | 600 | Least delay between regular reconciliation rounds; pending pages and due custody also wake the loop. |
| `--custody-interval-s` | 21600 | Positive delay between full dual custody sweeps of every eligible forwarder, including expected-zero balances; independent of checkpoint progress. Startup, manual `reconcile`, and post-restore checks sweep immediately. |
| `--custody-unsettled-alert-after-s` | 86400 | Positive unsettled-deposit age in seconds after which a caught-up forwarder's exclusion raises `TopupCustodyCoverageIncomplete`, grouped by chain and route. Evaluated during each custody sweep. |
| `--wait-interval-s` | 60 | Delay before retrying an expected wait outcome. |

[Architecture §8](architecture.md#8-chain-valuation-screening) has the cadences, and
[deploy/README.md, "Measuring RPC usage"](../deploy/README.md#measuring-rpc-usage) the call
counters and a cost formula.

## Database roles

Every database command reads `DATABASE_URL`, with its password from libpq's `PGPASSFILE`.

`run`, `heartbeat`, and `reconcile` log in as the application role. That login must be a member of
the migration-created `topup_app` NOLOGIN role. The application role has operational CRUD
privileges but no `TRUNCATE`. Append-only tables (among them `transitions`, `audit`, `events`, and
the finalized chain facts `flushed` and `flush_failures`) permit only `SELECT` and `INSERT`. The
[migrations README](../crates/topup/migrations/README.md#roles-and-privileges) lists every grant.

`migrate` and `restore-check` require the trusted database owner;
`migrate` also needs permission to create roles and schema objects. These commands refuse the
application role. Recovery and restore checks require stopped writers.

## Environment

| Variable | Read by | Meaning |
|---|---|---|
| `DATABASE_URL` | database commands | The login above; its password is in `PGPASSFILE`. |
| `TOPUP_RPC_*_KEY` | `run`, `reconcile`, `restore-check`, `config check --secrets`, `rpc` | Each endpoint's explicit `sealed_key`, which fills its URL's `{key}`. |
| `DSTACK_APP_DOMAIN`, `TOPUP_ADMIN_PUBLIC_KEY` | `run`, only when named by the flags above | The Phala Cloud template's origin host and admin key. |
| `SENTRY_DSN` | `run` | Sentry reporting, off while unset or empty ([deploy/README.md, "Sentry"](../deploy/README.md#sentry)). The environment is the file's `environment`; the release is the source commit compiled into the image. |

The service also needs the dstack guest API socket (`/var/run/dstack.sock`) for its keys and
attestation; local stacks use the dstack simulator (`DSTACK_SIMULATOR_ENDPOINT`).

## Restore mode

A database restored from backup starts in **restore mode**
([architecture §14](architecture.md#14-configuration-and-deployment)). Every request authenticated with a merchant API key, reads and writes alike,
answers `503 service_restoring`, and nothing is credited or delivered until the operator has
reconciled the restore with each merchant's records through `/v1/admin/restore/…` and unfrozen
it. `topup restore-check` requires stopped writers and the database owner: it validates the restore,
runs reconciliation, and may repair the ledger. The
[restore guide](../deploy/RESTORE.md) and the
[reconciliation runbook](../deploy/runbooks/restore.md) have the steps.

## Price sources

Routes use `price:` with explicit `mode: volatile` or `mode: stablecoin`. Stablecoins require
`sources` and forbid role lists. A source set must cover USDC and USDT or explicitly configure
an Ethereum-mainnet fallback for the route asset. Runtime uses only that asset's observations;
another stablecoin's price cannot authorize its credit. Volatile assets require ordered `primary`, `check`, and `fx`
lists, with disjoint primary/check company identities. PHA uses `uniswap_v2_twap` (company `uniswap-v2-onchain`) primary and Kraken `PHAUSD` check.
Missing either company pauses PHA; the PermissionRequired Kraken check needs explicit owner opt-in
in production.

Source descriptors are `source: kraken`/`binance`, `symbol`, and the canonical `company`, or
`source: chainlink`, `feed`, `chain_id`, and `observation_chain_id` for explicit cross-network
observations. Each price chain resolves its shared `rpc` read/verify pair. Supported pinned feeds
are USDC_USD and USDT_USD on Ethereum (1) and Base (8453), plus Ethereum ETH_USD for the TWAP
composite. See [feed evidence](design/price-feed-registry.json).

Base and Base Sepolia require `sequencer_uptime: { feed: BASE_SEQUENCER_UPTIME, grace_s: 3600 }`.
Configure Ethereum and Base endpoint pairs in `rpc` for staging's price observations; these chains
do not scan payment contracts. Feed addresses and heartbeat values are pinned in the image.
Chainlink freshness allows heartbeat + **600 s** for publication delay: the last eight Ethereum
round intervals were already up to 36 s late in calm conditions (see the feed evidence and design
above). Deviation-triggered updates and all agreement/peg checks remain in effect.
Chainlink public on-chain consumption is Allowed; stablecoin defaults are Chainlink-only and
production-eligible without `allow_unclear_sources`. Kraken public market data is
PermissionRequired; Binance, Coinbase and Coin Metrics are Prohibited for commercial use under
the reviewed terms. In production, route `allow_unclear_sources: true` records the owner's
acceptance of a PermissionRequired source's licence risk; it grants no permission and does not
change the registry verdict. Production always refuses Prohibited, Unclear and unknown sources.
Explicit non-production `staging`, `testnet`, `local`, `sandbox` plus this flag also permits
noncommercial rehearsal. Coin Metrics remains disabled in every environment. Deploy's production
target independently revalidates this gate, including configurations with a staging reporting label.
A testnet rehearsal needs `DEPLOY_ENVIRONMENT=staging` only when a route uses a Prohibited or Unclear
source.

Production's `phala-cloud-ethereum-pha-usd` route uses the owner-accepted Kraken check (2026-11-13).
It values PHA at min(Uniswap V2 PHA/WETH TWAP, current spot) × Chainlink ETH/USD and
compares current Uniswap spot × ETH/USD against current Kraken PHA/USD;
CoinGecko is dropped. See the
[on-chain plan](design/price-failover.md#pha-on-chain-follow-up). `topup config check` prints ordered
sources, verdicts, pinned feed metadata and testnet markers; `config show` emits resolved `price`.

The production PHA route caps each deposit at 15,000 PHA (about $480 at $0.032/PHA;
the token cap does not track USD), with a $5 minimum sale, a 50 PHA minimum refund,
the default 50 bps quote spread and two confirmations. Production and staging lower this
pool's `min_weth_reserve_usd` to $50,000; the code default remains $100,000.

For PHA, configure `source: uniswap_v2_twap` and `observation_chain_id` for cross-network routes. The fixed pair and tokens
are pinned in the image. Optional `twap` settings default to `window_s: 1800`,
`max_sample_age_s: 180`, `min_weth_reserve_usd: 100000`, `max_spot_deviation_bps: 300`,
and `max_sample_jump_bps: 500`. Windows below thirty minutes are rejected. The service samples
at the configured interval into PostgreSQL even without quote traffic (300 seconds on production
and staging PHA); startup and gaps require a continuous
window before prices become available. `config show` includes the resolved guard rails.

Production PHA sets `twap_sample_interval_s: 300` with `max_sample_age_s: 600`; the sample jump
limit keeps its 500 bps default. Its limit of 132 deposits a day (D) preserves the reviewed RPC headroom with the
existing 600 fresh quote snapshots per chain per day; see [RPC budget](../deploy/RPC.md).

The staging PHA routes use 300 s TWAP samples with `max_sample_age_s: 900` and
`max_sample_jump_bps: 1100`. The gap bound retains three sample intervals, tolerating two
missed samples. The jump bound scales the existing 500 bps per minute by
√(300/60) under the random-walk assumption, rounded to 1100 bps. Code defaults remain
180 s and 500 bps. Only `livemode: false` routes allow sample ages up to 900 s. Live routes
retain their original validation bounds: age 60–600 s and jump 1–2000 bps. These are bounds,
not the defaults. Both modes reject `window_s + max_sample_age_s > 2880 s`: the pinned TWAP
observation chain is Ethereum (12 s blocks), and Multicall3's `BLOCKHASH` can reach only 256
blocks. The limit leaves a 16-block margin (240 × 12 s) for the oldest sample. A longer window
cannot be verified by that contract and is refused at config validation.

## Sanctions lists

The service accepts `sanctions.max_staleness`, a positive integer followed by `s`, `m`, `h`,
or `d`, default `24h`. The refresh interval is fixed at one hour and the stale alert at six hours.
The first refresh runs immediately; before a verified snapshot exists, negative decisions hold.
A hit in the active snapshot or an active manual entry rejects even if stale. Clear requires a
fresh snapshot and successful reads of both lists. EVM addresses match across chains and the
screening time is the decision time, using the newest verified snapshot. The SDN download and
publication-hash endpoints are fixed; source changes require a release. `chain.sanctions_oracle`
is deprecated and parsed for N-1 rollback only; it is removed in N+1.

Omit the `sanctions` section to use the default. N-1's strict configuration schema cannot
parse this section; retain the previous configuration for rollback.

See the [sanctions runbook](../deploy/runbooks/sanctions-list.md) for verification failures,
manual entries and rollback precautions.

### Per-account refund admission

`max_attached_pending_refunds_per_account` is an optional positive integer (default `1`).
It limits attached-pending refunds of one account across live and test modes, alongside the
required environment-wide `max_attached_pending_refunds` and rolling
`max_refund_attachments_per_day` limits. A refusal preserves the refund's reservation and
returns `422 refund_attachment_limit_exceeded`. Repeating an attachment or submitting its one
replacement candidate consumes no additional quota. See the [refund rules](architecture.md#12-api-and-events).

### Operational quota alerts

`quota_alerts` optionally configures daily usage alerts and holds each listed account to its
[per-second limit](../deploy/RPC.md#per-second-limits). It is included in `config show` and the attested
configuration only when set. Omission keeps quota alerts disabled and preserves the previous
configuration format. Older binaries reject this key: use the target release's retained
configuration and kit for rollback. The rollback drill removes `quota_alerts` when absent from
the target release's configuration, as it does for other newly introduced keys.
`deposits_per_day` is a positive integer
(D); it counts each persisted deposit's first observation in the UTC day, including rejections.
The `rpc` list has at most eight allocations with unique `[a-z0-9-]{1,40}` names, exact configured
endpoint ids in `providers` (each endpoint appears at most once), a positive `stop_line`, and
`unit: calls`, `blockpi_ru`, or `infura_credits`. Calls include every transport attempt and batch
member; costs use the [RPC budget](../deploy/RPC.md#worst-case-pilot-budget) weights.

RPC calls only update in-memory counters. A background worker persists one batched snapshot
every 30 seconds on a separate pool, with a one-second deadline and one final shutdown flush.
Monotonic per-process epoch counters make retries idempotent; failed flushes retain pending
counts, and four in a row raise `TopupRpcAccountingFailed`. A failed final flush loses them, so it
raises the alert at once. With a healthy database, a crash can lose the last flush interval; an
outage extends that window. Committed totals survive restarts. Accounting never waits for the database on the RPC path.

RPC warnings start at ceil(80% of the allocation), become critical at the stop line, and deposit
warnings start at D. Alerts use the existing admin API. These stop lines trigger monitoring;
they do not reject deposits or RPC calls. For shared provider accounts, allocations across
environments must sum to no more than the account's stop line. See the shipped production and
staging configurations for the Ankr split. Provider dashboards remain authoritative for combined
monthly billing and unrecorded/out-of-service calls. See the [runbook](../deploy/runbooks/rpc-health.md#daily-quota-pressure).
