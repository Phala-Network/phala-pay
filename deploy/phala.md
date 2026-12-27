# Phala's instance

Phala's instance serves its own products, with no third-party merchants: RedPill is live; Phala
Cloud is integrated but has not taken a live payment yet. Its
`staging` Environment (`https://pay-api-staging.phala.com`, on Sepolia and Base Sepolia) also runs
a reference product whose API serves the live demo on Phala's website,
[pay.phala.com](https://pay.phala.com/). This page records that setup and Phala's own policies.
Another operator needs none of it, and can run the reference product the same way for its own
rehearsals. The generic procedures are in the [deployment reference](README.md).

## API admission limits

API-key authentication that cannot acquire a database slot within 250 ms returns
`503 unavailable` with `Retry-After: 1`. See
[Service configuration](../docs/configuration.md#api-admission-limits) for the authentication
gate and protection model.

## Ingress

Staging and production run dstack-ingress 2.8. Topup enables gateway PROXY on 443 and ingress
ACCEPT/SEND to its private listener on 8082 together; the staging reference product keeps PROXY
off and uses its plain HTTP backend. Topup carries the client address for its transient
failed-auth bucket and never logs it; HAProxy's private access logs are the documented privacy exception. See
[Custom domain](README.md#custom-domain) for the attested policy and verification checks.
Follow the [rollback policy](README.md#rollback-compatibility), including the release's schema
floor and restore-only declarations, before selecting a prior deployment.

## Onboarding policy

Phala's instance onboards only Phala's own accounts, as in
[Operator onboarding](README.md#operator-onboarding): RedPill's, Phala Cloud's, and the staging
reference product's. Live mode (`charges_enabled`) is enabled per account after its gates pass. Phala, as the operator of this
instance, is responsible for its compliance, as every operator is for its own (architecture §15,
"Compliance").

## KMS

The active production and staging services run on Base onchain KMS (`kms` says `base`) from
[production/topup-okms](environments/phala-network/production/topup-okms/README.md) and
[staging/topup-okms](environments/phala-network/staging/topup-okms/README.md), the default
`environment_dir` of target `topup`. The staging reference product stays on Phala KMS. Both
environments use the 1/1 code-approval Safe
`0x604384C9053437ebcf8A74EAD80774D5c6653097` as DstackApp owner, with a separate app per
environment. Follow the [upgrade runbook](runbooks/onchain-kms-upgrade.md) for prepare/sign/commit.

### Backups from before the Base migration

Until the November 2026 migration both services were Phala KMS apps. Backups from then are encrypted
with a key derived from the old app, so only an instance of that app can restore them, from the old
prefix; a Base app cannot read them. Deleting the old app's last CVM ends that.

| | Staging | Production |
|---|---|---|
| Old app id | `95174fcad739ae76c7510dc1b2bc00a32e25c644` | `2ed68f31bdcc5a914afaefbfb33e8fbbf7c4dcc1` |
| Old CVM | `1b4460dd-8f32-4851-a1f9-2852c213e4b0` | `58cd45f5-da5c-42c9-80ca-6e825b5e8a94` |
| Backup prefix | `s3://crypto-topup-test/staging-v030` | `s3://phala-pay-production/production-v1` |

Follow [RESTORE.md](RESTORE.md#restore) with the old CVM as the source and, as `ENV_DIR`, the old
configuration from the last commit that has it:
`git archive 55347515 deploy/environments/phala-network/production/topup` (or `staging/topup`). Never let
a service write to either prefix again.

## Production

Production has been live since October 23, 2026 PDT. The release that
[deploy-phala.yml](../.github/workflows/deploy-phala.yml) pins is the one to deploy; its latest
successful run shows what `https://pay-api.phala.com` runs. Its
[configuration](environments/phala-network/production/topup-okms/topup.yaml) contains live-mode
routes only; the PHA route's live acceptance is pending:

| Route | Chain | Token | Confirmations |
|---|---|---|---|
| `phala-cloud-ethereum-usdc-usd` | Ethereum (1) | USDC | 2 |
| `phala-cloud-ethereum-usdt-usd` | Ethereum (1) | USDT | 2 |
| `phala-cloud-ethereum-pha-usd` | Ethereum (1) | PHA | 2 |
| `phala-cloud-base-usdc-usd` | Base (8453) | USDC | 21; sequencer uptime grace of one hour |

The `phala-cloud-*` route ids predate RedPill onboarding. They are persistent catalog identifiers,
not merchant bindings: accounts select accepted assets through payment settings and supply their
own treasuries. Keep the ids stable for stored quotes, deposits, and recovery. There are no test
routes in the production configuration. The factory is
[deployed and verified on both mainnets](CONTRACTS.md#mainnet); screening uses verified OFAC SDN
snapshots and audited operator supplements, not the legacy oracle fields.

RPC uses Ankr read and independent BlockPI verify on both chains. Ankr's 25,000-call daily pilot
budget is shared with staging; BlockPI's chain keys share one 1,250,000-RU daily account budget.
Staging's independent Infura verify account has a 1,500,000-credit daily stop line.
The provider dashboards remain authoritative for combined monthly usage, including shared Ankr.
See the [RPC budget](RPC.md#worst-case-pilot-budget) for reserve and stop lines.

| Pilot limit | Production value | Enforcement |
|---|---:|---|
| D: deposits per UTC day | 132 | Operator tally and stop; alert at the limit |
| F: extra fresh-quote rounds per payment chain per UTC day | 240 | Service; exhaustion falls back to five-minute scanning |
| H: hint tasks per UTC day | 300 | Service; excess hints fall back to scanning |
| Q: fresh quote snapshots per price chain per UTC day | 600 | Service; `503 price_unavailable`, with 12-second snapshot reuse |
| Issued addresses per chain, all accounts and modes | 12,000 historical on Ethereum, 1,000 on Base | Service; `422 address_capacity_reached` for a missing network or rotation |
| N: new refund attachments per rolling 24 hours | 10 per environment | Service |
| R: pending refund attachments | 10 per environment, 3 per account across modes | Service |

Staging retains D10/H20/Q30/F30 and 1,000 historical addresses per chain. The `quota_alerts`
configuration generates daily RPC/D alerts. Ankr's monitoring allocations are 19,950 calls/day for
production and 5,050 for staging, including staging's recovery reserve, totaling the shared
25,000 stop line. Each environment warns at 80% of its allocation. D remains an operational
stop without a deposit admission gate.
See [service quota monitoring](RPC.md#monitoring-and-stop-actions) for persistence and accounting gaps.

Quotes on an existing customer network consume no address capacity and continue at the cap.
Each new RedPill organization consumes one address on each chain it first quotes on. Closing
quotes and retiring addresses free no capacity. The
[address-capacity runbook](runbooks/address-capacity.md) sets warning and upgrade thresholds;
[post-launch status](../docs/plan.md) records the gates before widening RedPill access.

### Launch evidence

Each deployment's evidence is its
[Deploy run](https://github.com/Phala-Network/phala-pay/actions/workflows/deploy-phala.yml) and the
record it uploads. The last recorded production-backup restore drill passed on v0.13.2 on
October 29: read-only RTO 340 seconds, valid attestation, restore CVM deleted, and production health
200 afterward. That read-only result does not establish full merchant-service RTO or failure-time
RPO. The weekly [restore drill](../.github/workflows/restore-drill.yml) uses a disposable stack, not
production backups.
Keep private recovery material and sign-off evidence in the operator recovery store
specified by the [launch checklist](runbooks/production-launch.md#13-sign-off-checklist).
No completed production sign-off report is committed here: confirm supplements, every route's smoke
payment, and the current production restore drill before widening access. RedPill's owner
real-money acceptance test remains pending; a successful upgrade does not establish it.

## Staging routes

Staging serves four test-mode routes: PHA, USDC and USDT on Sepolia, and only USDC on Base Sepolia,
matching Base's USDC-only production catalog. All use the
deterministic factory ([Contracts](README.md#contracts)); any test key quotes on all of them, and
`GET /v1/config` lists each chain's assets:

| Route | Token | Pricing | Test tokens |
|---|---|---|---|
| `phala-cloud-sepolia-pha-usd` ([config](environments/phala-network/staging/topup-okms/topup.yaml)) | test PHA `0x8F40e7E99678F44c88158f049E62817580ab113B` (`MockERC20`, 18 decimals) | volatile: Uniswap V2 TWAP, checked against Kraken `PHAUSD`; Chainlink USDT/USD FX | `mint(address,uint256)` is public |
| `phala-cloud-sepolia-usdc-usd` ([config](environments/phala-network/staging/topup-okms/topup.yaml)) | Circle's testnet USDC `0x1c7D4B196Cb0C7B01d743Fbc6116a902379C7238` ([Circle's list](https://developers.circle.com/stablecoins/usdc-contract-addresses), 6 decimals) | stablecoin: 1.00 while every fresh USDC/USD rate is within 1% | [Circle's faucet](https://faucet.circle.com) (Ethereum Sepolia) |
| `phala-cloud-sepolia-usdt-usd` ([config](environments/phala-network/staging/topup-okms/topup.yaml)) | Aave's testnet USDT `0xaA8E23Fb1079EA71e0a56F48a2aA51851D8433D0` ([Aave's address book](https://github.com/bgd-labs/aave-address-book), 6 decimals) | stablecoin: 1.00 while every fresh USDT/USD rate is within 1% | Aave's faucet contract `0xC959483DBa39aa9E78757139af0e9a2EDEb3f42D`: `mint(token, to, amount)` is public, up to 10 000 per call |
| `phala-cloud-base-sepolia-usdc-usd` ([config](environments/phala-network/staging/topup-okms/topup.yaml)) | Circle's testnet USDC `0x036CbD53842c5426634e7929541eC2318f3dCF7e` ([Circle's list](https://developers.circle.com/stablecoins/usdc-contract-addresses), 6 decimals) | as on Sepolia | [Circle's faucet](https://faucet.circle.com) (Base Sepolia) |

| Chain | `confirmations` | RPC providers | Legacy oracle (unused by screening) |
|---|---|---|---|
| Sepolia (11155111) | `2`, Ethereum L1's default | `ankr-sepolia`, `infura-sepolia` | `0x28A73f8235d966244210D9c49E34EDdA4fF9e1f6` |
| Base Sepolia (84532) | `21`, Base's default: the payment's 200 ms block and 20 more on the sequencer's unsafe head, credited about 7 s after paying (architecture §8) | `ankr-base-sepolia`, `infura-base-sepolia` | `0x8A0C93d85a05aD30741C193068abF2e5E16e7b35` |

Tether publishes no testnet USDT, so the Sepolia USDT route takes Aave's testnet USDT.
Aave's app no longer lists its Sepolia market, but its faucet contract
stays public, and the demo's mint button calls it from the visitor's wallet. It is a plain ERC-20
whose `transfer` returns `true`; Tether's no-return `transfer` is covered by the contract tests and
the demo's end-to-end test. [examples/phala-cloud-usdt.yaml](../examples/phala-cloud-usdt.yaml) is
the mainnet template, and Tether's fee switch and blacklist are handled as
[USDT fee switch and blacklist](runbooks/usdt-issuer-controls.md) says. USDC moves one or two
transfers a block on both chains; dual coverage therefore queries recipient-topic logs in chunks
of at most 1,000 addresses, without a contract filter. See [chain RPC operations](RPC.md).

### Retiring Base Sepolia PHA and USDT

Retired October 21, 2026 PDT under a testnet drain exception: 18 PHA and 15 USDT credited deposits
were never swept. Base Sepolia now supports only USDC, including on existing addresses; removed
tokens' sweeps and reversals are no longer recorded. Their historical rows remain intact.

### RPC providers

Staging configures one Ankr read and one independent Infura verify endpoint for Sepolia,
Base Sepolia, Ethereum and Base. The mainnets are used for prices only. Sealed credentials are
`TOPUP_RPC_ANKR_KEY` and `TOPUP_RPC_INFURA_KEY`. Production keeps shared Ankr read and uses
BlockPI verify on Ethereum and Base, with `TOPUP_RPC_BLOCKPI_ETHEREUM_KEY` and
`TOPUP_RPC_BLOCKPI_BASE_KEY` from one free account. Production uses
D=132/H=300/Q=600/factory=150/Safe=10; staging retains D=10/H=20/Q=30/factory=20/Safe=2.
The [configuration](environments/phala-network/staging/topup-okms/topup.yaml) uses strict HTTPS
key templates. Run compose-path preflight with the complete sealed env before an authorized
upgrade, including restore-check. The typed self-test checks actual receipt, transaction,
coverage-filter and canonical-state capabilities on both endpoints.

Staging PHA samples every 300 seconds with `max_sample_age_s: 900` (three intervals) and
`max_sample_jump_bps: 1100` (500 × sqrt(300/60), rounded). Defaults for 60-second sampling
remain 180 seconds and 500 bps. The widened age applies only to test routes. The 1,800-second
window plus 900-second age fits the 2,880-second Ethereum BLOCKHASH bound, leaving a 16-block
margin within its 256-block reach. Production PHA uses explicit owner acceptance of Kraken's
PermissionRequired licence risk and a 15,000 PHA deposit cap; see [configuration](../docs/configuration.md#price-sources).
Its sampler also runs every 300 seconds, with `max_sample_age_s: 600` and the default 500 bps jump limit.

## Staging reset (HUMAN-ONLY)

A reset replaces staging with a fresh provision on an empty backup prefix, with every account
created again, instead of an upgrade, for a release that cannot read the old rows. Staging was last
reset at the v0.3.0 cutover ([#256](https://github.com/Phala-Network/phala-pay/pull/256)): its
schema requires every deposit's transaction origin and every deposit event's receipt position,
revision, and block (`20261023000000_current_invariants`), and its reference product creates its
ledger fresh. Nothing on staging is live, so no funds or merchants are affected; the new app id
derives new webhook keys (`whpk_…`) for every account. Every step is HUMAN-ONLY, by the staging
owner, except the workflow runs, which the owner dispatches; agents and CI run none of them. Run them from a checkout of `main` with `PHALA_CLOUD_API_KEY` of the `staging` Environment
exported and the release's verified kit in `kit/`:

```sh
version=$(sed -n 's/^      version: \(v[^[:space:]]*\)$/\1/p' .github/workflows/deploy-phala.yml)
bash deploy/verify-release.sh "$version" release
mkdir kit && tar -xzf "release/phala-pay-deploy-$version.tar.gz" -C kit --strip-components=1
npm ci --prefix kit/deploy/tools --ignore-scripts
```

Staging's service runs on Base KMS, so a reset creates a new DstackApp, with
[Initial provisioning](runbooks/onchain-kms-upgrade.md#initial-provisioning) and its review of the
factory's current implementation. Before the reset, a pull request prepares that request in
[staging/topup-okms](environments/phala-network/staging/topup-okms/README.md) and points its
[compose.yaml](environments/phala-network/staging/topup-okms/compose.yaml) at a new, empty prefix; from
then until the reset, never deploy the old staging CVM from `main`. The factory
`0x45466D37587E6E46DC35eB96b74ba3D3b1E5b747` and its implementation
`0x49F2F1F1a25269Ea0C6FF2AB1C7B09dCBE9c5bA9` are deployed and verified on Sepolia and Base Sepolia
([Contracts](README.md#contracts)), and the staging Safe `0x26430107887d4a691B340BdB887096B83E7a5844`
(SafeL2 v1.4.1, 1-of-1, `CompatibilityFallbackHandler` v1.4.1) is the same address on both. Never
use `0x936c…4504` on Base Sepolia: a copy exists there whose owner key is destroyed.

1. **Record the old CVMs, stop them, and clear their variables.** Deploy refuses to provision
   while a CVM id variable is set. It names each new CVM after its run (`phala-pay-staging-<run
   id>`), so the stopped CVMs stay beside the new ones as the rollback until step 9:

   ```sh
   repo=(-R Phala-Network/phala-pay)
   OLD_TOPUP_CVM_ID=$(gh variable get TOPUP_CVM_ID --env staging "${repo[@]}")
   OLD_PRODUCT_CVM_ID=$(gh variable get STAGING_PRODUCT_CVM_ID --env staging "${repo[@]}")
   echo "$OLD_TOPUP_CVM_ID $OLD_PRODUCT_CVM_ID"   # keep these for step 9
   kit/deploy/phala cvms stop "$OLD_TOPUP_CVM_ID"
   kit/deploy/phala cvms stop "$OLD_PRODUCT_CVM_ID"
   gh variable delete TOPUP_CVM_ID --env staging "${repo[@]}"
   gh variable delete STAGING_PRODUCT_CVM_ID --env staging "${repo[@]}"
   ```

2. **Check that the new prefix is empty.** PostgreSQL initializes a cluster only on a prefix
   that provably holds no backup ([RESTORE.md](RESTORE.md#bootstrap-from-backup)); this lists
   nothing:

   ```sh
   aws s3 ls "s3://crypto-topup-test/<new prefix>/" --recursive \
     --endpoint-url https://1d694c298092ffa09c793cbca4587812.r2.cloudflarestorage.com
   ```

3. **Provision the service** by [Initial provisioning](runbooks/onchain-kms-upgrade.md#initial-provisioning):
   `prepare`, the Safe batch, the new address in `dstack-app`, then `commit`. Record the CVM id from the
   commit run's summary. The new CVM is unsealed and shows `error` in Phala Cloud until step 4:
   PostgreSQL refuses to start without the storage credentials, so app-compose fails, by design. If a
   run fails after its summary lists a CVM id, continue with that CVM; never provision twice:

   ```sh
   gh variable set TOPUP_CVM_ID --env staging --body "<the summary's CVM id>" "${repo[@]}"
   ```

4. **Reseal the service's secrets** with the commands the summary prints
   ([Sealing the secrets](README.md#sealing-the-secrets)): `.env.staging` (mode 0600) holds exactly
   the rendered compose's sealed names, `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and
   `SENTRY_DSN`, `TOPUP_RPC_ANKR_KEY` and `TOPUP_RPC_INFURA_KEY`. Submit the complete secret set
   together; the Compose preflight verifies both RPC keys reach the service.
5. **Switch DNS** for `pay-api-staging.phala.com` to the records the summary lists: the CNAME to
   the new node's gateway and the `_dstack-app-address` TXT to the new instance, DNS only
   ([Custom domain](README.md#custom-domain)).
6. **Deploy once more and verify**, the acceptance step (the provision proved nothing about health):
   [prepare and commit](runbooks/onchain-kms-upgrade.md#upgrades-and-rollback) the same release. Commit
   requires the CVM running, waits for `/healthz`, and verifies the attestation and the certificate
   evidence. Then verify the
   attestation from your machine ([Attestation](README.md#attestation-ingress-and-egress)), and
   check that `GET /v1/config` with any test key lists the Sepolia and Base Sepolia assets.
7. **Re-onboard the accounts** ([Operator onboarding](README.md#operator-onboarding), steps 1–3,
   `charges_enabled: false`): the reference product's first, then each internal merchant's (Phala
   Cloud's staging backend), and send each contact its `acct_…` and key. Set up the reference
   product's account ([Staging reference product](#staging-reference-product), setup steps 1–3),
   which proves the staging Safe again as the account's treasury on each chain: the owners sign
   the new instance's challenge as a Safe message, verified by EIP-1271
   ([Treasury setup](README.md#treasury-setup)), since the new database holds no treasury, and
   configures its payment settings (setup step 3), since a new account accepts nothing.
   A pull request sets that new `acct_…` as `account` in
   [product/config.json](environments/phala-network/staging/product/config.json); merge it.
8. **Provision, reseal, and switch the reference product**, which stays on Phala KMS (setup step 4): dispatch with
   `-f target=product -f mode=provision` (the new CVM's volume starts the product's ledger empty),
   `gh variable set STAGING_PRODUCT_CVM_ID --env staging`, seal `.env.product` with the new
   account's restricted key as `PRODUCT_API_KEY`, as the summary prints, switch the DNS records of
   `pay-demo-api.phala.com`, dispatch `-f target=product -f mode=upgrade`, and register its webhook
   endpoint. Run one deposit of each collection method (setup step 5) and one
   [sweep](README.md#sweeping) from the Safe; confirm `swept` and the daily report.
9. **Delete the old CVMs by their recorded ids** (never by name or app id), once the new service
   has run clean for a day. Their app is gone with them, so the old prefix can no longer be
   restored and may be deleted too:

   ```sh
   kit/deploy/phala cvms delete "$OLD_TOPUP_CVM_ID" --force
   kit/deploy/phala cvms delete "$OLD_PRODUCT_CVM_ID" --force
   ```

## Staging reference product

The product runs Starlette under a single supervised Granian worker with one runtime thread.
Granian 2.8.4's `backpressure=32` bounds **worker-accepted connections**, including incomplete
headers: its [accept loop](https://github.com/emmett-framework/granian/blob/v2.8.4/src/workers.rs#L1037)
acquires a semaphore permit **before** `accept()`, and its
[HTTP/1 connection handler](https://github.com/emmett-framework/granian/blob/v2.8.4/src/workers.rs#L670)
releases that permit only after the connection ends. This is distinct from the limit of 16
synchronous application handlers. Keep-alive is disabled. Accepted connections have a five-second
**total** header-read deadline and a 16 KiB header buffer; trickling bytes does not reset the timer.

The configured listen backlog is **128**, Granian 2.8.4's minimum, subject to the OS limit.
Connections beyond the worker's 32 permits wait in the kernel accept queue; TCP handshakes can
succeed there without Granian accepting a socket. The header deadline starts when Granian accepts
the connection, **not** while it is queued. On Linux the completed queue can hold backlog + 1;
further connection attempts can time out or be refused. The SYN queue is a separate OS resource.
There is no promise that only 32 clients can establish TCP connections or that queued clients
close within five seconds. The admission cap bounds worker sockets and header buffers, while the
finite OS queue absorbs excess connections without allocating more application resources. Header
deadlines release occupied permits even under continuous trickling. These limits bound resources,
but sustained saturation can still delay legitimate clients; they do not guarantee availability
against an unlimited connection flood.

Bodies are limited to 1 MiB; application requests have a 30-second deadline. SDK and demo outbound
HTTP exchanges share a 25-second handler budget, including response reads and pagination, and
disable automatic SDK retries so `Retry-After` cannot extend shutdown. A timed-out synchronous
handler retains its admission slot until it finishes.

On SIGTERM, the worker drains synchronous work before closing clients. Granian kills a worker
that cannot drain within 35 seconds, leaving margin inside Compose's 45-second stop grace period.
As with any forced process termination, a remote mutation may have completed without a response;
retry mutations with the same idempotency key. The sandbox's in-process server uses the same HTTP
limits but has no process supervisor; production must use the `serve` command.

Staging's reference product is a merchant like any other, with its own account, and a second CVM
running [product/reference_product](product/reference_product): `serve` mode is the webhook
receiver that applies every `deposit.*` snapshot by the balance rule (a deposit nets to
`amount − amount_refunded − amount_reversed` while `credited` or `reversed`; its tests are in
`product/tests`), an account API, and the API of the website's live demo, with a SQLite ledger;
`deposit` mode, run
from an operator's machine, plays a customer and signs the product's account API with a separate
driver key (`driver/v1`, the product's own authentication, not Phala Pay's).

- **Its key.** The sealed env holds only `PRODUCT_API_KEY`, the account's **restricted** test key
  (`ppay_rk_test_…`) with exactly the permissions it uses (a write grant includes its resource's
  read). It needs no `account.write`, `api_keys.*`, `treasury.*`, `endpoints.*`, or `events.read`:
  the webhook endpoint and the treasury are set once with the secret key, and the product sends no
  transaction.

  | Permission | What the product calls |
  |---|---|
  | `account.read` | `GET /v1/attestation` (pins the account's webhook keys; trust strip), `GET /v1/config` (the tokens the demo offers) |
  | `quotes.write` | `POST /v1/quotes`, `GET /v1/quotes/{id}` |
  | `deposit_addresses.write` | `POST /v1/deposit_addresses`, `GET /v1/deposit_addresses/{id}` |
  | `deposits.read` | `GET /v1/deposits`, `GET /v1/deposits/{id}` |
  | `refunds.write` | `POST /v1/refunds`, `POST /v1/refunds/{id}/mark_paid\|cancel`, `GET /v1/refunds` |
  | `sweeps.read` | `GET /v1/balance`, `GET /v1/sweeps` |
  | `forwarders.read` | `GET /v1/forwarders?sweepable=` (the flush the merchant signs) |

  Its preflight ([product/preflight.sh](product/preflight.sh)) accepts only a test key, restricted
  or secret. The account's secret key stays with the staging owner, offline.
- **Its pins.** The attested product config names its `account` (`acct_…`), the forwarder factory
  and implementation (the same on every chain), and, for each of its `chains` (Sepolia and Base
  Sepolia), the account's treasury there, from which the SDK recomputes every quote and
  deposit address before the product shows it; the placeholder `acct_000…` fails the online
  preflight until a PR sets the real id. It pins its account's test-mode webhook keys from the
  authenticated attestation at its `service_url`, fetched with `PRODUCT_API_KEY`, at startup or on the
  first webhook when the key is sealed later (until then it answers `503`, and topup retries).
- **Attested settings.** Every value is committed in its environment directory,
  [environments/phala-network/staging/product](environments/phala-network/staging/product):
  `config.json` holds `service_url` (staging topup's `public_origin`), `public_url`
  (`https://pay-demo-api.phala.com`, its [custom domain](README.md#custom-domain)), and
  `driver_public_key`. The overlay holds dstack-ingress's `DOMAIN`, and the CVM's gateway is
  Deploy's input. The config also commits each chain's `rpc_url`, a keyless public RPC (publicnode's; the product seals no RPC key,
  and its preflight refuses a keyed URL and checks online that each reports its chain and that the
  chain's treasury is a contract), its test tokens, `bonus_bps` (the demo merchant's own +10% on
  credits paid in PHA, a promotion, not a Phala Pay feature), and `web_origin`,
  `https://pay.phala.com`, the only origin the demo's API allows.
- **Its restore records.** Its ledger keeps what a service restore asks merchants for
  ([restore runbook](runbooks/restore.md) step 2): each verified delivery once per `webhook-id`,
  in the webhook inbox, as received (the raw body bytes and the `webhook-id`,
  `webhook-timestamp`, and `webhook-signature` headers) in the transaction that applies it; and
  each quote and deposit address it creates, as the service returned it, `client_secret`
  included. A client secret is a capability: the ledger file is its owner's alone (mode 0600),
  and nothing logs one. The export is the bodies of the operator's
  `POST /v1/admin/restore/treasuries/verify` (each treasury's latest object among its `treasury.*`
  deliveries), `/treasuries/apply` (each signed `treasury.updated` of a pending change becoming
  `active`), `/deposit_addresses`, and `/events` requests (treasuries and events in
  batches of 100, deliveries in the order of their deposits' positions and revisions), without
  `reason`. `--since` takes the restore point (Unix seconds, `GET /v1/admin/restore`'s
  `restore.restore_point`) and keeps every record the service created or the product last
  recorded from five minutes before it on; `--output` writes a new mode-0600 file instead of
  stdout. On the staging CVM, the owner fetches it from its machine through the product's account
  API (`GET /accounts/restore-records?since=`), signed with the driver key of setup step 1, with
  `driver.json` of step 5 and no other secret:

  ```sh
  PYTHONPATH=deploy/product uv run --locked --project sdk/python python -m reference_product \
    fetch-restore-records --config driver.json --driver-seed-file ~/staging/driver.seed \
    --since <restore point> --output records.json
  ```

  Next to the ledger file (a local stack), `export-restore-records --config FILE` prints the same
  from the ledger, opened read-only. The controlled
  [restore drill](RESTORE.md#local-and-ci-drills) runs this receiver and imports what it fetches.
- **Its networks.** The page offers a configured chain only once the service serves assets there
  (`GET /v1/config`), so a new route appears with no product change.
- **Its custom domain.** The same pinned dstack-ingress as topup's
  ([Custom domain](README.md#custom-domain)) terminates TLS for the overlay's `DOMAIN` (Phala's:
  `pay-demo-api.phala.com`) in the product's compose and forwards to `product:8089`, so the demo's
  API, the product's webhook endpoint, and its account API are at `https://pay-demo-api.phala.com`.
  Phala's website, `pay.phala.com`, is not a CVM's: Cloudflare serves it ([Website](#website)).

The product serves the JSON API of the live demo on the public **Phala Pay website**
([pay.phala.com](https://pay.phala.com/), [product/web](product/web), served by Cloudflare:
[Website](#website)) at `<public_url>/api/`
([reference_product/demo.py](product/reference_product/demo.py)); it serves no page. The page
calls it cross-origin: the API answers CORS preflights and sends
`Access-Control-Allow-Origin: https://pay.phala.com` with `Access-Control-Allow-Credentials: true`
and `Vary: Origin` on every `/api/` response, errors included, and nothing of CORS to any other
origin; `/webhooks`, `/healthz`, and `/accounts` have no CORS. The page is a short headline, the
live demo, and the key properties. The demo
sets the product beside its backend (stacked on narrow screens): first, what the customer sees (a cloud console's
billing page, framed as the merchant's app); then what the merchant's backend sees (the
payment's live event stream, then tabs for payments, refunds, sweeps, API requests and webhooks,
and the attestation). The billing page's exact-amount tab opens a **quote** price window on the
visitor's deposit address, paid through the SDK's `<PaymentElement>` and `<Checkout expectedAddress>`.
The deposit tab shows that same address for transfers within per-transfer limits, credited at spot
unless they consume a quote window; its payments are read with the address's `client_secret`.
An order id set as quote `metadata` arrives in the `deposit.credited` event only when the deposit
consumes that quote.
A timeline built only from real data (chain block times, the service's objects read with the
product key, this product's verified webhooks and ledger rows) shows each payment received, credited
(at two confirmations), final, and reversed if it is; the ledger follows the balance rule. Refunds
follow the merchant flow: declare (a final deposit), pay from the treasury of the deposit's
address, `mark_paid`, verified at finality; on staging that treasury is the finance Safe, so a
visitor who pays from their own wallet sees the verification fail (`sender_mismatch`). Sweeps are
the merchant's: the page shows the unswept balance, the `flush` call and the Safe Transaction
Builder batch the SDK builds, and the finalized sweeps; the product holds no wallet key. Each
browser gets a random demo account in a cookie of the API's origin (`HttpOnly; Secure;
SameSite=Lax; Path=/`, host-only: the two origins are same-site under `phala.com`, so the page's
credentialed requests carry it); quote creation is rate-limited per account (3 a minute, 20 a day)
and overall (30 a minute), POSTs must be JSON, and the page carries a strict CSP. Test PHA is
minted by the visitor's own wallet on the selected network (`mint` is public on the staging tokens);
test USDC comes from Circle's faucet, and gas from each testnet's public faucets. With `sdk/js` built, `cd product/web && pnpm run e2e` runs the whole flow on
Anvil, with the real factory at its deterministic address, against a stand-in service
([product/web/e2e/fake_service.py](product/web/e2e/fake_service.py)): it builds the page against
the local product and serves it from its own origin under the CSP of `public/_headers`, so the
demo runs cross-origin, with CORS and the cookie, as in production.

Setup, in order, during the [staging reset](#staging-reset-human-only)'s steps 7 and 8 (each step
**HUMAN-ONLY** unless it is a workflow run):

1. On the owner's machine (mode-0600 files, never committed), create the driver key, and commit its
   printed `public_key` as the product config's `driver_public_key` by PR:

   ```sh
   cd sdk/python
   uv run --locked phala-pay keygen --keyid driver/v1 --seed-out ~/staging/driver.seed
   ```

2. **As the product's merchant**, with the account's first secret test key from
   [onboarding](README.md#operator-onboarding): roll it, then create the product's restricted key and keep
   its `secret` for step 4:

   ```sh
   curl -fsS "https://pay-api-staging.phala.com/v1/api_keys" -H "Authorization: Bearer $SECRET_KEY" \
     -H 'content-type: application/json' -d '{"name": "reference product", "type": "restricted",
     "permissions": ["account.read", "quotes.write", "deposit_addresses.write", "deposits.read",
     "refunds.write", "sweeps.read", "forwarders.read"]}'
   ```

3. **Treasury Safe owners**: set the account's treasury on each of its chains to the staging Safe
   ([Treasury setup](README.md#treasury-setup), Safe message; in test mode it applies at once).
   Then, with the secret key, accept every chain and asset the product offers in test mode
   ([Payment settings](README.md#payment-settings)); the product's restricted key can read them but
   not change them:

   ```sh
   curl -fsS "https://pay-api-staging.phala.com/v1/payment_settings" \
     -H "Authorization: Bearer $SECRET_KEY" -H 'content-type: application/json' -d '{"chains": [
       {"chain_id": 11155111, "assets": [{"asset": "pha"}, {"asset": "usdc"}, {"asset": "usdt"}]},
       {"chain_id": 84532, "assets": [{"asset": "usdc"}]}]}'
   ```

   `GET /v1/config` with `PRODUCT_API_KEY` then lists the four assets. Open a PR
   setting the product config's `account` in
   [config.json](environments/phala-network/staging/product/config.json) to the new `acct_…` id,
   and merge it.
4. Run Deploy Phala's instance (`staging`, target `product`, `provision`), set `STAGING_PRODUCT_CVM_ID`, create the
   [DNS records](README.md#custom-domain) for `pay-demo-api.phala.com` the summary lists, seal `.env.product`
   holding `PRODUCT_API_KEY=<ppay_rk_test_…>` with the two commands it prints, and run it with
   `upgrade`, which waits for `https://pay-demo-api.phala.com/healthz` and verifies
   the certificate evidence. Then, with the secret key, register the product's endpoint:
   `POST /v1/webhook_endpoints {"url": "<public_url>/webhooks", "enabled_events": ["*"]}`
   and `POST /v1/webhook_endpoints/{id}/test`.
5. Run a deposit. The payer is a Foundry keystore with a throwaway key and some testnet ETH; the
   test PHA token is a `MockERC20` with a public `mint`, so the driver mints the quoted amount and
   pays it. `driver.json` holds the `ProductConfig` fields: `service_url` (topup's origin),
   `account`, `factory`, `implementation`, `chains` (as in the product config: each with its
   `chain_id`, `name`, `rpc_url`, `treasury`, and `test_tokens`), and `public_url` (the product
   URL). The driver pays on the first chain, with its first test token; `--chain-id 84532` pays on
   Base Sepolia instead.

   ```sh
   export ETH_KEYSTORE=~/.foundry/keystores/staging-payer ETH_PASSWORD=~/staging/payer.password
   PYTHONPATH=deploy/product uv run --locked --project sdk/python python -m reference_product deposit \
     --config driver.json --driver-seed-file ~/staging/driver.seed \
     --amount-minor "<cents>"
   ```

   The driver recomputes the quote's address before paying and exits 0 once the product has
   recorded exactly one credit and the verified `deposit.credited` webhook (about 30 seconds after
   paying, at the route's two confirmations). `--min-atomic` refuses a quote below that many atomic
   units and prints the `--amount-minor` needed; the quote must also fit the 500000-cent
   per-deposit and per-account caps (PHA below about $0.24). `--until swept` also waits until the
   merchant [sweeps](README.md#sweeping) the forwarder and the sweep is finalized. The deposit address is
   exercised from the demo page: pay any amount of test PHA to it.

`make cvm-rehearsal` runs this product CVM locally, with one deposit and a tx-hash hint submitted
after broadcasting. Hint failure falls back to scanner discovery. Prices use hermetic fixtures;
the Ethereum mainnet price Anvil resumes twelve-second mining after TWAP seeding so the
thirty-minute baseline stays within EVM BLOCKHASH history.

### Abnormal paths

The driver also plays the sandbox scenarios' abnormal payments against staging, each in a fresh
workspace, and checks the deposit state, the verified webhooks, and the product ledger
(architecture §7, §9, §15):

| Path | Options | Expected |
|---|---|---|
| underpayment | `--pay-bps 9700` | `credited` at spot for what arrived, then `swept`; the lock later expires |
| after the quote window | `--pay-after-expiry` | `quote.expired`, then `credited` at spot and `swept` |
| unsupported token | Run sandbox scenario `unsupported_asset` | No merchant deposit or rejection webhook; tokens stay in the forwarder and exact finalized accounting appears in the signed operator report. A supported payment to the same address still credits. |
| refund | `--pay-bps N --until refunded --refund-to A` | a payment of N/10000 of the quote above `max_deposit_atomic` (200000 test PHA): `rejected(out_of_bounds)`, swept; once the deposit is final the driver requests a refund and waits while the treasury Safe's owners, as the merchant, pay it from the treasury of the deposit's address and attaches the transaction with `POST /v1/refunds/{id}/mark_paid`, until `succeeded` and one `deposit.refunded` |

Driver rows add their options to the step-5 command; unsupported tokens use the
[sandbox scenario runner](sandbox/README.md#scenarios), since the driver waits for a deposit.
The Sepolia unsupported test token is
`0x287E3577c66866a3F5Cb7a8Dac6761EB43608392`. `A` is an address the staging owner controls, and the refund
row needs `--timeout 43200`. A mismatch between the expected and the observed outcome exits
non-zero with the reason.

## Website

`pay.phala.com` is the static build of [product/web](product/web), served by the Cloudflare Worker
`phala-pay-web` with static assets only (no Worker script) and deployed by **Cloudflare Workers
Builds**, connected to this repository, with Cloudflare's [`cf` CLI](https://github.com/cloudflare/cf)
pinned in [product/web/package.json](product/web/package.json). `main` deploys to production and
every other branch to its own [Worker Preview](https://developers.cloudflare.com/workers/previews/).
Each build runs once and its deploy only uploads it. Its dashboard build settings: root directory
`deploy/product/web` for both; for production the build command `npm run build:cloudflare` and the
deploy command `npm run deploy`; for the Previews Base the build command
`npm run build:cloudflare:preview` and the deploy command `npm run deploy:preview`. A branch's
Preview copies the Previews Base when it is created, so changing the Base leaves existing Previews
on their old settings until each is edited too.

- **Build.** `build:cloudflare` builds `@phala/pay-react` and its workspace dependencies
  (`@phala/pay`) in dependency order, then the page, each from its own lockfile with
  `npx -y pnpm@12.6.0`, on the Node of
  `product/web/.node-version` (24, as CI). The Cloudflare Vite plugin writes the page as cf's
  Build Output, in `product/web/.cloudflare/output`. The page's API origin is fixed at build time:
  `VITE_DEMO_API_ORIGIN` in `product/web/.env.production`, `https://pay-demo-api.phala.com`.
- **Production.** `deploy` runs `cf deploy --prebuilt`, which uploads that Build Output and
  deploys it. CI checks the config and the Build Output with `cf deploy --prebuilt --dry-run`.
- **Previews.** `build:cloudflare:preview` runs `build:cloudflare` as a Preview build
  (`CLOUDFLARE_PREVIEW_BUILD=true`, which `cf previews deploy --prebuilt` requires; the Build
  Output then records `isPreview` and leaves out the custom domain), and `deploy:preview` runs
  `cf previews deploy --prebuilt`, which uploads it and creates or updates the Preview named after
  the branch (`WORKERS_CI_BRANCH`, set by Workers Builds). Its Preview URL,
  `https://<branch slug>-phala-pay-web.phala-dev.workers.dev`, always serves the branch's latest
  build; each deployment also has its own URL. Its demo API calls are refused by CORS by design:
  the API allows only `https://pay.phala.com`.
- **[cloudflare.config.ts](product/web/cloudflare.config.ts).** The Worker's name and
  compatibility date; any path but the page and its assets is a real `404`
  (`notFoundHandling: "none"`); the custom domain `pay.phala.com`, for production only (cf rejects
  custom domains in a Preview, so the config leaves them out when `isPreview`); no `workers.dev`
  copy of the production site (`workersDev: false`); and Preview URLs on (`previewUrls: true`) for
  production as well as Previews: a branch's Preview gets `workers.dev` URLs only when the Worker
  itself has Preview URLs enabled (`cf previews deploy` returns none otherwise). The cost is a
  `workers.dev` URL per production version, which serves the same public page with `noindex`.
- **[public/_headers](product/web/public/_headers).** Cloudflare's static-assets headers, served in
  production and in every Preview: the page's CSP (`connect-src` names only the demo API and
  `pay-api-staging.phala.com`, whose public quote and deposit address views the SDK components
  read), `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `no-cache` for the
  page, a day's caching for the fixed-name icons, manifest, link preview image, `robots.txt`, and
  `sitemap.xml`, and `X-Robots-Tag: noindex` on `workers.dev`. The build
  ([scripts/prerender.ts](product/web/scripts/prerender.ts)) appends a year's immutable caching for
  each content-hashed file of `/assets/`, by its exact path: `_headers` rules apply to every status,
  so a `/assets/*` rule would have browsers keep a missing file's `404` for a year. A page that
  cannot load the demo's code while a deployment spreads reloads itself once
  (`src/reload-once.ts`). `vite preview` serves the Build Output in the Workers runtime with these
  headers, as the end-to-end tests do.
