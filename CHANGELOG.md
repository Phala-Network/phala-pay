# Changelog

Phala Pay's releases. The service, the JS SDK packages `@phala/pay` (`sdk/js`),
`@phala/pay-react` (`sdk/js-react`), and `@phala/pay-server` (`sdk/js-server`), and the Python SDK
`phala-pay` (`sdk/python`) share one version and are released together (CONTRIBUTING.md,
"Releasing"). Each version records the changes to the HTTP API and webhook payloads that
integrators see and to the deployment operators run, then the SDKs' changes under "JS SDK" and
"Python SDK". Additive fields are not breaking; webhook receivers must ignore unknown fields. Each
version's section is its GitHub release's notes. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The SDKs' own releases before v0.5.0
are in [sdk/js/CHANGELOG.md](sdk/js/CHANGELOG.md) and
[sdk/python/CHANGELOG.md](sdk/python/CHANGELOG.md).

## [Unreleased]

### Added

- `make sandbox-up` keeps the local sandbox running for an app on your machine, with a ready `.env`,
  and `make sandbox-pay` pays a quote on its chain
  ([guide](deploy/sandbox/README.md#integrate-an-app-against-it)).

### Security

- Upgrade the dstack SDK's curve25519-dalek to 4.1.4 and remove the RUSTSEC-2026-0620 exception.
- Renew the scoped RustSec exceptions for crypto-bigint and chrono through January 30, 2027, at
  8 p.m. PST after reviewing upstream releases and exposure.
- Update ws to 8.23.4 in the deployment CLI dependencies, web app and JS SDK tooling for
  CVE-2026-162250 through CVE-2026-162253, and js-yaml to 4.3.3 in the JS SDK tooling for
  CVE-2026-162278.

## [0.18.0] - 2026-12-29

### Added

- Self-hosted routes for OP Mainnet, Arbitrum One, Polygon PoS, Avalanche C-Chain, BNB Smart
  Chain, Unichain, World Chain, Ink, Celo, Sonic and Monad. See the [network list](docs/self-hosting.md#adding-another-evm-network)
  for testnets, confirmation requirements and timing. Phala's live routes are Ethereum and Base.
- Per-network finality estimates, recovery capacity and confirmation schedules. Nitro system
  transactions and Polygon state sync cannot supply user nonces. Only OP-derived networks accept
  deposit receipts with a deposit nonce. Finalized system transfers without a user nonce enter
  ignored custody totals. Eligible amounts alert operators for manual recovery.
- Deployment preflight checks token decimals on both read and verify endpoints.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- Add wallet network setup, names, testnet flags and explorer links for operator networks. React
  uses the shared registry and monograms. Server helpers export `isTestnet` and `networkName`.

### Python SDK (`phala-pay`)

#### Added

- Add matching network names, explorer links and `is_testnet`.

## [0.17.1] - 2026-12-28

### Fixed

- `GET /v1/forwarders?sweepable=` no longer lists a forwarder holding a deposit that is not screened
  yet: a flush moves the whole balance, that deposit included.
- `POST /v1/webhook_endpoints/{id}/test` reaches an endpoint that is cooling down after failures at
  once, and a `2xx` releases its backlog; the test event could wait up to an hour.
- Proving a treasury address again keeps its crediting pause; the new treasury started unpaused.
- The [manual attestation check](docs/integration.md#pin-what-you-trust) also requires a valid result
  and the approved OS image, as `phala-pay setup` always has.

## [0.17.0] - 2026-12-27

### Changed

- The local restore drill is now a Python package: run `make restore-drill` instead of
  `deploy/local/restore-drill.sh`, which is gone. It is a repository test tool, not part of the kit.
- The integration guide is now a [quickstart](docs/quickstart.md), a [guide](docs/integration.md), a
  [reference](docs/integration-reference.md) and [Stripe receipts](docs/receipts.md). It corrects two
  rules: a deposit names a quote, and carries its metadata, only when it completed that quote; and a
  reversed deposit counts as zero, whatever amount it reports.
- After a second restore check on the same volume, `/healthz` no longer shows the earlier check's
  report while the new check runs, or if it dies: `restore_check` is `null` until it finishes.
- Deploy's health check requires `200` from `/healthz`; it accepted a redirect.
- `verify-ingress-evidence.sh` requires the ACME account and the certificate once each in the
  evidence manifest. The certificate listed twice, without the account, passed.
- The daily base backup is no longer skipped when its scheduled time passes while the backup job
  checks the existing backups, or when that check fails then: it runs once the check succeeds.

### Security

- The deploy kit's pre-launch script no longer sets a root password or SSH keys in the CVM, from
  `DSTACK_ROOT_PASSWORD`, `DSTACK_ROOT_PUBLIC_KEY`, `DSTACK_AUTHORIZED_KEYS` or the Phala Cloud
  account's saved keys. The script is part of the attested app-compose, so its hash changes.

### Removed

- The one-time KMS migration tool, which moved Phala's instances from Phala KMS to Base KMS in
  November 2026: `topup migrate export` and `topup migrate import`, the admin endpoint
  `GET /v1/admin/migration/export-key`, and the `export` and `migration-import` Compose variants with
  their `render.sh` and `preflight.sh` options. To move an instance to another KMS app, use v0.16.0.
  Nothing changes for a running instance: the service's Compose is the same, `topup migrate` still
  applies the database migrations, and a database that was moved keeps its import record and starts,
  backs up and restores as before.
- **Operators who call the Deploy workflow**: its inputs `variant`, `migration_plan` and
  `source_info_artifact` are gone, and GitHub refuses a call that passes them. Remove them from your
  caller in the change that adopts this release. Deploy no longer needs `actions: read`; keep
  granting it while your caller can still run v0.16.0 or earlier.
- The debug-only `topup attest --dev`.

### Fixed

- A contract's treasury proof (EIP-1271, such as a Safe's) is checked at the chain's current
  finalized block. It was checked at the last stored one, so a signer the contract had since removed
  could pass while finalized blocks could not be read; the request is now `503` then, and can be
  retried.
- Base payments are not valued while the Base sequencer is stopped. The uptime feed is read in the
  latest block, which still says "up" after a stop, so a block more than 60 seconds old now halts
  pricing, and the recovery grace period is measured at that block's time.
- A price for PHA is not reused after its ETH/USD round has expired.
- One treasury change that cannot apply, such as on a frozen chain, no longer holds back the changes
  due after it, and treasuries that cannot be screened no longer keep others from their daily
  screening or from a new sanctions list.
- A frozen chain no longer stops the custody check of the other chains.
- A refund whose transaction was replaced by one that also pays it, such as a wallet's speed-up, is
  `succeeded` with the replacement as its `transaction_hash`. It was `failed` with
  `transaction_dropped`, which released the amount for a second refund although the customer was
  paid. Repeating `mark_paid` with the original hash still returns the refund.
- A refund is no longer `failed` with `transfer_already_used` because another pending refund names
  its transfer's log. It waits until that refund ends, and fails only if that refund succeeds.
- A deposit's `amount_refunded` is exact for token amounts near the 256-bit limit. It was too low.
- `GET /v1/balance` and `GET /v1/forwarders?sweepable=` count what an address already held when it
  was issued. A sweep moves that amount too, so later deposits to the address were missing from both.
- A `410 Gone` from the URL a webhook endpoint had before you changed it no longer disables the
  endpoint, nor shows as its last attempt: the event is retried at the new URL.
- The demo shows and takes a refund in atomic units when it does not know the token's decimals. It
  assumed 18, so a USDC amount could be wrong. Its timeline names the first sweep after the deposit on
  the chain, and none when the service lists more sweeps than it reads.
- The crash restore drill fails when no archived WAL was replayed after the base backup.
- `@phala/pay-server` reads payment settings again: the highest `min_amount` of an asset whose route
  sets none is 9007199254740991 (2^53 - 1), the largest integer JavaScript reads exactly. It was
  18446744073709551615, so `payment_settings.updated` webhooks and the answers of
  `paymentSettings.retrieve()` and `update()` were refused. A route's larger
  `merchant.min_amount.max` is lowered to it, and a larger amount in a request is refused.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

- **Fixed:** `@phala/pay-react`'s `<Checkout>` and `<PaymentElement>` keep the wallet's button
  disabled, with "Confirm the payment in …", until the wallet answers, also when the payer looks at
  another payment method meanwhile. Coming back enabled it again, so a second transfer could be
  approved too.
- **Added:** `<DepositAddress>` takes `value` and `onOptionChange`, as `<PaymentElement>` does, so
  that your page and the component share one choice of token and network. Without them it works as
  before.
- **Fixed:** `@phala/pay-server`'s `flushTransactions` refuses a `maxSalts` that is not a positive
  safe integer. A fractional one could put more forwarders in a call than it allows, and zero, a
  negative one or `NaN` failed with an unrelated error.

### Python SDK (`phala-pay`)

- **Breaking:** `phala_pay` is the only package `phala-pay` installs. `topup_sdk` and `topup_client`
  are gone, with no aliases, and `PhalaPay` is the only client. Requests, retries, address and
  webhook checks are unchanged.

  | 0.16.0 | Now |
  |---|---|
  | `from topup_sdk import X` | `from phala_pay import X`, for every `X` not listed below |
  | `topup_sdk.addresses`, `.attestation`, `.chains`, `.errors`, `.fulfillment`, `.ids`, `.receipts`, `.signing`, `.sweeps`, `.treasury`, `.webhooks` | the same module of `phala_pay` |
  | `topup_sdk.TopupError` | `phala_pay.PhalaPayError` |
  | `topup_sdk.export_account(client, directory)` | `pay.export_account(directory)` |
  | `topup_sdk.TopupClient(base_url, key, account=, forwarder=, treasuries=)` | `phala_pay.PhalaPay(key, pins=)`, with `Pins`, or `AddressPins` before the webhook keys are attested |
  | `client.create_quote(ref, amount, …)`, `.get_quote`, `.cancel_quote`, `.submit_quote_transaction(id, hash)` | `pay.quotes.create(client_reference_id=, amount=, …)`, `.retrieve`, `.cancel`, `.submit_transaction(id, transaction_hash=)` |
  | `client.create_refund(deposit, to, amount)`, `.mark_refund_paid(id, hash)` | `pay.refunds.create(deposit=, destination_address=, amount_atomic=)`, `.mark_paid(id, transaction_hash=)` |
  | `client.list_deposits(page_size=)` and the other `list_*` | `pay.deposits.list(limit=)` and the same of each resource |
  | `client.get_account()`, `.get_config()`, `.get_balance()` | `pay.account.retrieve()`, `pay.config.retrieve()`, `pay.balance.retrieve()` |
  | `client.attestation(nonce)` | `pay.attestation.retrieve(nonce)` |
  | `topup_sdk.UnpinnedTreasuryWarning`, `client.account_id()` | gone: every client has pins |
  | `from topup_client.models import X` | `from phala_pay.models import X` |
  | `from topup_client.types import UNSET, Unset` | `from phala_pay.models import UNSET, Unset` |
  | `topup_client.api.*`, `topup_client.Client` | gone: use `PhalaPay` |
  | `topup-sdk`, `python -m topup_sdk` | `phala-pay`, `python -m phala_pay` |

- **Breaking:** `phala-pay send-test-event` is now `phala-pay trigger deposit.credited --quote qt_…
  --forward-to URL --check`, and `phala-pay public-key` is gone: `keygen` prints the same.
- **New:** `phala-pay setup` takes a merchant from the operator's first key to an env file with
  `PHALA_PAY_API_KEY` and `PHALA_PAY_PINS`. It replaces that key, verifies the service's attestation
  with the dstack verifier the package now holds, sets what the account accepts, proves its
  treasuries, and creates a restricted key. Run it again to finish a run that stopped. Live mode
  never skips verification.
- **New:** `phala-pay listen --forward-to URL` forwards your account's test events to a server on
  your machine, without a webhook endpoint or a tunnel. `phala-pay trigger` sends it a signed test
  `deposit.credited`, `deposit.refunded` or `deposit.reversed` for a quote, without coins. Both work
  in test mode only.
- The README says what `request_deadline` guarantees: no attempt or wait starts past it, but a network
  call already blocking may end after it. Behavior is unchanged.
- Errors name the cause: the missing variable and `phala-pay setup` (`from_env`), the invalid field
  of the pins, and a chain with no pinned treasury, which used to look like an address mismatch.
- Live pins that hold webhook key version 4294967295, the local test key of `listen` and `trigger`,
  are refused.
- **Fixed:** a field of the wrong type on an open quote or active deposit address raises
  `ResponseValidationError` instead of a `TypeError` or `ValueError`.
- **Breaking:** no client works without pins any more. `TopupClient` in test mode could trust the
  service's treasury with a warning, or skip the address check without a forwarder. The API key's
  checksum is always checked too.
- **Fixed:** expanded objects (`expand=`) and the snapshots in `pay.events` are checked against your
  pins like any other response, as the JS server SDK does: the account and mode always, and the
  address of an open quote. They were returned unchecked, so a compromised service could have passed
  off another address in `deposit.quote`. Webhook resources get the same checks and fail with
  `SignatureVerificationError`. Expired, paid and canceled quotes still pass whatever treasury they
  name.
- `PhalaPay` accepts `AddressPins`, the pins without `webhook_keys`, for a client that has yet to
  attest them. Such a client refuses every webhook.
- **Fixed:** `deposit_net_amount` and `balance_delta` refuse a deposit that has an `amount_reversed`
  but is not `reversed`, which the service never sends, as the JS server SDK does.
- **Fixed:** `flush_transactions` refuses a `max_salts` that is not a positive integer. A negative one
  returned no calls, so the sweep silently moved nothing.
- `pay.attestation.retrieve(nonce)` fetches attestation evidence and checks that it binds the nonce,
  account, mode, and webhook keys.

### JS SDK (`@phala/pay-server`)

- `pay.webhooks.constructEvent` says why it refused a delivery: missing headers, a body already
  parsed, the timestamp, no pinned key signed this exact body, or another account or mode. It used to
  say only "Webhook verification failed". The error is still `SignatureVerificationError` and never
  holds the body, a key or a signature.
- `PhalaPay.fromEnv` names the missing variable, `Invalid pins` the field, and a chain with no pinned
  treasury is told from an address that pays another one.
- Live pins that hold webhook key version 4294967295, the local test key of `phala-pay`, are refused.

## [0.16.0] - 2026-12-26

### Upgrading from v0.15.0

- Binary rollback to v0.15.0 with its original images and configuration is supported. It keeps the
  new schema, so a backup taken after the upgrade restores only with this release, not v0.15.0; roll
  the binary back after the restore if needed. This holds for every release that adds a migration.

### Changed

- An undelivered `webhook_endpoint.test` event stops after 8 failed attempts, about an hour, instead
  of being retried forever. Every other event is still retried until it is delivered.
- One account's webhook deliveries use at most half of a delivery worker's 32 slots, and free slots
  go first to the account with the fewest deliveries in flight.

### Removed

- The `20261227000000` migration drops five database tables that no release since v0.10.0 reads or
  writes: `rpc_config_acceptances`, `rpc_member_validations`, `rpc_watermarks`, `rpc_role_bindings`
  and `scan_address_sweeps`. The compatibility floor rises to `20261113000000`, so going
  below v0.13.6 requires restoring a backup taken before the upgrade to v0.13.6.

### Fixed

- One account's slow webhook endpoints can no longer hold every delivery slot and delay the
  deliveries of other accounts.
- A `confirmed` deposit whose transaction the finality watch finds missing is no longer credited
  while that is unresolved. It is credited once both providers show it final, or reversed.
- The daily Base governance check covers the last 49 hours by block timestamps. It assumed 2-second
  blocks, so with 200 ms blocks it covered only the last 2.5 hours. It also fails when it cannot
  read the whole window. After upgrading, scan once from the last block you reviewed
  ([runbook](deploy/runbooks/onchain-kms-upgrade.md)).

### Security

- The admin API checks a request's signature before it reads the body, and at most 64
  transaction-hint bodies are read at once, so slow unauthenticated senders cannot use up the
  concurrent request limit. Past 64, a hint is answered `503 unavailable` with `Retry-After: 1`, as
  over the limit of 256 requests.
- An admin signature that expires while the request body arrives is refused, and its replay record is
  kept five minutes past its expiry. Admin requests that repeat `Content-Digest`, `Signature-Input`,
  `Signature` or `Idempotency-Key` are refused with the same `401`.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Security

- `@phala/pay` and `@phala/pay-react`: a quote whose `payment_uri` does not request the quote's
  amount to its address on its chain fails with `address_mismatch`, and the checkout shows nothing to
  pay. The QR code used to show such a `payment_uri` unchecked.
- `parseTransferUri`, `quoteTransfer` and `depositAddressTransfer` refuse a `payment_uri` that repeats
  a parameter or has any besides `address` and `uint256`, which a wallet could read differently.

## [0.15.0] - 2026-12-24

### Breaking (operators)

- **Breaking**: serde-saphyr 3.1.0 can reject YAML configurations that previously started.
  Remove quotes around integers, booleans and floats, and remove custom tags from field names.
  Local tags such as `!safe` now select enum variants. Check that each tag selects the intended
  variant. Before deploying, run `topup config check FILE` with the new binary on each
  [configuration file](docs/configuration.md#the-configuration-file).

### Upgrading from v0.14.0

- Update the `postgres-walg` image with the service: PostgreSQL moves from 18.6 to 18.7 on the same
  data directory. There is no migration. Check `topup-backup` after the next base backup.
- Binary rollback to v0.14.0 with its original images and configuration is supported.

### Changed

- Update the demo to React 19.3.1 and the reference product to uv 0.14.0 and Starlette 1.11.2.
  Rebuild and release the reference product image to adopt the new pins.
- Rebuild the service with dstack-sdk 0.6.0 using the v0 guest API for existing keys and
  attestation. The public guest info response keeps its existing fields.
- Rebuild the WAL-G database image with PostgreSQL 18.7.

### Fixed

- The demo creates a quote while the service is slow to price it: the reference product waits up to 20
  seconds, instead of 5, and retries a quick failure with the same `Idempotency-Key`; the page waits
  30 seconds, instead of 10. Its other requests keep their timeouts.
- The demo page works in browsers without `AbortSignal.any` (Safari before 17.4, Chrome before 116).

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Fixed

- `@phala/pay` and `@phala/pay-react` work in browsers without `AbortSignal.any` (Safari before 17.4,
  Chrome before 116), where the checkout sent no request and stayed on "reconnecting". The oldest
  supported browsers are now stated: Safari and iOS 15.4, Chrome and Edge 101, Firefox 97.
- `@phala/pay`: `trackPayment` stops asking the wallet as soon as its `signal` aborts, with every
  supported viem version. Most ignored the signal, so the payer's wallet was polled for up to 30 minutes
  after the checkout closed. With older viem versions it also no longer gives up after a few blocks.
- `@phala/pay-react`: in browsers without CSS `color-mix()` (Safari before 16.2, Chrome before 111), a
  hovered or tapped pay button keeps its background and the active item of an open list is marked.
- `@phala/pay-react`: `<Checkout onChange>` and `<PaymentElement onChange>` are called before the browser
  paints the new state, so a page that replaces the checkout, for example once the payment is credited, no
  longer shows the checkout's own final state for a moment first.

## [0.14.0] - 2026-12-23

### Breaking (operators)

- Phala production lowers Base's `max_issued_addresses` from 12,000 to 1,000 to keep 10% headroom
  on the shared Ankr budget. Ethereum stays at 12,000. Staging keeps 1,000 per chain, including
  Base and Base Sepolia. Before upgrading, run `deploy/check-address-capacity.sql` on a restored
  copy with the target configuration. Above the cap, stop and revise capacity and the RPC budget.
  At the cap, existing addresses still work but new issuance returns `422 address_capacity_reached`.
  Ankr's daily alert allocations move to 19,950 calls in production and 5,050 in staging.
- Base and Base Sepolia credit at depth 21 by default and in Phala's staging and production, up
  from 3: with 200 ms blocks that is again 4 s after inclusion, about 7 s after paying. Open quotes
  and deposits still `detected` at the upgrade wait for the new depth; a deposit already `confirmed`
  at depth 3 is credited without waiting again. No route version changes. A deployment
  whose routes write `confirmations: 3` on Base keeps it, but every route of a chain must agree, so
  set `confirmations: 21` on all of them or omit it on all to adopt the new default.

### Upgrading from v0.13.19

- Update the `postgres-walg` image with the service so WAL progress samples continue after a
  base backup. Check `topup-backup` after the next base backup.
- Binary rollback to v0.13.19 with its original images and configuration restores Phala's Base
  depth of 3, the production Base cap of 12,000 and the previous WAL gap check.

### Added

- `TopupBackupUnhealthy` alerts once backup evidence has been unhealthy for two minutes. Its
  `cause` field is `invalid_marker`, `progress_stale`, `base_backup`, `archive_backlog` or
  `wal_age`; one continuous failure stays one alert when its cause changes.

### Changed

- Coverage log requests to one endpoint start at least 1.1 s apart, across all ranges of a round:
  two in one second would exceed Infura's free tier. A full Base catch-up range takes at least 43 s
  on Ankr and Infura and 127 s on BlockPI.
- Endpoints listed in a `quota_alerts.rpc` account share a per-second budget, retries included: 7
  requests for `calls`, 200 RU for `blockpi_ru` and 255 credits for `infura_credits`. These are shares
  of the free tiers' limits, so that production, staging and their preflights fit together
  (deploy/RPC.md). A deployment on a paid plan that lists its accounts there is held to them too.
- Open quotes are scanned every 15 seconds instead of every minute while under half of
  `discovery.fresh_quote_rounds_per_day`, then every minute as before. An unhinted payment to an
  open quote is found in about 8 seconds on average instead of 30. The daily budget is unchanged, so
  continuous quoting reaches the five-minute fallback after about 3 hours a day instead of 5.
  `topup_fresh_quote_rounds_total` gains the result `fast_budget_spent`.
- A checkpoint round re-reads a finalized head once, after two seconds, when an endpoint answers
  below its own earlier head, instead of failing on one stale gateway node. Hash conflicts still
  freeze the chain at once. Failed rounds log `endpoint` and `reason` and count in the new metric
  `topup_checkpoint_failures_total{chain_id,endpoint,reason}`.
- `TopupRpcAccountingFailed` fires after four consecutive failed usage flushes (two minutes), not
  one: a failed flush keeps its counts and the next one writes them. Each failure logs whether it
  was a timeout or a database error, and `topup_rpc_accounting_failures_total` still counts all. A
  failed final flush at shutdown has no next one, so it alerts at once with the number of `unsaved`
  calls.

### Fixed

- The `topup-backup` monitor no longer fails for minutes at a time because a WAL progress sample
  was taken while a segment was uploading. The WAL gap in bytes is now a diagnostic; every age
  limit, including the 60-second limit on the newest archived WAL, is unchanged.
- The backup job keeps sampling WAL progress right after a base backup.
- Base and Base Sepolia make a block every 200 ms since the Denim upgrade, not every 2 s. Dual
  coverage now catches up 57,600 blocks a round there instead of 19,200, which only just kept up
  with the 18,000 blocks made each hour, so backlogs drain and `TopupRpcCoverageLag` clears.
  `typical_credit_seconds` and the confirmation wait use each chain's own block time; OP Mainnet
  and OP Sepolia keep 2 s.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Breaking

- `@phala/pay-react` no longer calls `onExpire` at expiry when the payer sent a payment,
  reported one with "I've paid", or has a request open in their wallet. `<Checkout>` then calls it only
  when the payer presses "Start a new payment", offered ten minutes after expiry with a warning, or once the
  wallet rejects the request; `<PaymentElement>` calls it when `inFlight` ends. Any other quote still
  calls it at expiry. To migrate, do not take `onExpire` as the moment the quote closes: read that from
  `onChange` (`status` `expired` or `canceled`), and offer a new payment only while `inFlight` is false.

#### Added

- `@phala/pay-react`: `onChange` reports `inFlight`, whether a payment may be on its way: hide your
  own "new payment" control while it is true. `claimed` is whether the payer pressed "I've paid".
- `@phala/pay-react`: `onSent(txHash, quote)` on `Checkout` and `PaymentElement` hands the host the
  hash as soon as the wallet returns it, also after the payer left the checkout.
- `@phala/pay-react`: the QR code tab shows the address and the exact amount under the code, with
  copy buttons.
- `@phala/pay`: `trackPayment` follows a sent transaction through its wallet, and tells one that
  failed, or was canceled or replaced, from one sped up.

#### Changed

- `@phala/pay-react`: the checkout states prices by when a payment is on chain, promises credit only to
  an eligible payment, and once the quote closed tells a payer who already paid not to pay again.
- `@phala/pay-react`: a touch device without a browser wallet starts on the manual transfer, not on a
  QR code it cannot scan. A wallet found late no longer moves a payer who is already using a tab.
- `@phala/pay-react`: "I've paid — check now" is on a small phone's first screen: on the manual
  transfer it comes before the token contract, and the QR code is smaller there.

#### Fixed

- `@phala/pay-react` ends the wait even when the checkout first checks the deadline after it passed.
- `@phala/pay-react`: a payer whose payment was sent but not yet seen when the quote expired is no
  longer told "Do not send funds" and offered another payment, which could pay twice.
- `@phala/pay-react`: after a transaction that failed, or that the payer canceled or replaced, the
  checkout says that nothing was paid and lets them pay again, instead of waiting for it.
- `@phala/pay`: `payWithWallet` no longer asks the wallet to pay a quote that closed while the payer
  was connecting or switching networks: it throws `WalletError` `failed`, and nothing is sent.

## [0.13.19] - 2026-12-17

### Changed

- Update the service to alloy-consensus and alloy-eips 2.8.0 and the reference product to uv 0.13.17,
  cachetools 8.0.5 and Granian 2.8.10. Rebuild and release the images to adopt these pins.

### Fixed

- Base KMS upgrades now allow up to 40 minutes for Phala Cloud to finalize the submission
  block before timing CVM convergence. Topup renews its mutation pause during the wait.
- Keep the demo's test token buttons in place when a mint receipt arrives on tablets and desktops.
- Base KMS upgrades use Cloud's failure reason to confirm cancellation or failure before
  apply. When the outcome is uncertain, the cancellation check warns that the update may
  still apply after the pause ends.

### Security

- Renew the scoped RustSec exceptions for basic-toml, crypto-bigint and chrono through
  January 16, 2027 after reviewing upstream dependencies and exposure.

### Python SDK (`phala-pay`)

#### Changed

- Allow cryptography 51 and python-dateutil 4 alongside all previously supported versions.

## [0.13.18] - 2026-12-17

### Changed

- Load the demo when a visitor interacts with it and fetch attestation details when they open
  the Trust tab. Keep the layout stable across checkout tabs and show amount errors inline.
- Refresh Rust crates, GitHub Actions and web dependencies, including the Vite security
  update in the reference product. The web build now prerenders Cloudflare Build Output v1.
- Update the Rust builder and local simulator images to 1.100.1 and the reference product to
  uv 0.13.16. Rebuild and release the images to adopt these pins.
- Update deployment tooling to Phala CLI 1.3.1, SDK 0.8.0 and viem 2.58.13. The CLI now
  reads the OS image catalog when provisioning.

### Fixed

- Scope demo quote retries to each visitor and validate exact USD amounts. Show a payment as
  sent only once its transaction appears on chain.
- Fix keyboard navigation, API examples and diagram viewing across the demo and documentation,
  and improve the layout of the API reference and footer.
- Base KMS upgrades with a Safe transaction hash wait for finality before pausing mutations,
  so the approval wait no longer consumes the 900-second maintenance lease.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Changed

- Update Playwright to 1.66.0 and Vite to 8.4.2, including the security fixes in 8.3.7.
- `@phala/pay-react`: the deposit address and the checkout's manual transfer list the address
  to send to first, and the token contract last, quieter (`.pp-field--secondary`) and labelled
  as not the address, so that a payer does not copy the contract by mistake. Field labels
  (`.pp-field__label`) are at the body size, `--pp-font-size` (14px by default), not 0.875em of it.

### Python SDK (`phala-pay`)

#### Changed

- Update build and test tools, the FastAPI example and the reference product's AnyIO,
  Granian and Starlette dependencies.

## [0.13.17] - 2026-12-16

### Breaking (operators)

- Before deploying v0.13.17, complete the [OS-only reboot to dstack 0.6.7](deploy/runbooks/onchain-kms-upgrade.md#base-os-image-upgrade).
  The v0.13.17 kit pins the new Base KmsAuth implementation. The v0.13.15 kit pins the
  previous implementation and cannot verify Base apps.
  [Returning to 0.6.5](deploy/runbooks/onchain-kms-upgrade.md#return-to-065-on-an-existing-base-app)
  requires a reviewed PR pinning 0.6.5 with the current KmsAuth implementation before
  compose deployments resume.

### Changed

- Pin the 1/1 code-approval Safe as the Base DstackApp owner for staging and production.
  It signs compose and device approvals. Moving funds requires 2-of-3 treasury signatures.

### Fixed

- Correct the [Base OS upgrade and rollback commands](deploy/runbooks/onchain-kms-upgrade.md#base-os-image-upgrade)
  to use the dedicated OS image endpoint. A prepare-only request skips the reboot.

### Security

- Update Debian’s `login.defs` and `passwd` packages in the PostgreSQL/WAL-G and reference-product
  images to fix CVE-2026-150246.
- Update semver to 6.3.2 and 7.8.6 in the web app, JS SDK tooling and deployment CLI
  dependencies to fix CVE-2026-137201.
- Patch glibc, zstd and OpenSSL in the runtime images and rebuild Smokescreen, gosu
  and WAL-G with Go 1.27.5. Update golang.org/x/net to 0.64.0 and WAL-G's
  klauspost/compress to 1.20.2 for CVE-2026-116591.
- Update cross-spawn, minimatch, DOMPurify and ws for security fixes in the web app, JS SDK
  tooling and deployment CLI dependencies.
- Upgrade age to 0.13.0 and curve25519-dalek to 5.1.0 for RUSTSEC-2026-0620, and
  serde_json to 1.0.157 for RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659.
- Remove the humantime and pin-utils exceptions. Renew the crypto-bigint, chrono and
  basic-toml exceptions through December 29, 2026, at 4 p.m. PST.
- Pin deployment, attestation and the simulator to production dstack 0.6.7. The guest
  [authenticates KMS before sending launch tickets](https://github.com/Dstack-TEE/dstack/pull/1656)
  and updates [CNI plugins, stargz and Sysbox gRPC](https://github.com/Dstack-TEE/dstack/issues/1634)
  to address Go vulnerabilities including CVE-2025-68121 and CVE-2026-33186.
  Upstream 0.6.6 also [rejects ambiguous event names](https://github.com/Dstack-TEE/dstack/pull/1596).
  Gateway operators must upgrade separately for [SNI length checks](https://github.com/Dstack-TEE/dstack/pull/1602),
  [empty label rejection](https://github.com/Dstack-TEE/dstack/pull/1603) and
  [WireGuard gateway key rejection](https://github.com/Dstack-TEE/dstack/pull/1604).

## [0.13.16] - 2026-12-16

The v0.13.16 release failed and was never published. Its changes ship in v0.13.17.

## [0.13.15] - 2026-11-24

### Breaking (operators)

- **Breaking**: The v0.13.14 kit pins dstack 0.6.1 and fails the OS checks on a dstack 0.6.5
  CVM. After the OS upgrade, Phala Cloud has no kit rollback to v0.13.14 because dstack 0.6.1
  is delisted. Plan recovery on dstack 0.6.5 with a verified backup, following the
  [rollback compatibility](deploy/README.md#rollback-compatibility) guidance.

### Security

- Update the service image's Debian runtime to fix the zlib vulnerabilities CVE-2026-76844 and
  CVE-2026-85091, and upgrade Rust's `url` crate to 2.5.9 for RUSTSEC-2026-0592.
- Install Debian's patched Kerberos runtime libraries (`1.21.3-5+deb13u2`) in the
  `postgres-walg` image. [DSA-6650-1](https://security-tracker.debian.org/tracker/DSA-6650-1)

### Changed

- Pin deployment and attestation to the production dstack 0.6.5 image and build the local
  simulator from its guest source. The Base KMS runbook records the staging OS-only upgrade.
- Pin Base KmsAuth to its verified implementation at `0x9dfe8c7e…`.

## [0.13.14] - 2026-11-14

### Fixed

- Initial Base migration-import commit now succeeds after creation, receipt/app and stored
  full-compose hash verification, retaining the deployment record and exact render without
  waiting for an unsealed boot or attestation. Print full local preflight, sealing/start and
  recipient-verification instructions; defer full import acceptance until T0 import completes.

## [0.13.13] - 2026-11-13

### Added

- Attested `twap_sample_interval_s` configuration (60–300 seconds) for background sampling and
  persisted TWAP observation spacing. Defaults remain 300 seconds in staging and 60 elsewhere;
  validation requires the interval to fit every enabled TWAP source's freshness limit.
  Document the incremental RPC budget and allocation review required before a production PHA route.
- Add the production Ethereum PHA route for Phala Cloud, capped at 15,000 PHA per deposit
  (about $480 at $0.032/PHA), with a $5 minimum sale, 50 PHA minimum refund, 50 bps quote
  spread and two confirmations. It uses Uniswap V2 TWAP with an independent Kraken PHA/USD check.

### Changed

- Rolling back to v0.13.12 must restore its prior production configuration, removing both
  `twap_sample_interval_s` and the PHA route; PHA deposits in flight stay uncredited until the route
  is restored.
- Let a route's explicit price-source opt-in record owner acceptance of PermissionRequired
  licence risk in production. Kraken retains that verdict; Prohibited and Unclear sources remain
  refused. Production deployment revalidates this gate regardless of the reporting environment.
- Lower the production and staging PHA pool WETH reserve floor to $50,000. Budget production's
  PHA sampler at 300 seconds with a 600-second sample age and reduce the deposit pilot stop line
  from 152 to 132 per day, retaining the existing quote snapshot and provider allocations.

### Fixed

- Preserve background TWAP sampler failure codes in `price_source_refusals_total` and the
  existing `price-outage` alert's `check`, including liquidity, RPC, deviation and timeout
  failures, with bounded labels and the existing alert grouping and repeat throttle.
- Omit the default TWAP sampler interval from resolved configuration so older strict parsers
  accept unchanged settings during rollback. Nondefault intervals require removing the key
  before rollback. Preserve the rollback drill's original error when failure diagnostics fail.

## [0.13.12] - 2026-11-12

### Changed

- Pin deployment tooling to Phala Cloud CLI 1.2.7 and SDK 0.6.5, retaining viem 2.57.1.
  Base CVM reads now preserve the KMS public key needed to verify environment encryption keys.
  Preserve raw approval hashing despite the SDK's new hash normalization, with staging attested
  compose regressions. Recheck prepare/commit and CLI response contracts against the tagged
  sources, and remove the deployment CLI's Zod exception now that the lockfile resolves patched
  Zod 4.6.7.
- Rename the optional deployment Environment variable `PHALA_NODE_ID` to `PHALA_NODE`: set the
  physical node name (for example, `prod5`) for CLI 1.2.7's `deploy --node`. A nonempty legacy
  `PHALA_NODE_ID` fails with migration instructions; remove it before deploying. Empty or unset
  `PHALA_NODE` keeps automatic placement, and upgrades keep the CVM's node.

### Fixed

- Correct the onchain KMS migration runbooks from the staging rehearsal: freeze release hashes,
  require the old service on the export release, seal/start before waiting for import, and
  separate recipient-quote evidence from full post-import attestation. Record Base gateway
  routing probes, measured timings, merchant re-pinning and Safe cleanup batching. Correct the
  staging baseline gateway and import summaries; workflow readiness behavior remains unchanged.
- Base KMS commit waits for an approved update of a stopped CVM to settle stopped on the target
  hash before requesting start, then waits for running and verifies the stored compose and
  attestation. Pre-apply busy/error states and unexpected settled states fail closed.
  Migration-import deployments skip maintenance leases and every
  public-origin probe, domain/DNS and TLS step because before DNS switch the origin serves the
  old service. Import includes ingress/topup gated on import-verify. Its current readiness waits
  can fail before sealing or while waiting for the manifest; the runbook requires recipient
  quote verification before export and full attestation after import completes.

## [0.13.11] - 2026-11-11

### Fixed

- Base KMS upgrades and rollbacks skip Cloud preparation for compose hashes already approved
  on-chain, preventing an early update before the maintenance pause. Commit applies approved
  updates after pausing and verifying policy; retries with an unchanged compose start a stopped
  CVM and still wait for running status and full attestation verification.

## [0.13.10] - 2026-11-10

### Fixed

- Migration import/export can boot with Base KMS on dstack: the private tmpfs holder now
  allows 64 MiB of memory so container initialization does not exceed its former 8 MiB limit.
- The daily Base KMS governance monitor no longer fails on other tenants registering apps on
  the shared KmsAuth (`AppRegistered`); KmsAuth governance and the configured apps' own events
  are still reported.

## [0.13.9] - 2026-11-08

### Fixed

- Initial Base KMS provisioning follows Phala Cloud's current schema: pin the physical node
  name, omit the deprecated gateway alias only in the creation payload, and review the stored
  string manifest version. Full local compose hashing still rejects any unexplained backend
  normalization before producing a Safe batch. Existing Phala KMS deployment paths are unchanged.

## [0.13.8] - 2026-11-07

### Fixed

- Serve cached public dstack guest Info through `/v1/attestation/info` in the service,
  restore-check and reference product. Deploy verification and runbooks no longer depend on
  the disabled guest-agent gateway port; export reuses verified pre-upgrade Info, rollback
  downloads the export artifact, and migration import/export publish public Info evidence.
  A private Info-only process holds the product CVM's guest socket; the product has no socket
  mount. Unsealed provisioning verifies quote/event log and compose/app before sealing, while
  full OS/vm_config acceptance remains pending until sealing and readback. Add a public real-quote
  regression that checks normalized Info and rejects tampered VM configuration and event logs.

## [0.13.7] - 2026-11-06

### Added

- Optional Base onchain KMS deployment: Safe prepare/sign/commit batches, owner/device/compose
  and proxy verification, provider-bound attestation, keyless governance monitoring and operator
  runbooks. Existing Phala KMS deployments and reference-product/template behavior are unchanged;
  production and staging have not switched. Migration to a new app requires new keys and backups.
- One-time, attested logical database migration between KMS app identities: signed Ed25519
  manifests, age/X25519 encryption, pinned transfer keys, exact restored row-count checks, and a
  persistent completion marker preventing a second restore and allowing safe reboot. The export
  variant fences the API and ingress;
  the optional import overlay gates schema migrations and startup on transactional restore and
  verification. An admin-only nonce-bound export-key endpoint supplies the old app's trust pin.

### Fixed

- Deploy can roll a Phala KMS export back to service without an API maintenance call: supplying
  the reviewed export plan requires full attestation verification of the fenced source before
  any mutation. Target attestation, health and TLS checks still apply; routes remain paused
  until the operator resumes them through admin after acceptance.

## [0.13.6] - 2026-11-03

### Added

- Extra read-only discovery every minute for addresses with an open, unexpired quote throughout
  its validity, skipping the regular five-minute tick. Empty sets make zero RPC calls;
  restart-safe UTC-day caps allow 240 extra rounds/payment chain in production and 30 in staging,
  then silently fall back to normal discovery. Candidates still require the existing dual-provider
  confirmation. Metrics label actual fresh calls and expose round outcomes/usage/exhaustion;
  existing 80% provider quota warnings include these calls.
- Production's operational daily deposit allowance/alert threshold is 152 (previously 280) to fund
  fresh discovery on the same free RPC accounts while retaining 10.01% modeled Ankr headroom.
  Hint, quote and refund limits are unchanged. Configure `discovery.fresh_quote_rounds_per_day`
  (default 0 disables it). An additive admission-history migration keeps the compatibility floor unchanged; for rollback to v0.13.5,
  use its retained configuration without the new discovery keys. Persisted budget claims survive rollback.
- `POST /v1/quotes/{id}/check` requests a coalesced read-only pass for the quote's address,
  authenticated by its client secret or merchant key. Quiet 202 acknowledges receipt only.
  Checks allow three/quote/rolling day, 15-second address spacing, and 100/production chain/day
  (10/staging) via restart-safe admission; exhaustion leaves normal scanning running. Browser
  `checkQuote`, Node `quotes.check`, and Python `quotes.check`/`check_quote` expose the endpoint.
  Rollback uses the target config without both new discovery keys; admission history is retained.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- Add pure typed `stripeReceiptInvoice`, `stripeReceiptInvoiceItem` and
  `stripeReceiptCreditNote` parameter builders under `/helpers` for out-of-band paid receipts,
  visible transaction references and refund/reversal growth. No Stripe dependency.
- Export `transactionUrl` and `addressUrl` from the server package and `/helpers`, matching
  the browser SDK's explorers, and reject malformed hashes/addresses. Document queue processing
  and resumable Stripe receipt flows.
- `<Checkout>` (and `<PaymentElement>`'s checkout) offers, while a quote is waiting for payment
  and no wallet-tab payment was sent, an "I've paid — check now" button for a payment sent by
  address or QR code from another wallet or an exchange. It requests a quote check
  (`checkQuote`, `POST /v1/quotes/{id}/check`), says only "Checking for your payment…", and
  waits 15 seconds between checks and stops after three per quote, as the service does; a
  request that was not received does not count. The status line still follows the quote. The
  waiting checkout also says that a sent payment usually shows within a minute and not to pay
  again. No new props.

### Python SDK (`phala-pay`)

#### Added

- Add `topup_sdk.transaction_url` and `address_url` (unknown chains or malformed inputs return
  `None`), and typed `stripe_receipt_invoice`, `stripe_receipt_invoice_item` and
  `stripe_receipt_credit_note`
  parameter builders for Stripe receipts and cumulative adjustments, without a Stripe dependency.

## [0.13.5] - 2026-11-01

### Breaking (operators)

- **no rollback to 0.13.4; restore required**. Ignored-transfer accounting moves outside the
  deposits table; once totals exist, pre-change binaries cannot reconcile custody. The schema
  compatibility floor is `20261112000000`, so their required Compose migration step fails
  before service startup. A directly launched old binary bypasses that deployment gate; custody
  then freezes the affected chain on mismatch and crediting stops. Do not bypass the gate.
  Take and verify a pre-upgrade backup and exercise the [restore/reconciliation procedure](deploy/RESTORE.md)
  before upgrading. Recovery uses that backup and the matching pre-upgrade image/config, followed
  by delivered-event reconciliation and operator unfreeze; retain merchant event exports to
  recover credits delivered after the backup. The down migration never deletes accounting.

### Added

- Restart-safe UTC-day RPC usage by endpoint/method, with configurable Ankr call, BlockPI RU,
  Infura credit and deposit (D) stop lines. The service generates quota warnings at 80%,
  critical RPC alerts at the stop line, and deposit alerts at D through the existing admin alerts
  API. RPC calls update in-memory counters synchronously; a background worker flushes one batched
  upsert every 30 seconds. Failed flushes retain counters, increment a failure counter and raise
  an accounting alert without delaying RPC. A crash can lose the last flush interval (longer
  during a database outage). Production/staging Ankr allocations sum to the shared 25,000-call
  stop line. Provider dashboards remain authoritative for billing. Disabled quota configuration
  is omitted; older binaries require their retained configuration without `quota_alerts`, as
  exercised by the rollback drill.
- Signed, cursor-paginated `GET /v1/admin/ignored_transfers` exposes exact finalized per-block
  accounting and bounded raw samples for unsupported-token and sub-floor transfers.
- `TopupIgnoredTransferVolume` warns per chain when one address accumulates 100 ignored logs
  in a UTC observation day; the existing alerts API supports acknowledgement and silence.

### Changed

- The customer open-amount cap excludes unconsumed stablecoin-priced quotes after replacement
  or a cancel request, including the same-route window cut by a new creation. Account amount
  and quote-count caps retain those reservations. Spot/PHA and historical quotes without an
  immutable pricing mode remain conservatively counted.
- API-key authentication caches unknown SHA-256 key hashes for 60 seconds and applies an
  in-memory, unlogged source-IP failed-auth token bucket (20-token burst, one token per three
  seconds), before database admission. Both maps are capped at 4,096 entries; untracked sources
  pass through the existing DB auth gate when source tracking is full. IPv6 sources share /64
  buckets. Successful authentication, server errors and canceled requests refund provisional
  tokens; committed key creation, roll and recovery invalidate the cache. PROXY v2 client
  addresses are respected; forwarding HTTP headers are ignored.
- Quote transaction hints allow at most three submissions per rolling 24 hours, with bounded
  object tracking. Reusable deposit-address hint limits remain three/minute and ten/day.
- **Merchant webhook behavior:** newly discovered unsupported-token, zero-amount and
  guaranteed-sub-floor transfers no longer create merchant deposit objects or `deposit.rejected`
  events. Staff can inspect the operator report. Existing deposits and ordinary rejections keep
  their contracts. Stablecoin floors account for the lowest permitted credit minimum and largest
  quote tolerance across route versions, so valid quote underpayments still use the normal flow.
- Fast discovery filters route contracts and discards dust before receipt/origin completion.
  Hourly coverage retains exact dual-agreed accounting for every ignored token, including tokens
  routed later, without completion or price RPC. At most 20 raw samples per address/token/UTC
  observation day remain for 30 days; block totals retain the financial-record policy.
  Balances, sweep selection and the daily route report include ignored amounts, so sweeping
  a forwarder's whole token balance never understates a later payment.
- Refresh Phala's production status to v0.13.4, link its upgrade and automated restore drill,
  and record the passed October 29 v0.13.2 production-backup drill. Align pilot RPC/refund caps,
  distinguish pending quota monitoring from deployed behavior, and clarify rollback gates and
  security-exception deadlines. Owner real-money acceptance remains pending.

## [0.13.4] - 2026-10-31

### Added

- Label-free `topup_merchant_auth_shed_total` counter for authentication admission refusals.
  Concurrent refund-cap verification retries unsaved overload responses with the same key,
  matching the existing bounded retry behavior verified in both official server SDKs.

- DB-derived per-chain hot-recipient and rolling-24-hour issuance gauges and alerts. The free-tier
  model budgets at most 2,000 hot recipients and 50 production/10 staging new addresses per
  chain/day, with separate opening-capture and monthly recovery allowances.

- Optional `replacement_transaction_hash` and `original_signed_transaction` on refund `mark_paid`,
  with matching JS/Python SDK
  inputs. One candidate can resolve an attachment as `transaction_dropped` only with identical
  finalized receipts on both providers and the original's sender and nonce, captured by dual
  agreement before eviction or recovered locally from a hash-checked signed original transaction
  (legacy and EIP-2930/1559/4844/7702). Raw bytes are not retained.
  Candidates get eight persisted recovery passes; exhaustion stops their RPC. Before exhaustion
  or 24 hours, identical re-POSTs are idempotent no-ops. After both, an explicit POST can renew
  the same candidate or supply another at most once per 24 hours per attachment; never automatic.
- Optional `max_attached_pending_refunds_per_account` (default 1 across modes), enforced
  atomically alongside the existing environment-wide R/N limits; R/N values stay unchanged.

### Changed

- Share bounded immutable EVM facts within each endpoint and skip completion of exact active
  dual-verified transfer positions. Canonical numbered headers and endpoint independence remain
  fresh. Persist hint confirmation evidence for pump reuse, invalidating changed or reorged
  proof and retaining full dual fallback. Hint evidence never establishes finality; Finalized-policy
  hints use the pump's full fresh dual confirmation path.
- Use fresh dual inclusion headers for the first finality check of proven deposits, with full
  receipt fallback. Verify matching dual factory events directly; missing or conflicting logs
  still require independent receipts and stored contradictions still freeze the chain.

- Preserve dual coverage evidence when unrelated addresses are issued/restored during RPC;
  only covered rows invalidate the round. Recompute the common compatibility boundary safely
  under the commit lock, withholding its timestamp when no matching dual header was prefetched.
- Replace per-address factory-history reads and coverage updates with set-based SQL and indexed
  address lookups. PostgreSQL regressions cover 50,000-address coverage and custody statement
  counts and duration; provider quotas and admission caps stay unchanged.
- Raise production historical address capacity to 12,000 per chain, hints to 300/day, quote
  snapshots to 600/price chain/day and refund allowances to 10 new/10 concurrent with 3 per
  account. Trim staging to H20/Q30/refunds1/1 at 1,000 addresses. Operational D is 280 production
  and 10 staging: the shared Ankr budget retains 10.36% modeled headroom, including unequal
  finalized-head pinning, opening captures and a monthly recovery reserve.
- Reject discovery quote windows shorter than any enabled route's maximum quote TTL, keeping
  open quotes eligible for fast discovery. Capacity runbooks compare against configured caps.

- Verify refunds from receipt inclusion and published checkpoint events. Receipt probes back
  off through two hours, hourly until day one, then every six hours; observed receipts make no
  RPC until the checkpoint reaches them. Up to three durable dual-origin attempts at 0, 10
  minutes and one hour preserve missing transactions before eviction. Dual verification reads
  receipt/header plus origin
  once, without rereading the checkpoint header. Unresolved evidence retries at ten minutes,
  hourly, then six hours. Durable cadence survives restarts; refunds retain their reservation
  while missing, reorged or disputed and cannot be canceled after attachment.

- Narrow five-minute read discovery to addresses with a quote created in the last 24 hours
  (any state) or a deposit whose chain timestamp is within seven days. Optional `discovery`
  configuration sets both windows. Indexed queries page at 1,000 addresses; hourly dual
  coverage still includes cold addresses, hints still work for every address, and negative
  conclusions still require both providers. Cold unhinted payments may take about 70 minutes
  with healthy endpoints and caught-up coverage. Additive indexes retain supported binary rollback.

- Require reviewed `rpc[].max_issued_addresses` and top-level
  `max_refund_attachments_per_day` configuration. Shipped values stay at 1,000 historical
  addresses per chain and one new refund attachment per rolling 24 hours. Address admission,
  metrics, 70%/90% alerts and restore checks use the configured cap; the restore/rollback check
  compares against the target release's validated config. Older releases require their retained
  config and kit; exceeding their fixed 1,000-address cap raises the effective rollback floor.
- Batch custody Multicall3 reads in chunks of 1,000. RPC startup/deploy preflight proves a full
  aggregate on each endpoint at finalized and historical canonical pins and fails closed on
  provider rejection, failed subcalls or incomplete results.

### Fixed

- Upgrade SDK/site minimatch 10.x tooling to the fixed 11.x line for CVE-2026-118764.
  The SDK's OpenAPI generator retains minimatch 5.1.9 under a scoped, expiring exception
  tracked in [#597](https://github.com/Phala-Network/phala-pay/issues/597), pending a supported
  parent update; the advisory's affected preprocessing implementation is absent from 5.x.

- Advance finalized checkpoints at the lower of the providers' finalized heights, so a lagging
  endpoint does not stall the chain. Equal-height finalized headers need no extra pin read.
  Coverage uses the stored checkpoint header and selects the 19,200-block catch-up bound
  whenever durable cursor or address-history lag exceeds 3,000 blocks, including after restarts. Not-ready
  endpoints receive recovery head probes every five minutes; readiness alerts retain their
  five-minute threshold.

- Account for tokens sent to deterministic forwarders before issuance using immutable opening
  balances verified on both RPC providers. New addresses start after the current agreed
  checkpoint and capture the opening asynchronously in Multicall3 batches. Custody still
  freezes on unexplained post-issuance changes; unavailable or disagreeing original-pin evidence
  leaves the affected forwarders unverified and raises `TopupCustodyOpeningUnavailable`.
  Later-added token routes retain already indexed unsupported-transfer history. Historical
  restore/reissue requires a proof for its own discovery boundary; no current-balance fallback.

- Custody reconciliation now checks every caught-up forwarder with settled deposits, including
  idle and swept-to-zero balances, in a full sweep on both providers. Set-based SQL replaces
  per-address coverage queries and the one-page-per-run cursor. Scheduled sweeps default to
  every six hours (`topup run --custody-interval-s`); detection targets about 7 h 10 min after
  finality plus sweep runtime with healthy endpoints, instead of depending on address count. `TopupCustodyCoverageIncomplete` alerts per chain/route
  when an excluding unsettled deposit reaches the configured age (default 24 h).

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Fixed

- `<DepositAddress>` says "Credited at the market rate after confirmation." without promising
  a five-minute credit: cold unhinted addresses use hourly dual coverage, and the public view
  does not identify hot-set membership.

## [0.13.3] - 2026-10-29

### Added

- Durable alert instances and the signed admin alerts API: filter/page/get, acknowledge,
  silence for up to seven days, unsilence, and resolve. Business detector recovery resolves
  automatically; legacy event-only alerts require operator resolution. Recurrence creates a
  fresh instance, resolved history is retained for 30 days, and all operator actions are audited.
  Existing Sentry reporting remains the sink; silencing never hides an alert from the API.
  A bounded asynchronous recorder exposes persistence failures without blocking Sentry.

## [0.13.2] - 2026-10-29

### Added

- The existing business health loop evaluates pilot RPC readiness, coverage/backfill, S/L
  stock and rolling entries, and persisted daily H/Q limits without an external collector or
  admin credential. It reuses the address-capacity and sanctions alerts and the current Sentry
  integration, with runbook links and bounded reminders; Sentry owns notification delivery.
  Provider-dashboard quotas and D/recovery, factory and Safe tallies remain manual.

### Fixed

- Quotes on an existing customer network continue at the chain's issued-address cap. Only
  issuing a missing network consumes capacity and returns `422 address_capacity_reached`
  when the cap is reached.

## [0.13.1] - 2026-10-28

### Fixed

- Restore drills keep the restore-only RPC overlay out of the source service variant. RPC
  preflight searches up to eight finalized blocks for a receipt/log sample and accepts an empty
  history, while still rejecting inconsistent receipt and log responses.
- The read-only restore API checks its own RPC clients before serving, so a healthy replacement
  can reissue lost deposit addresses while remaining frozen and running no background workers.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Fixed

- `<Checkout>` no longer offers to pay again once the wallet has sent the payment: until the
  service sees it, the status reads "Sent, waiting for confirmation" with the transaction, in place
  of the payment methods. `<PaymentElement>` hides "Back" from then until the checkout's status is
  final, as 0.12.1 did for its deposit-address mode: going back and paying again would pay twice.
- `<Checkout onChange>` (and `<PaymentElement onChange>`'s `checkout`) reports the sent payment's
  `txHash`, and `<Checkout txHash>` resumes it after a reload, so a host can keep it with the
  client secret and block a second payment itself.

## [0.13.0] - 2026-10-27

### Breaking (operators)

- **Breaking**: no rollback to 0.12.2; restore required. No rollback to v0.12.x is supported.
  The owner accepted this schema break before launch. Take and verify a pre-upgrade backup,
  pause quote creation, and follow [restore and reconciliation](deploy/RESTORE.md) before running
  an older release. The compatibility floor is `20261104000000`.
- Quotes now use each customer's fixed deposit-address network. A new quote closes the previous
  window on the same customer and route, including a previously consumed quote. Replaced quotes
  retain exposure until chain coverage closes them. Hints discover transfers and never bind them.
- Remove `POST /v1/admin/restore/quotes` and the `quotes_reissued` unfreeze checklist field.
  Restore clamps open quote windows to the restore point. Reissue customer addresses and import
  delivered outcomes; lost quotes are not reissued.

### Changed

- Quotes expose `deposit_address`, `deposit_address_version`, `window_start`, and `replaced_by`.
  Only a deposit that consumes a quote carries its `quote` and metadata; other transfers use spot.
  Historical addresses and deposits are preserved. Quotes reuse address capacity after the
  customer's network is issued.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Changed

- **Breaking**: `PaymentElement` requires `createQuote`; remove its deposit-address mode and
  secondary deposit link, deposit callbacks and resume props, and `payDepositAddressWithWallet`.
  Standalone `DepositAddress` supports transfers of any amount within its limits.
- **Breaking**: `quoteAddress` and `verifyQuoteAddress` derive the deposit-address salt using the
  quote's mode, customer and address version. Remove `quoteSalt`.
- Checkout explains the fixed address and price deadline; API types are regenerated.

### Python SDK (`phala-pay`)

#### Changed

- **Breaking**: verify quote addresses with the deposit-address salt; remove `quote_salt` and
  `quote_address`. Regenerate the API client, including removal of quote reissue.

## [0.12.2] - 2026-10-27

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Changed

- `@phala/pay-react` copy and layout are simpler, and the copy is no longer about top-ups. Hosts
  that match these strings in tests must update them
  ([#559](https://github.com/Phala-Network/phala-pay/pull/559)):
  - `<Checkout>`'s wallet button now reads `Pay with <wallet name>` by default, as the deposit
    address's button does, or "Pay with your wallet" for `walletClient`. Before, it read
    `Pay with crypto <wallet name>`. A `buttonText` you set is still followed by the wallet's name.
  - `<Checkout>`'s status is now a plain line, as the deposit address's is: it has no tinted box,
    and only a credited or failed status has a mark. The summary reads "$25.00 · Sepolia", without
    "top-up". The amount and network are no longer repeated: the notice reads "Send exactly 25 USDC
    in one transfer before the timer ends; other amounts are credited at the market rate.", the QR
    caption reads "Scan with your wallet app.", and the Manual tab's note reads "Exchange
    withdrawal fees must not reduce the amount received." The Manual tab's exact amount now shows
    its token, as in "25 USDC"; the copy button still copies the number only. A payment credited at
    the quoted amount reads "Payment credited". Statuses no longer tell the payer to "start a new
    top-up".
  - `<PaymentElement>`'s way back reads "Back" before a payment and "Start a new payment" after any
    finished one. Before, it read "Choose another token or network", "Back to payment options", or
    "Start over". It is now a muted link whose 44px target overhangs its text, leaving no empty
    band above the step.
  - `<DepositAddress>` drops its intro line and the Network field, which repeated the network
    picker. Its footer now names only the chosen network's credit time: "Send … on Base Sepolia.
    Other tokens and networks aren’t credited. Credited at the market rate, usually within about 5
    minutes." In amount mode, the QR caption reads "Send exactly this amount in one transfer.", and
    the status line ends its sentence before "View transaction".
  - The `.pp-intro` and `.pp-status__note` classes are removed, and `.pp-status` no longer has a
    background or padding.

## [0.12.1] - 2026-10-26

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Fixed

- `<PaymentElement>`'s deposit-address mode no longer offers "Back to payment options" once the
  wallet has sent the payment (or one is resumed with `depositTxHash`), until it is credited,
  rejected, or reversed: going back and paying again would pay twice. Once it settles, "Start a new
  payment" (or "Start over") returns ([#542](https://github.com/Phala-Network/phala-pay/pull/542)).
- The deposit address's status line is one plain line while a payment is in progress, without the
  dot that read as a list bullet; credited and failed payments keep their mark
  ([#542](https://github.com/Phala-Network/phala-pay/pull/542)).

## [0.12.0] - 2026-10-26

### Security

- Update the website and JS SDK toolchains' Zod, Undici, body-parser, and fast-uri dependency
  paths for their published advisories. Upgrade Puppeteer to remove its Zod 3 dependency;
  Mermaid and KaTeX remain installed and generated diagrams are unchanged.
- Update WAL-G's Brotli build and runtime packages to Debian's fixed `1.1.0-2+deb13u1`, using
  the signed October 26 snapshot, for CVE-2026-111497. Rebuilt images have new digests.
- Time-box the upstream-blocked crypto-bigint and deployment CLI Zod 3 exceptions until
  November 24, 2026, at 4 p.m. PST, with CI-enforced expiry and exposure reviews
  ([#536](https://github.com/Phala-Network/phala-pay/issues/536),
  [#537](https://github.com/Phala-Network/phala-pay/issues/537)); advisory updates and exceptions
  are in [#538](https://github.com/Phala-Network/phala-pay/pull/538).

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- Deposit-address mode for `<PaymentElement>`: `createQuote` is now optional, and without it submit
  calls `createDepositAddress(option)` once and shows the customer's one fixed deposit address as
  the way to pay, with no "Use a deposit address" line. The new
  `depositAmountAtomic(option, token)`, called once the address is created with its token for the
  chosen option (whose `decimals` give the unit), makes the address ask for an exact token amount,
  paid from a wallet first; the state passed to `onChange` gains `payment`, and the new
  `onDepositSuccess(payment)` is called once when that payment is credited. `onDepositSent(txHash, chainId)` and `depositTxHash` resume
  following a sent payment after a reload. Hosts that pass `createQuote` see no change
  ([#535](https://github.com/Phala-Network/phala-pay/pull/535)).
- `<DepositAddress amountAtomic>`: the amount and network stated once, a "Pay with" button naming
  the wallet, and "Pay from an exchange or another wallet" revealing a QR code that requests exactly
  the amount (EIP-681 `uint256`) and the address to copy. It follows the wallet's transaction by its
  hash, or else the newest payment that arrives after the address was first read, on one status
  line, with the new `onPaymentChange`, `onSuccess`, `onSent`, and `txHash` (resume), and
  `buttonText`, `walletClient`, and `onWalletError` as `<Checkout>`'s
  ([#535](https://github.com/Phala-Network/phala-pay/pull/535)).
- `payDepositAddressWithWallet(wallet, { network, asset, amountAtomic, clientSecret?, apiBase? })`
  in `@phala/pay`: pays an amount of a token to a deposit address as `payWithWallet` pays a quote,
  then hints the transaction (with its `chain_id`) without waiting on the hint
  ([#535](https://github.com/Phala-Network/phala-pay/pull/535)).

#### Fixed

- The external-link glyph after a transaction link (`<Checkout>`'s "Transaction sent", the deposit
  address's "View transaction") stays on its line of text under a host's CSS reset that makes SVGs
  blocks, such as Tailwind's preflight: every glyph is now explicitly `inline-block` (`.pp-glyph`)
  ([#539](https://github.com/Phala-Network/phala-pay/pull/539)).

## [0.11.4] - 2026-10-23

### Security

- Update Rust's `ctutils` to 0.4.5 for RUSTSEC-2026-0385, fixing non-constant-time mask
  generation and `u128` comparisons ([#532](https://github.com/Phala-Network/phala-pay/pull/532)).

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Fixed

- A token or network logo whose disc is the color of its background no longer loses its edge
  (PHA's black disc on a dark theme, Ethereum's white disc on a light one): `NetworkIcon` and
  `AssetIcon` draw a faint 1px ring inside the logo's edge, the new optional
  `--pp-color-icon-ring` (default: the surrounding text color at 12% opacity), and `GrayText` in
  forced-colors mode. It is in the static stylesheet, over the unchanged logo
  ([#531](https://github.com/Phala-Network/phala-pay/pull/531)).

## [0.11.3] - 2026-10-23

### Changed (operators)

- Update the service and local dstack simulator's Rust builder images to 1.99.0 and the
  reference product's uv/Python image to uv 0.13.5 on Python 3.14. Rebuilding the service and
  reference-product images changes their image digests and rendered compose hashes.
- Refresh grouped Rust, Python, JavaScript SDK, website, and API-reference dependencies, plus
  CI and deployment Actions.

### Fixed (operators)

- Rollback release resolution reports missing or invalid release tags, version errors, and
  policy failures explicitly. GitHub API and attestation-download reads retry transient
  transport and server errors within the existing deadlines. Each downloaded attestation bundle
  is verified once; a verification rejection still fails immediately.

### Security

- Update the website's DOMPurify to 3.4.17 and ip-address to 10.7.4, and Python's
  opentelemetry-api to 1.45.1, for their published security advisories.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Changed

- Token and network icons are CoinMarketCap's logos instead of `@web3icons/core`'s: USDC, USDT,
  PHA, and ETH, and Ethereum and Base as CoinMarketCap shows them. Each is a 64px PNG embedded as a
  `data:` URI in the same inline SVG, so a page requests nothing for it, but its Content Security
  Policy must allow `img-src data:`, as the SDK already asked for browser wallet icons.
  `NetworkIcon` and `AssetIcon` keep their props and sizes and draw every logo round, networks
  too; `assetIcon()` and `networkIcon()` markup is the image as CoinMarketCap publishes it, round
  it with `border-radius: 50%`. The logos are trademarks of their owners (`THIRD_PARTY_NOTICES`);
  `@phala/pay-server`, which has no icons, no longer ships a notice.

## [0.11.2] - 2026-10-22

### Security

- Update the website's Mermaid diagram tooling to KaTeX 0.18.10 for CVE-2026-103923 and remove
  its Trivy exception.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- `@phala/pay-react`'s `<PaymentElement>` takes `children`: your content inside its form, under
  the token and network, while the payer chooses. With `hideSubmit`, your summary and your
  `type="submit"` button go there, and the deposit-address line comes after your button.

#### Changed

- Token icons are one set: each token is its `@web3icons/core` `background` tile, drawn by
  `AssetIcon` as a same-size coin with its glyph inset alike, instead of mixed shapes (a circle, a
  bare diamond, and a PHA glyph edge to edge on a dark disc). Network icons stay their `branded`
  logos. The vendored icons are from `@web3icons/core@4.0.58`. `assetIcon()` markup is the square
  tile; round it with `border-radius: 50%`.
- `<PaymentElement>`'s deposit-address offer is one quiet line at the end of the form: "Paying from
  an exchange? Use a deposit address". The per-transfer limits under it (0.11.1) moved to the
  deposit address itself, which states them. The element's parts are evenly spaced.

## [0.11.1] - 2026-10-22

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- `@phala/pay-react`'s `<PaymentElement errorMessage>`: `(cause) => string | null | undefined`,
  the alert to show when `createQuote` or `createDepositAddress` rejects, such as your backend's
  reason, instead of the element's own "Could not start the payment. Try again." beside yours.
  `null`, `undefined`, or an empty string keeps the element's text. A retry reuses the same
  idempotency key, as before.

#### Fixed

- `@phala/pay-react`'s `<PaymentElement>` no longer says a deposit address takes "any amount".
  Under "Use a deposit address" it states the chosen option's per-transfer limits when the option
  carries them, as a `GET /v1/config` asset does: "Send at least $5.00 and up to 10,100 USDC per
  transfer on Base from an exchange or another wallet." Without them it names the token and
  network and says the limits are shown with the address, which `<DepositAddress>` states.

## [0.11.0] - 2026-10-21

### Changed (operators)

- **Breaking**: make staging and the Phala Cloud template USDC-only on Base Sepolia, matching
  Base's production catalog; Sepolia keeps PHA, USDC and USDT. Remove Base Sepolia PHA/USDT from the
  reference demo and its test-token faucets. Before upgrading staging, keep the retiring routes'
  quotes paused and drain every open lock and in-flight deposit, including credited deposits
  awaiting sweeps ([retirement steps](deploy/phala.md#retiring-base-sepolia-pha-and-usdt)). Require
  zero open exposure and zero detected, confirmed, credited and credited-undelivered counts for
  both retiring routes. Then upgrade staging topup and the reference product together and verify
  `/v1/config`, the demo choices and faucets. Retain the verified N-1 kit, images and config for
  rollback; route state and pauses survive. After removal, PHA/USDT sent to old Base Sepolia
  addresses are unsupported, and their later sweeps and reversals are no longer recorded.

### Security

- Update the Rust and Python TLS trust dependencies and rebuild smokescreen, gosu, and WAL-G
  with Go 1.27.3 to reject distrusted emSign certificate paths. Update aiohttp and the website's
  Vite and Hono dependencies for their published security fixes. The service image (which
  contains smokescreen) and `postgres-walg` image are rebuilt, changing their image digests and
  the rendered compose hashes.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- `@phala/pay-react`'s `<PaymentElement>`: a complete payment that is created only when the payer
  submits, like Stripe's Payment Element with a deferred intent. It offers your tokens and
  networks; on submit it calls your `createQuote(option, { idempotencyKey })`, which creates the
  quote on your backend with that key as its `Idempotency-Key` and resolves with
  `pay.checkoutParams(quote)`, then shows that quote's checkout, with a way back
  to the options before a payment is sent or once the quote ended. A failed `createQuote` shows
  "Could not start the payment. Try again." (and calls `onError`); a submit while one is pending
  is ignored. The key is a new random UUID for each quote the payer asks for and is repeated only
  to retry, after a failure, with the same option, `amount`, and `currency`. With `createDepositAddress`, it also offers the customer's deposit address.
  `hideSubmit` with `id` lets your own `<button type="submit" form={id}>` submit it. `onChange`
  reports its step and the checkout's status; `onSuccess`, `onExpire`, `onWalletError`,
  `walletClient`, and `appearance` work as `<Checkout>`'s.
- `@phala/pay-react`'s `<PaymentOptionPicker>`: the token, then the network, as two select-only
  fields side by side (stacked under a 480px-wide container), as exchanges and wallets ask for
  them. Each is a WAI-ARIA combobox with a listbox of icons and names, by pointer or keyboard; the
  network's listbox offers only the networks that take the chosen token, and changing the token
  keeps the network where it can. The open listbox is in the top layer (the Popover API, where
  the browser has it), so `overflow: hidden` cards and modals do not clip it, and it opens upward
  when there is more room above; it is placed through the CSSOM, which `style-src 'self'` allows.
  A press elsewhere closes it, and a field's label focuses it. A test network shows a muted
  "Testnet" after its name. Both
  fields show however few options there are. It calls `onChange` with the very object of
  `options` the payer chose; `renderDetail` adds one line under the fields about the chosen
  option, such as its price.
- `@phala/pay`'s `paymentOptions(source)` flattens `GET /v1/config`'s `assets`, or a deposit
  address's `networks` with their tokens, into options in order and without duplicates;
  `samePaymentOption`, `paymentOptionLabel` (`USDC · Ethereum`), `assetName` (`USD Coin`),
  `assetSymbol`, `isTestnet`, and `addressUrl` (an explorer link, as `transactionUrl`).

#### Changed

- **Breaking**: `<DepositAddress>` asks for the token and network with `<PaymentOptionPicker>`'s
  "Token" and "Network" fields, always, even with one option, instead of separate "Network" and
  "Token" radio groups shown only with more than one choice. The `.pp-choices*` classes are replaced by
  `.pp-options*` and `.pp-select*`; a stylesheet that targeted them should use the `--pp-*`
  properties instead. `--pp-color-selected` now colors only the selected tab; listboxes use
  `--pp-color-surface`.
- `<Checkout>` and `<DepositAddress>` accept `undefined` for their optional props, so a host with
  `exactOptionalPropertyTypes` can pass its own optional values through.

## [0.10.10] - 2026-10-18

### Changed (operators)

- Add attested `hints_per_day` and `quote_snapshots_per_day` configuration keys, integers from
  1 to 1,000,000 with defaults 80/60. Production sets H=200/Q=150 and raises operational
  deposits to D=115/day and factory receipt verifications to 150/day; Safe proof sets stay
  10/day, refunds R=2/N=1 and historical address capacity 1,000/chain. Staging stays unchanged,
  including factory=20/day. The shared Ankr budget is 20,929 calls/day (16.28% headroom);
  production BlockPI is 372,030.5 RU/day, rounded up to 372,031 (70.24% headroom).
- Expose `topup_daily_budget_limit{name}` beside persisted usage and compare them in the RPC
  exhaustion alerts. Rollback to older releases requires their verified configuration, kit
  and alert rules: their strict parser rejects the new keys. Keep the existing PROXY rollback
  requirements; retaining DB compatibility does not make old binaries honor the new caps.

### Fixed (operators)

- Restore attestation accepts exactly the service's inherited port policy: PROXY on for 443,
  `restrict_mode:false`. `instances add` copies that field from the source app-compose; requiring
  PROXY off rejected a booted restore-check instance. Port 443 is unbound in restore-check, which
  publishes plain HTTP only on 8081, so the inherited setting is inert. Service, product, and
  template policies are unchanged; production needs no upgrade.
- Restore checks use the app's allowed `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` names
  with a fresh read-only token in an explicit restore env file. `instances add` retains the source
  allowlist, so dstack dropped the former `RESTORE_AWS_*` values and PostgreSQL could not restore.
  Preflight requires both restore credentials even with `--unsealed`; the local drill selects
  only its read-only token. The service compose is unchanged; production needs no upgrade.
- The production restore drill waits up to ten minutes for the new instance's attested instance
  id before verification, with bounded requests and live-isolation checks during the wait.

## [0.10.9] - 2026-10-16

### Breaking (operators)

- Service client-IP passthrough ships in v0.10.9. Rolling back to an earlier release requires
  that release's compose-update path from a v0.10.8 or newer kit, which explicitly sets `pp:false`
  together with PROXY-off ingress settings. Never roll back directly to v0.10.7 or older.

### Changed (operators)

- Enable gateway PROXY on service port 443 and ingress ACCEPT/SEND atomically with topup's
  private PROXY v2 listener on 8082. Product, template, and restore-check keep PROXY off. Public
  health, certificate evidence, and tls-alpn-01 use the same domain; internal HTTP checks keep
  port 8080. Document staging verification without adding an IP diagnostic endpoint or topup IP
  logging.

### Fixed (operators)

- Make compose-update reruns succeed when the provisioned compose hash already matches the
  CVM's current hash, skipping the redundant commit while keeping the exact-hash wait and
  attestation checks. Registered hashes that differ from the current hash still require a commit.

## [0.10.8] - 2026-10-16

### Added (operators)

- Optional private `topup run --proxy-protocol-bind ADDR` listener requiring PROXY v2, with concurrent
  five-second header reads, bounded pending connections, the existing router and deadlines, and
  graceful shutdown. Carries the source in connection information without logging it to tracing
  or Sentry or introducing per-IP limits.

### Changed (operators)

- Pin dstack-ingress 2.8 for topup and the reference product, with PROXY off and backend ports
  unchanged. Deploy upgrades and provisioning follow-ups use the compose-file API to set and
  verify an explicit attested `pp:false` policy while preserving the sealed environment.
- Retry temporarily unavailable ingress evidence (HTTP 404) within the existing request and Deploy
  deadlines. Ingress 2.8 republishes evidence before serving on startup and withdraws it while
  regeneration fails, with evidence retries independent of HAProxy reloads.
- Phase 2 will enable gateway PROXY and ingress ACCEPT/SEND together in a separate release.
  Once phase 2 ships, **no rollback past this release**; rollback must first restore PROXY-off
  settings atomically. HAProxy's private access logs may contain client IPs, an accepted exception
  with `public_logs=false`; topup's logging privacy rules remain unchanged.

- Approve the non-dev `dstack-0.6.1` OS image and verified hash in all five environments; use
  verifier 0.6.1 with its authenticated manifest and all nine measurement files. When the
  measurement archive is unavailable, verification downloads the checksum-pinned ~617 MB mkosi
  release. CI's simulator uses the 0.6.1 guest source. Keep `dstack-sdk =0.1.3` and v0 `GetKey`:
  an in-place OS upgrade preserves app identity, webhook keys, backup keys, database passwords
  and the encrypted data disk. Take and verify a fresh backup first. OS rollback is a PATCH back
  to `dstack-0.5.12` with the previous kit; keep the app-compose manifest version and follow the
  existing schema rollback policy.

## [0.10.7] - 2026-10-14

### Changed (operators)

- Approve the non-dev `dstack-0.5.12` OS image and its verified hash in all five deployment
  environments after Phala Cloud retired 0.5.9. Keep `dstack-sdk =0.1.3` and existing app-derived
  keys. Upgrade preflight checks the existing CVM's OS-image allowlist; Deploy changes the image
  in place when needed, waits for the old compose to recover, then takes a fresh maintenance
  lease before deploying compose. Provision uses 0.5.12 directly; CI's simulator uses its guest
  source. OS measurement verification can use the checksum-pinned official meta-dstack release
  when the measurement download is unavailable, with a fresh authenticated verifier cache.

### Fixed (operators)

- Keep upgrade availability probes running through both OS-image and compose reboots until the
  deployment step ends, within its 60-minute budget. Record every outage window and the summed
  duration; interrupted sampling or an open outage reports only a lower bound.
- Require observing the OS-image operation start before accepting its settled running state,
  preventing an early image-name update from racing the compose deployment.

## [0.10.6] - 2026-10-14

### Security

- Updated `rustls` to 0.23.46, fixing RUSTSEC-2026-0346 through RUSTSEC-2026-0349: TLS session secret exposure in `Debug` output, application data sent after ECH rejection, excessive Brotli certificate decompression allocation, and unauthenticated key-exchange downgrade prediction.

## [0.10.5] - 2026-10-14

### Added (API)

- Deposit-address assets in merchant and client views include `min_amount` (minimum credit in USD cents),
  `min_deposit_atomic`, and `max_deposit_atomic` (inclusive token bounds as atomic-unit strings),
  resolved from the account’s payment settings and route at view time, using screening’s resolver.
  Admin restore responses omit all three fields because reconstruction ignores held payment settings.

### Changed (operators)

- Production reads with Ankr and verifies with BlockPI free on Ethereum and Base, using separate
  sealed `TOPUP_RPC_BLOCKPI_ETHEREUM_KEY` / `TOPUP_RPC_BLOCKPI_BASE_KEY` mappings and 1,000-block
  log windows under the measured 1,024-block cap. Production removes `TOPUP_RPC_INFURA_KEY`;
  staging stays on Ankr + Infura. The launch gate is production's reviewed allocation and
  preflight before provisioning, replacing the staging dRPC prerequisite. Per-account budgets
  and quota alerts cover shared Ankr, staging-only Infura and production-only BlockPI;
  configured D=46/20 and every other cap stay unchanged.
- Deploy accepts optional Environment variable `PHALA_NODE_ID` (empty means automatic
  placement), passes it only when provisioning, and records requested and actual node placement
  in the run summary. Upgrades keep the CVM's node.

### Fixed (operators)

- Deploy logs the Phala Cloud CLI's JSON output even when it fails and preserves its exit
  status, so failed provisioning reports its error and request id.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Fixed

- `<DepositAddress>` replaces “Any amount is credited” with “Eligible transfers are credited”
  and shows the selected token/network’s USD credit minimum and token maximum, plus the atomic
  minimum when nonzero. Token amounts use English thousands grouping without precision loss;
  malformed merchant-supplied limits omit the range instead of crashing.
  Public-view reads refresh the limits; older servers without bounds use neutral copy without
  a range. Discovery plus confirmation credit-time estimates are unchanged.

#### Added

- Deposit-address types carry the credit minimum and per-transfer token bounds, including the
  public-view parser and regenerated server SDK types and schemas.

### Python SDK (`phala-pay`)

#### Added

- Regenerated `DepositAddressAsset` includes `min_amount` (minimum credit in USD cents) and
  the per-transfer minimum and maximum atomic amounts.

## [0.10.4] - 2026-10-13

### Changed (operators)

- `ForwarderFactory` `0x45466D37587E6E46DC35eB96b74ba3D3b1E5b747` and its forwarder implementation
  are deployed on Ethereum mainnet and Base mainnet and verified on two providers per chain
  (deploy/CONTRACTS.md, "Mainnet"). The daily contract verification no longer treats chains `1`
  and `8453` as pending, so an empty or mismatched deployment on either chain now fails it.

### Fixed (operators)

- Coverage uses separate Transfer-recipient and factory-address log queries so Ankr accepts
  the full 1,000-address cap; `topup rpc check` exercises those same queries. Receipt-log
  self-tests tolerate optional `blockTimestamp` metadata, and dual contract/preflight checks
  compare both headers at the lower finalized height, with contract failures reporting their
  result or error. The production launch allocation uses Ankr read + BlockPI verify while staging
  stays on Ankr + Infura; caps and runtime checkpoint advancement remain unchanged.

## [0.10.3] - 2026-10-12

### Fixed (operators)

- Pump persistence takes the chain advisory lock before deposit rows, matching coverage and
  finality and preventing a pump/coverage deadlock. Frozen chains still permit waits and retries.
- Coverage reads unmarked deposits only for the addresses and stored block ranges covered by
  that round. Out-of-range deposits, including unresolved and slow confirmations, keep their
  own shared claim and backoff instead of consuming unbudgeted hourly receipt reads.

## [0.10.2] - 2026-10-12

### Fixed (operators)

- A confirmation claim that declines a deposit now releases its row lock before returning instead
  of holding it until the pool's background return task sends the queued `ROLLBACK`, which could
  make the finality watcher skip that deposit for a tick. Refund verification, finality evidence
  and reversal, scanner snapshot retries, hints, webhook disabling, treasury restoration, and
  metadata updates also release their locks before returning.

## [0.10.1] - 2026-10-12

### Fixed (operators)

- Repair the daily contract verification workflow for the `rpc` read/verify configuration:
  resolve both environment configs in independent matrix jobs, map public RPCs through the
  contracts network registry, reuse the full deployment checker and daily Sepolia Safe check,
  and compare route addresses with the deployment report. Reviewed pending chains `1 8453`
  permit only two exactly empty code results with warnings and summaries; remove each in its
  deployment-evidence PR. Service RPC keys remain outside GitHub.
- Replace the production v0.10.0 launch runbook with the ordered owner procedure and sign-off
  checklist. Document the accepted shared-account pilot budget, staging SDN prerequisite, manual
  monitoring and uptime risk, optional staging separation, website CSP decision, and first-launch
  recovery. Run from a private work directory, shred local key copies, bind every dispatch to
  the approved main commit, and verify drill deletion by its saved VM id. Track staging's move
  with an owner and batch production-attested comment edits with the next upgrade. Align the
  RPC, sanctions, alert and integration references with v0.10.0 behavior.

### Python SDK (`phala-pay`)

#### Documentation

- Describe the required `PhalaPay(api_key, pins=...)` constructor and deployment trust pins in
  both modes, replacing the removed individual constructor pin arguments and test-mode fallback.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- `@phala/pay-react`'s `--pp-color-selected` theme token colors the selected tab's underline and
  the checked network or token choice's border. It defaults to `--pp-color-primary`, so existing
  themes look the same. A host whose primary color is a light fill (a lime pay button on a white
  card) sets it to a color with 3:1 or more contrast against the background, as WCAG 1.4.11 asks,
  instead of styling `.pp-choices__input:checked` or `.pp-tabs__tab[aria-selected]`. Forced-colors
  mode still draws the selection in `Highlight`.

#### Fixed

- `<Checkout>`'s browser wallet button's accessible name now matches its visible text
  (`Pay with crypto <wallet>`, for example "Pay with crypto MetaMask") instead of
  `Pay with crypto (<wallet>)` (WCAG 2.5.3, axe `label-content-name-mismatch`). Integrations and
  tests that select the button by its accessible name must update the name.
- `<Checkout>`'s browser wallet button no longer breaks its label or the wallet's name across lines
  on a narrow screen ("Pay with / crypto Test / Wallet" at 320px): each stays whole, and the
  wallet's name goes under the label where both do not fit.
- `<DepositAddress>` promised a payer the hinted wallet-payment time, for example "credited at the
  market rate on arrival, usually in about 30 seconds on Sepolia and about 7 seconds on Base
  Sepolia". `<DepositAddress>` submits no transaction-hash hint (the payer's own wallet or exchange
  gives it no hash), so since v0.10.0 such a transfer waits for the 5-minute discovery scan before
  confirmation. Each network's time is now that scan plus the public view's
  `typical_credit_seconds`: "credited at the market rate, usually within about 6 minutes on Sepolia
  and about 5 minutes on Base Sepolia". `<Checkout>` is unchanged.

## [0.10.0] - 2026-10-10

### Changed (operators)

- Confirmation uses bounded head-only probes: Depth six probes at the fixed estimated-depth
  anchor plus 4/12/28/60/124 seconds, Safe three and Finalized seven at 384-second intervals.
  Height-only exhaustion enters slow lane L and rechecks after 60 seconds, ten minutes, then
  hourly; it confirms when both heads qualify without waiting for checkpoint. DB gauges alert
  on ten-minute L occupancy and current/rolling-entry totals above one per environment.
  Missing/conflicting evidence stays in S under one shared atomic read lease and backoff;
  terminal evidence flows directly to valuation. Re-inclusion can change position but cannot
  change transfer identity. Price retries reuse the exact new-path proof linked atomically to the
  current final marker; legacy markers and proofs predating S require fresh watcher evidence.
  Finalized price failures retain the ten-method per-endpoint ceiling. Expand-only
  counters/history survive rollback, but N-1 keeps its old RPC allocation. Production's operational
  deposit allocation is 46/day (staging 20) to retain 10.04% shared Infura budget headroom.

### Breaking (operators)

- Replace the deprecated Chainalysis oracle with verified OFAC SDN snapshots and audited manual
  supplements. Allow outbound HTTPS to the SLS and its published S3 host. The service verifies
  the publication hourly; without a fresh snapshot, negative answers hold (default limit 24h).
  `chain.sanctions_oracle` remains parsed for N-1 rollback and is removed in N+1. Before a
  production rollback, pause all screening-dependent fund processing, regardless of manual
  entries, until N is restored and verified screening is healthy. A passing database/binary
  rollback drill does not authorize settlement with N-1's stale oracle.
- The pilot permanently caps issued addresses at 1,000 per chain, counting all historical
  addresses. Quotes and deposit addresses return non-retryable `422 address_capacity_reached`
  at the cap. Operators must run the pre-upgrade count check; alerts warn at 70% and 90%.
  Capacity growth requires a reviewed paid-provider or token-wide scanning/indexer upgrade.

- Replace RPC company, budget and group registries with one strict `rpc` read/verify pair per
  route or price chain. Seal the complete secret set with `TOPUP_RPC_ANKR_KEY` and
  `TOPUP_RPC_INFURA_KEY`. Deploy preflight checks the actual compose environment path.
- Quote cancellation requests keep the quote open and its exposure reserved until its address
  catches up to dual finalized coverage past `expires_at`. Quote objects add
  `cancel_requested_at`; completion emits `quote.canceled`. Expiry uses the same evidence gate.
- Fresh quote price snapshots are capped at 60 per price chain/environment/UTC day. Exhaustion
  returns retryable `503 price_unavailable`; the twelve-second reuse limit is unchanged.
  Production and staging share provider free quotas: their operational deposit allocations are
  46/day and 20/day respectively. Keep hourly dual custody on every routed chain/token pair;
  the required positive `max_attached_pending_refunds` deployment setting enforces production's
  limit of two attached-pending refunds and staging's limit of one per environment.
- Remove RPC recovery/resume commands, member pools, review sweeps, single-source backstops and
  custom head-poll flags. The expand-only migration preserves rollback to the prior stable
  release, whose RPC frozen/anchor/recovery state must be resolved before starting this version.

### Added

- Admin-signed manual sanctions add/remove endpoints with transactional audit, snapshot
  provenance in screening evidence and daily reports, and sanctions refresh/freshness metrics,
  alerts and an operator runbook. Activating a snapshot re-screens current and pending treasuries
  and pending refund destinations across all EVM chains.
- API-key authentication uses a database slot gate sized to half the pool (at least one slot).
  A checksum-valid Bearer key waiting more than 250 ms returns `503 unavailable` with
  `Retry-After: 1`; the request has not executed. Malformed or checksum-invalid keys still return
  `401` without taking a slot. Payer reads, health checks, and admin authentication use their
  existing admission paths.
- Object-scoped transaction-hash hint endpoints for quotes and deposit addresses acknowledge
  admitted requests with `202 received`, use client-secret or merchant write authentication, and only
  record dual-verified successful routed transfers at confirmation. Hard call, time, concurrency
  and UTC daily task limits fall back to scanning; hints never establish negative coverage.
  Complete evidence is fetched independently after both endpoints reach confirmation depth;
  receipt lag and confirmation-time reorgs stay within the whole-task budget. Endpoint readiness
  loss parks tasks, and cancellation or panic releases running tasks. Hint counters expose budget
  claims, recorded deposits, exhaustion, deferral and parking. Object credentials gate rate limits;
  hint endpoints omit peer-IP limits because TCP ingress shares one peer across all clients.

- Dual finalized coverage and per-address backfill markers, independently verified deposit evidence,
  and durable agreed checkpoints. Contract code mismatch freezes only its chain; audited lifts
  require a fresh passing dual-source check.

### Changed

- Confirm and finality-watch checks of absent transfers share durable once-only unresolved entry
  timestamps and the one-minute/ten-minute/hourly schedule. Due unresolved deposits at the
  persisted finality checkpoint are checked only by the watcher; agreed positive transfer evidence
  returns provisional correction and valuation to confirm, retaining unresolved entry history.
  Coverage freezes immediately when dual-agreed boundary hashes contradict persisted checkpoint
  or coverage evidence. Refund concurrency is a required positive deployment setting (production
  2, staging 1); the one-new-attachment rolling-24-hour limit and reservation safety are unchanged.

- Unresolved deposit finality checks back off from every minute for the first ten minutes unresolved,
  to every ten minutes until six hours, then hourly; normal newly due finalization and the
  one-hour pending-after-reorg alert are unchanged. Only one service-known replacement candidate
  may be read on both endpoints; multiple candidates alert and keep the deposit unresolved.
  DB-derived per-chain gauges track current unresolved stock immediately and distinct first
  unresolved entries over the rolling 24 hours, retaining resolved entries in that window.
  Either environment total above one alerts; operators must pause new quotes until both
  counts return to at most one. The first unresolved timestamp survives rechecks and rollback.
- Payment discovery runs every five minutes, dual finalized checkpoints are independently
  verified and published every ten minutes, and complete dual log coverage runs hourly.
  Observation-chain contract recovery remains every minute and admitted hint processing keeps
  its seconds-scale fast path. Without hints, discovery adds up to five minutes (mean 2.5), plus
  confirmation and processing. Newly due deposit finality/reversal and checkpoint-conflict detection
  add up to ten minutes plus processing; log-only conflicts still wait for coverage. Expiry,
  cancellation completion and reservation release still require dual coverage: allow chain
  finality plus ten minutes for the checkpoint, one hour for coverage and five seconds for expiry.
  Coverage lag now warns after two hours; Sentry monitors track all three independent cadences.
  Every sixth coverage round scans up to 19,200 blocks (every six hours); normal rounds retain
  3,000 blocks. Healthy continuous recovery can clear a 24-hour-equivalent backlog within twelve
  hours, subject to the recovery-day deposit/factory operational caps. Failures, restarts and
  address backfill extend these bounds. Custody remains hourly and coverage-pinned, so a newly
  finalized discrepancy can take about 130 minutes plus RPC time to freeze the chain. Chain-time
  quote eligibility is unchanged; later processing can change fresh valuation and sanctions results.
- **Breaking:** Each environment enforces its configured attached-pending refund cap (production
  two, staging one) and admits one new refund transaction attachment per rolling 24 hours across all merchants and modes. `mark_paid` returns
  non-retryable `422 refund_attachment_limit_exceeded` when either limit would be exceeded; contact
  the operator before sending or attaching another payout. Refusals keep the pending reservation,
  idempotent repeats consume no quota, and existing attachments continue dual-source verification.
  Admitted transaction hint tasks are capped at 80 per environment/UTC day; fresh quote snapshots
  remain capped at 60 per price chain/environment/UTC day, with alerts at both caps.
- **Breaking:** Refund transactions never seen by either endpoint after 24 hours remain `pending`
  and keep their reservation, with `TopupRefundProgressAge` alerting the operator. They no longer
  become `failed` with `transaction_not_found` or emit `refund.failed`; merchants cannot refund
  the reserved amount again or cancel after `mark_paid`. Attached refunds are checked every 60 s
  for the first 30 min, every 10 min until 24 h, then hourly until finalized verification resolves
  them. Historical failure values remain readable.
- **Breaking:** Global API overload on transaction-hint endpoints returns the standard retryable
  `503 unavailable` instead of `202 received`, before reading the request body. Admitted hints
  retain their quiet acknowledgement behavior.

- Removed the per-source pre-authentication budget: Phala's TCP ingress exposes only the shared
  gateway's WireGuard address, so one client could exhaust it and cause every merchant to receive
  `429`. There is no per-client-IP limiting; see
  [API admission limits](docs/configuration.md#api-admission-limits) for the protection model.
- Quote pricing failures now return retryable `503 price_unavailable` instead of `unavailable`.
  Routed chains that are not ready return `503 chain_unavailable`.
- **Compliance-relevant behaviour change:** Screening uses the latest verified local snapshot at
  decision time. A hit in the active OFAC snapshot or manual list rejects even when stale or the
  other list read fails. A negative answer clears only with a fresh snapshot and successful list
  reads; otherwise `sanctions_inconclusive` holds and retries. For credit delivered before a
  restore, a hit preserves the credit and blocks its sweep; an uncertain answer holds without
  changing delivered value.

- **Breaking:** `topup restore-check --expected-heartbeat-at` is now `--failure-at`, and the
  restore report's `expected_heartbeat_at` JSON field is now `failure_at`. Both refer to the
  externally recorded failure instant.
- Request deadline errors now say "the request did not complete within its deadline; retry"
  instead of blaming the database, with `503 unavailable` and `Retry-After: 2`.
- Price adapters are shared across routes and coalesce concurrent fetches. Quotes may reuse
  on-chain observations for up to 12 s, with source freshness checked on every use; crediting
  (confirm) always fetches fresh and only coalesces concurrent fetches. CEX prices and sequencer
  uptime only coalesce. TWAP sampling fetches each shared pair once per interval.
- Quote pricing has a 15 s budget and returns pricing unavailable when it expires, leaving room
  for database work within the request deadline. Cache provenance is included in pricing audits;
  new metrics report cache outcomes and pricing budget expirations.

### Fixed

- Freeze persisted boundary conflicts from either successful RPC endpoint even when its peer
  errors. Preserve terminal proofs and final markers across held-settings waits, so subsequent
  business retries reuse the same evidence without chain reads; watcher completion reflects
  the actual handoff persistence result. Handoffs without a reusable terminal proof enter S
  and persist its backoff atomically with the version-checked transition.

- Reference-product sweep groups retain their last successful balances and sweep history for up to
  ten minutes when a refresh fails, while disabling stale signable calls.
- Deploy pause and resume requests retry transport errors and HTTP 408, 429, 500, 502, 503, and 504
  responses; each attempt is signed fresh, delays are at least 1 second, and the operation is bounded
  by a 60-second deadline.
- Kraken pricing uses order-book mid instead of a potentially stale last trade, retaining bid,
  ask and last in audit evidence. Checks with spreads above `max_deviation_bps` are unavailable
  (`wide_spread`), allowing failover without recording price disagreement.
- `GET /v1/forwarders?sweepable=` screens only the requested chain's treasuries concurrently with
  local list reads. The clear-verdict cache is removed, so snapshot and manual-list changes are
  visible on every decision.
- List endpoints for quotes, refunds, and forwarders use account-scoped indexes, and refunds load
  in one query; they scanned whole tables as history grew. Heartbeat reads use a timestamp index
  while preserving timestamp ordering.
- Database pool acquisition timeouts and closed pools now return `503 unavailable` instead of
  `500 internal_error`, allowing retries without saving an idempotency response.

### Removed

- **Breaking:** the admin endpoint `POST /v1/admin/recording/resume` and the account's
  `payment_settings.legacy` field. Recording starts immediately after migrations; an incomplete
  payment-settings cutover refuses startup and must be completed on 0.9.x before upgrading.
  Historical `legacy` revisions and their deposit bindings remain supported.
- **Breaking:** `topup migrate` no longer accepts `--config`; configuration validation uses
  `topup config check`. Migration refuses databases that require the old cutover before applying
  any migrations. Complete the cutover on 0.9.x first.
- **Breaking:** the reusable Deploy workflow no longer accepts bootstrap_maintenance; upgrades from 0.8.x are unsupported.
- **Breaking:** route files no longer accept the legacy pricing section; use price. Coin Metrics is no longer a recognized source.

### Security

- The service image's smokescreen and the PostgreSQL image's WAL-G and gosu are rebuilt with Go
  1.27.2 and `golang.org/x/net` 0.60.0 (with `golang.org/x/crypto` 0.57.0 for WAL-G), fixing
  CVE-2026-78667, CVE-2026-78669 and CVE-2026-97031.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- Browser `submitTransaction` and automatic submission after `payWithWallet` broadcasts a retrieved
  quote's payment. `<Checkout>` inherits it. Server resources expose `quotes.submitTransaction`
  and `depositAddresses.submitTransaction`.
- Generated server error-code types include `address_capacity_reached` and `chain_unavailable`;
  unknown future codes remain accepted.
- Quote types expose `cancel_requested_at`, including the browser's parsed `ClientQuote`.
- `CheckoutError.status` exposes the HTTP status when the error came from a response.
- `<DepositAddress onChange(state)>` receives the public view after the first successful read
  and then once per content change, so integrators can update their UI without additional polling.

#### Changed

- **Breaking:** `@phala/pay-server` exports the merchant client and API types, with `Forwarder`
  naming the API response type instead of contract pins. Replace `ForwarderResponse` imports with
  `Forwarder`. Offline functions are exported only from `@phala/pay-server/helpers`; move pins,
  ledger, address, webhook and sweep helper imports to that entry.
- Checkout and React deposit-address polling use uniform ±20% jitter, pause in hidden tabs, and
  read immediately on visibility regain. `Retry-After` remains a minimum delay.
- `<DepositAddress>` uses an idle base interval of `max(pollInterval, 15000)` after ten minutes
  without an observed change;
  any view change or visibility regain restores the normal interval and resets the idle window.
- Checkout stops after three consecutive non-terminal 4xx responses other than 408/429 and
  surfaces its existing error state. 404 still stops immediately as `invalid_client_secret`.
- **Breaking:** `<Checkout>` and `<DepositAddress>` are restyled with a neutral default theme
  (primary `#171717`, dark `#fafafa`; zinc greys; the page's font) and draw no frame, background,
  or width of their own: place them in your card or dialog, with the theme that matches it. Update
  your stylesheet:
  - Without `theme`, defaults suit light backgrounds only; on dark hosts map every color
    variable, as an unmapped one keeps its light default.
  - The theme is these custom properties on `.pp-root[data-theme]`: `--pp-color-surface`,
    `-text`, `-text-muted`, `-border`, `-input`, `-primary`, `-primary-foreground`, `-focus`,
    `-success`, `-warning`, `-danger`; `--pp-font-family`, `--pp-font-family-mono`,
    `--pp-font-size` (default `14px`; `1em` follows the page); `--pp-radius`; and
    `--pp-control-height`. Renamed, and an old name is silently ignored, so rename it in your
    mapping: `--pp-accessible-color-on-color-primary` to `--pp-color-primary-foreground`,
    `--pp-color-text-secondary` to `--pp-color-text-muted`, `--pp-border-radius` to
    `--pp-radius`. Removed: `--pp-root-border`, `--pp-root-padding`, `--pp-root-max-width`,
    `--pp-root-background`, `--pp-color-background`. The focus ring is `--pp-color-focus`, no
    longer the primary color. The network and token choices' edges are the new
    `--pp-color-input` (default `#8a8a93`, dark `#71717a`, 3:1 or more against white, `#f4f4f5`,
    and dark backgrounds), no longer `--pp-color-border`, which now draws only dividers and the QR
    code's frame: map it to a control-border token of yours that keeps 3:1.
  - Classes are BEM-style blocks: `.pp-summary` (`__amount`, `__meta`, `__network`,
    `__test-mode`; were `.pp-amount`, `.pp-subtitle`, `.pp-badge`), `.pp-status` (`__icon`,
    `__text`, `__note`, `__countdown`; was `.pp-countdown`), `.pp-tabs` (`__tab`, `__panel`; was
    `.pp-tab`), `.pp-button` (`__icon`, `__detail`; was `.pp-wallet-name`), `.pp-qr`
    (`__code`, `__caption`; was `.pp-qr-panel` around `svg.pp-qr`), `.pp-field` (`__label`,
    `__value`, `__text`, `__group`; was `dt`, `dd`, `.pp-value`), `.pp-tx` (`__text`, `__hash`),
    `.pp-choices` (`__legend`, `__option`, `__input`), `.pp-payments` (`__item`,
    `__dot`), `.pp-intro` (was `.pp-subtitle`), and `.pp-skeleton`. `.pp-root`, `data-theme`,
    `.pp-fields`, `.pp-notice`, `.pp-message`, `.pp-wallets`, and `.pp-copy` keep their names;
    `.pp-icon-label` is gone, as `NetworkIcon` and `AssetIcon` render one `svg.pp-icon` (with
    `role="img"` when not decorative).
  - The status row's tone (`data-tone`) shows only in its icon, on a neutral surface. Copy
    buttons are 32px icons with a 44px target, named "Copy …" by `aria-label`; their live region
    is empty until it announces "Copied" or "Copy failed". The transaction line has a copy button.
    The countdown is a `role="timer"`. Live regions are always rendered and filled when needed:
    `<DepositAddress>`'s `role="status"` line is empty while connected, so that tests looking for
    no status should expect empty text.
  - Receive addresses and token contracts are shown in full in groups of four characters after
    `0x`, wrapping only between groups and copying without spaces. Testing Library's
    `getByText(address)` no longer finds them, as the text is split across groups: match the
    element's `textContent` instead. Playwright text queries are unaffected.
  - Deposit network and token choices are native radios drawn as 44px buttons, with focus
    distinct from selection. The QR code has the standard four-module quiet zone inside 8px of
    white. Loading shows a placeholder; transitions stop under `prefers-reduced-motion`; in
    forced-colors mode the selected choice and tab keep a `Highlight` border.

#### Removed

- **Breaking:** `@phala/pay-server` no longer exports `WebhookSignatureError`; use
  `SignatureVerificationError`.

### Python SDK (`phala-pay`)

#### Added

- Quote objects expose `cancel_requested_at` for deferred cancellation requests.
- `quotes.submit_transaction` and `deposit_addresses.submit_transaction`, with matching
  lower-level forwarding and regenerated clients in lockstep with JavaScript.

#### Removed

- **Breaking:** the legacy `PhalaPay` constructor (deprecated in 0.9.2); use pins or
  `PhalaPay.from_env()`.
- **Breaking:** `phala_pay` no longer exports the `TopupError` alias; use `PhalaPayError`.
  The low-level `topup_sdk.TopupError` remains available.

## [0.9.2] - 2026-10-05

### Fixed

- Chainlink sources omitting `rpc_group_b` with `rpc_group: a` when the route's second RPC group is
  literally `a` (e.g. `["x", "a"]`) previously read one group twice, silently losing A/B
  independence. Upgrading reads two independent groups and may newly reject quotes as `divergent`.
  Configurations setting `rpc_group_b` explicitly are unaffected and need no action.
- Sequencer uptime validation now checks the groups the service reads; previously it looked up
  `a`/`b` literally while the service resolved them as route aliases. Runtime is unchanged.
  Configurations that only validated under the old lookup may now be rejected by `config check`.
  Shipped staging, example, and examples/ configurations use non-alias sequencer group names and are
  unaffected.

### Python SDK (`phala-pay`)

#### Changed

- The 60 resource method signatures that previously declared `request_deadline` and
  `upgrade_tolerance` now show `**options` in `help()` and `inspect.signature()`; the accepted
  runtime keywords are unchanged. Unknown-keyword `TypeError` messages no longer include the
  method name prefix.

#### Deprecated

- The legacy `PhalaPay` constructor is deprecated and emits `DeprecationWarning`; it will be
  removed in 0.10.0. Configure pins or use `PhalaPay.from_env()` instead.

## [0.9.1] - 2026-10-05

### Upgrading from 0.8.x

- 0.9.0 cannot be deployed with Deploy. Upgrade 0.8.x directly to 0.9.1 and follow every step of
  [0.9.0's "Upgrading from 0.8.x"](https://github.com/Phala-Network/phala-pay/releases/tag/v0.9.0),
  including the pre-upgrade backup and the one-time `bootstrap_maintenance: true`.

### Fixed

- Deploy fetches `deploy/deadline.sh` with `deploy/verify-release.sh` at the release commit, so release
  verification no longer fails before any change (0.9.0's Deploy stopped at "Verify the release").
  A CI check keeps all three consumers fetching every script `verify-release.sh` sources.
- The 0.9.0 kit's example environment failed `topup config check`; production examples now use
  Chainlink USDC/USDT routes, and PHA is explicitly limited to noncommercial rehearsal.
  CI validates every shipped environment config and example route template.
- Cross-org callers can now pass `SENTRY_DSN`; the example passes the maintenance key and
  `bootstrap_maintenance` input.

## [0.9.0] - 2026-10-05

### Upgrading from 0.8.x

- **Breaking:** rollback is restore-only: **no rollback to 0.8.3; restore required**. Keep a
  pre-upgrade backup and follow the [restore runbook](deploy/RESTORE.md); no 0.8.x rollback is
  supported.
- **Breaking:** migrate route `pricing` to `price`, configure independent observation RPC groups
  and the Base sequencer gate, and replace restricted price sources. See the
  [configuration migration](docs/configuration.md#price-sources).
- Set up an independent maintenance key in attested `maintenance_keys` and the deployment
  Environment before using planned upgrade admission. Follow
  [maintenance key setup](deploy/README.md#planned-upgrade-admission-and-downtime), including
  the explicit first-rollout bootstrap procedure.
- **Breaking:** migrate JavaScript imports to the three packages using the
  [import table below](#js-sdk-phalapay-phalapay-react-phalapay-server); review Python's typed
  transport errors and stricter validation before upgrading.
- Pin every SDK to the service version: `@phala/pay`, `@phala/pay-react`, `@phala/pay-server`, and
  `phala-pay` must all use **0.9.0** with service **0.9.0**.

### Added

- Planned upgrade admission uses an audited, process-owned mutation pause with an expiring lease.
  New mutations return `503 service_maintenance` with `Retry-After`; reads and in-flight work
  continue. Deployment health checks resume admission, with failure cleanup, automatic expiry,
  and a [manual-clear runbook](deploy/runbooks/instance-maintenance.md). Business pauses remain
  in effect. Deploy artifacts and the job summary record sampled first-failed/first-healthy
  downtime.
- Independent maintenance signing keys and key IDs: attested `maintenance_keys` authorize only
  instance pause/resume; other admin routes return audited `403 permission_denied`. Full
  operator admin authority remains outside deployment CI.
- Sentry business alerts for webhook backlog and stalled delivery, internal signer/egress
  failures, stale RPO heartbeats, overdue treasury/refund work, and ingress certificate expiry.
  Probes emit on state transitions with hourly reminders and log recovery without an event.
  Outbox alerts detect overdue processing and exclude known failing merchant endpoints; backlog
  warnings require at least two eligible endpoints. Staging synthetic alert commands and a
  production DSN preflight check support verification.
- Capacity alerts for pgdata/observability disk usage at 75%/90%, pending WAL size/age, and stale
  probes. Data retention remains seven years, with documented safe disk-pressure response.
- Licence-free `uniswap_v2_twap` PHA/WETH × Chainlink ETH/USD pricing, pinned to one A/B-agreed
  Ethereum block. One-minute samples persist across restarts; prices require a continuous window
  of at least thirty minutes, with liquidity, spot divergence, freshness and sample jump guard
  rails and distinct price refusal alerts. PHA defaults use TWAP/Kraken: value at
  min(TWAP, current spot) × ETH/USD and compare current Uniswap spot × ETH/USD against current
  Kraken PHA/USD. Default spot/TWAP divergence is 3%, pausing faster moves; the stricter policy
  starts a new thirty-minute observation window. PHA remains staging-only because no second
  Allowed independent source exists; production stablecoin routes are unaffected.
- Migration compatibility floors and checksum checks for N-1 rollback, verified against the
  actual previous-release image. 0.9.0 establishes the compatibility-ledger protocol with an
  explicit legacy bootstrap boundary; the restore-only declaration below governs this upgrade.

### Changed

- **Breaking:** replace route `pricing` with explicit `price` stablecoin sources or ordered
  volatile primary/check/FX lists. The legacy parser remains available for one migration window
  and emits the new shape; mixed schemas and restricted legacy sources fail validation. Replace Coin Metrics
  with reviewed Chainlink/exchange sources, configure mainnet A/B observation groups and testnet
  markers, and add the Base sequencer gate. Stablecoin defaults use only Allowed on-chain
  Chainlink data; production rejects PermissionRequired/Prohibited sources. See the
  [migration guide](docs/configuration.md#price-sources).
- Price sources fail over independently within ordered roles and fail closed on insufficient
  evidence. Stablecoins credit exactly $1 only with a fresh in-band observation and no fresh
  depeg; volatile assets require two agreeing independent companies. Chainlink freshness allows
  the pinned heartbeat plus 600 seconds without weakening completeness, agreement or peg gates.
- WAL-G uploads, backup listings and restores have separate configurable deadlines and retry
  budgets. Timed-out recovery fetches abort recovery instead of promoting a partial restore.
- Ingress TCP connect/client/server timeouts are 5s/30s/30s. Production preflight enforces Sentry
  configuration; capacity thresholds use the shared business alert emitter. Deploy stages and
  network calls have elapsed-time deadlines with timeout diagnostics.
- Expand-only migration `20261029000000_uniswap_twap` adds immutable observation history without
  changing payment tables or permissions. Scale migrations `20261029030000`–`20261029030005` add
  two cursor tables and five indexes without changing existing rows or constraints. Their
  compatibility ledger retains floor `20261028000002`: compatible protocol-aware binary rollback
  uses the previous config and retains observations. This does not permit rollback to 0.8.x.
- Local SDK sandbox and CVM rehearsals use disposable TLS ingress with a run-scoped certificate,
  preserving HTTPS validation and normal system trust roots. Hermetic local Chainlink, Uniswap
  and exchange fixtures support price rehearsal.

### Fixed

- Price RPC groups tolerate small pinned-read head regressions and fail over within a group.
- Image builds retry once without caches for recognized Actions cache transport failures only;
  cache export failures no longer fail builds, and diagnostics remain available.
- Backup health requires a current-timeline base backup and fresh WAL data, backlog and LSN
  progress; old backlog uploads cannot refresh recovery age. First base backups retry with
  capped backoff until successful.
- Failed critical restore checks block acceptance and unfreeze. An explicit administrator
  override requires a reason and is recorded atomically in audit history.
- Local restore drills use disposable Sepolia and Base Sepolia Anvil chains with distinct A/B
  RPC endpoints and contract fixtures. They enforce the 60-second RPO from failure to the last
  replayed committed marker, including upload latency; RTO includes unfreeze and a successful
  merchant API request.
- API body reads are bounded to 5 seconds and request processing to 25 seconds; health checks
  have independent capacity and a 2-second database deadline. API connections have a 30-second
  read idle timeout and a 60-second hard lifetime, bounding incomplete headers and keep-alive work.
- Scan all issued addresses, including retired addresses, in durable pages of 1,000. Finalized
  and confirmation cursors advance only after every address page commits. Reconciliation uses
  persistent rotating pages for historical credit, derivation, custody, and flush-link checks,
  with a bounded 4,000-entry derivation cache and concurrent query indexes. Post-restore row checks
  still traverse the complete ledger.

### Breaking (operators)

- 0.9.0: **no rollback to 0.8.3; restore required**. No rollback to any 0.8.x release:
  use the pre-upgrade backup and [restore runbook](deploy/RESTORE.md). Route configuration and
  SDK changes also prevent rollback. 0.9.0 is the first compatibility-ledger protocol release;
  from 0.10.0 onward, real N-1 rollback is enforced unless an operator declaration and a raised
  compatibility floor require restoration. N-1 is always the latest stable release.

### JS SDK (`@phala/pay`, `@phala/pay-react`, `@phala/pay-server`)

#### Added

- Opt-in `upgradeTolerance` in `@phala/pay-server` for GET and idempotent POST retries across
  maintenance, connection failures, and gateway 502/503/504 for up to five minutes. Explicit
  deadlines and cancellation remain effective; keys and bodies stay fixed. Browser core checkout
  and React deposit address polling preserve their last view through outages and show a neutral
  reconnecting state.
- Merchant server client at `@phala/pay-server`: all OpenAPI resources, typed parameters/responses,
  verified quote/address results, two-variable `PhalaPay.fromEnv()`, frozen pins parse/encode,
  bound Ed25519 webhooks and `checkoutParams` with browser-exported `CheckoutParams`.
- Deadline-bounded transport with attempt timeouts, jitter, Retry-After, frozen POST idempotency,
  redirect refusal, lossless integer validation, cancellation and typed redacted errors.
- Pure `depositNetAmount` / `balanceDelta` helpers with monotone ledger convergence and strict
  validation, covering all five shared fixture groups.
- `@phala/pay-server/helpers` for keyless address, webhook and offline sweep builders. Existing
  server helper exports remain available; `ForwarderResponse` names the generated API forwarder
  while `Forwarder` retains its legacy contract-pins type.

#### Changed

- **Breaking:** the JavaScript SDK is now three packages. `@phala/pay` is framework-free browser
  code, `@phala/pay-react` contains the React components and `styles.css`, and `@phala/pay-server`
  contains the merchant client and server helpers. Migrate the removed entry points as follows:

  | Old import | New import |
  | --- | --- |
  | `@phala/pay/react` | `@phala/pay-react` |
  | `@phala/pay/styles.css` | `@phala/pay-react/styles.css` |
  | `@phala/pay/server` | `@phala/pay-server` |
  | `@phala/pay/server/helpers` | `@phala/pay-server/helpers` |

  Install the new package explicitly at the service version. `@phala/pay` has no React peer
  dependency or server/key-handling code.
- **Breaking:** `@phala/pay-server` rejects browser-like environments before reading credentials.
  Move browser offline helper imports to `@phala/pay-server/helpers`. Node.js >=20.3, Bun and
  Deno server runtimes are supported when fetch, AbortSignal.any and WebCrypto are available.
  The browser core entry and existing checkout props remain keyless.
- **Breaking:** duplicate webhook signing headers and non-exact UTF-8 bodies are rejected. The
  legacy `WebhookSignatureError` export is an alias of `SignatureVerificationError`.

### Python SDK (`phala-pay`)

#### Added

- Pins-based `PhalaPay` configuration and `from_env()`, bound webhook verification, checkout
  parameters, and paginated address validation. Checkout handoffs bind the originating verified
  quote and revalidate its address.
- Pure ledger helpers validate snapshots and merge cumulative refunds and reversals without
  floats or input mutation. Unknown webhook types are ignored while their raw objects remain
  available.
- Opt-in `upgrade_tolerance` at client construction and per resource call for GET and replayable
  idempotent POST retries through maintenance, network/attempt timeouts, and gateway 502/503/504
  (including HTML) for at most five minutes. Explicit deadlines stay hard limits, body/key stay
  fixed, and interrupts or replayed errors terminate retries. Interactive defaults remain
  15 seconds per attempt, four attempts, and 60 seconds total.

#### Changed

- **Breaking:** transport failures are wrapped in typed SDK errors; update handlers that catch
  underlying transport exceptions. Diagnostics redact API keys and client secrets.
- **Breaking:** enforce immutable canonical pins, API key checksums, origin and response identity
  checks, and checkout handoffs from the originating verified quote. Redirects and invalid
  pagination are rejected; callers relying on previously accepted invalid inputs must migrate.
- Use one transport path for POST replay, explicit per-call controls, deadline and body timeouts,
  bounded jitter and Retry-After; borrowed transports retain their original ownership.

## [0.8.3] - 2026-10-04

### JS SDK (`@phala/pay`)

#### Added

- Branded chain and token icons in Checkout and DepositAddress, with mainnet-family artwork on testnets
  and neutral monogram fallbacks. Export `NetworkIcon` / `AssetIcon` from `@phala/pay/react`
  and framework-free `networkIcon` / `assetIcon` markup accessors from `@phala/pay`.
  Six SVGs are vendored from MIT-licensed web3icons, without a runtime dependency or injected styles.

#### Changed

- Checkout and deposit-address copy is shorter, with exchange withdrawal-fee guidance in the
  manual-transfer panel. Checkout defaults to QR when no browser wallet is discovered; payment
  tabs use single-line labels. Spacing is tighter with 44px touch targets.
- The React frame supports `--pp-root-border`, `--pp-root-padding`, `--pp-root-max-width`, and
  `--pp-root-background` overrides for embedding in host dialogs; frame defaults are unchanged.

#### Fixed

- `retrieveQuote` and `retrieveDepositAddress` trim `apiBase`'s trailing slashes in linear time;
  the previous `/\/+$/` pattern was quadratic on a long run of slashes
  (CodeQL `js/polynomial-redos`).

## [0.8.2] - 2026-10-03

### Added

- Live provider and stage elapsed-time diagnostics for read-only contract verification during
  deployment preflight, without printing RPC URLs or credentials.

### JS SDK (`@phala/pay`)

#### Fixed

- Reject invalid webhook time options and malformed signed resource objects; preserve the
  default 300-second window, exact matching at zero, raw-body verification, and key rotation.

### Python SDK (`phala-pay`)

#### Fixed

- Validate webhook time options and delivery timestamps consistently with the JS SDK; the
  low-level event verifier rejects malformed envelope fields instead of converting their types.

## [0.8.1] - 2026-10-03

### Fixed

- CVM startup with inline Compose configs: topup uses the writable root filesystem required by
  Docker's config injection, while retaining its non-root user and other service hardening.
  The rehearsal now shares the release policy; Docker creation and recreation of every rendered
  variant, including the reference product, run in CI.

## [0.8.0] - 2026-10-03

### Added

- Bounded HTTP request counters and latency histograms in signed admin metrics, including
  authentication, load-shed and read-only errors; documented operational service objectives.
- RPC operational alerts through the existing Sentry integration, with a one-minute group outage
  threshold and an RPC health runbook. Durable metrics expose their last successful refresh time.

### Changed

- Encode metrics with the pinned standard Prometheus client and enforce merchant/client-secret
  quotas with the existing pinned governor library, preserving tenant/mode and joint admission.
- Separate treasury ownership proofs, tenant-scoped reads and periodic work into focused modules.

- Quote lists batch deposit and pending-payment reads after scoped pagination, keeping detail
  payment selection, tenant/mode isolation, filters and cursor semantics.
- RPC review and reorg replay queues use concurrent partial expression indexes keyed by chain
  and recovery epoch; the superseded review index is removed. Normal Deploy migration retries
  verify and rebuild interrupted invalid queue indexes without database shell access; concurrent
  index work runs after the atomic payment-settings cutover transaction.
- Global request overload returns the shared JSON `503 unavailable` error with `Retry-After: 1`,
  request identifiers and tenant cache protection.
- OpenAPI includes shared merchant `403` and merchant/admin `503` errors, documents required
  `429` and optional `503` retry delays, and describes tenant response cache protection.

### Fixed

- A failed RPC metrics refresh retains the previous snapshot and allows recovery to continue.

- RPC acceptance and readmission now retry only transient failures within explicit probe attempt
  and deadline bounds, honoring throttling delays. Capability checks share one finalized snapshot
  so redundant tagged reads cannot spuriously reject a load-balanced endpoint's regressing head.
  Persisted head floors, chain/genesis identity and contract validation remain mandatory.
- `topup rpc check` reserves stdout for JSON and reports sanitized member/probe failure reasons
  on stderr, which the Deploy preflight now surfaces. A capability probes require an unsplit
  address-less 2 000-block log window; B probes verify recent addressed logs.
- Staging has keyless Sentio A backups on both chains and ethPandaOps B on Sepolia, with
  endpoint/operator evidence, distinct company domains and shared quota budgets. Base Sepolia B
  stays singleton after rejecting Coinbase's pruned genesis and removing Pocket's unverifiable
  Supplier independence; the Phala Cloud template routes are unchanged.
- Member probes reject same-height snapshot/anchor/read hash conflicts and persistently freeze
  the chain when finalized validation detects a conflict, including early snapshot rejection.
  Owner recovery uses fresh full-probe deadlines for each member and an independent full
  operation deadline for anchor agreement, allowing healthy low-rate providers to complete
  route verification.

### Reference product

- Replace the HTTP development server with pinned Starlette and Granian, bounded connections
  and workers, streamed body limits, request deadlines, uniform application transport errors,
  and graceful shutdown. Bound worker-accepted connections to 32 with a five-second total
  header-read deadline after acceptance; excess connections wait in the OS listen backlog
  configured at 128 (Granian's minimum), rather than entering the worker. Outbound SDK calls share a 25-second operation deadline without automatic
  retries; a single supervised worker has a 35-second shutdown limit within the container's
  45-second grace period. The demo forwards TanStack Query cancellation to deadline-bound fetches
  and uses a native network select to avoid dynamic inline scrollbar styles.

### Security

- Tenant and credential HTTP responses, including public payer views, idempotent replays,
  authentication errors and restore rejections, send `Cache-Control: no-store`.
- **Breaking:** live reference products now require pre-verified pinned webhook keys; unpinned
  attestation key fetches remain available only in test mode.
- Price-provider responses are bounded while streaming, and API ingress and service containers
  have bounded resource and privilege exposure.
- Database sessions use role-specific time budgets; service shutdown bounds task draining,
  advisory-lock cleanup, and pool closure, including read-only restore instances.

### JS SDK (`@phala/pay`)

#### Changed

- **Breaking:** React components require an explicit `@phala/pay/styles.css` import. Removed
  `appearance.variables`; set the `--pp-*` custom properties in your stylesheet. Components no
  longer inject inline styles, allowing `style-src 'self'` in integrations. The demo permits
  only its own CSS and the exact hash of Radix's fixed scrollbar stylesheet.
- Public reads accept a composable `AbortSignal` and a request deadline (10 seconds by default).
  **Breaking:** Node.js 20.3 or later is required for the standard `AbortSignal.any` API.
  Sessions and React components abort active reads on destruction or unmount.

#### Fixed

- Checkout calls `onSuccess` after a local expiry followed by credit, once per quote and
  notification type. DepositAddress uses native keyboard-accessible network/token radio groups.

### Python SDK (`phala-pay`)

#### Changed

- Regenerate the client with shared forbidden and unavailable error responses.

## [0.7.0] - 2026-10-02

### Changed

- **Breaking:** RPC configuration now requires explicit `chain.rpc_groups: { a: ..., b: ... }` and the
  `rpc_groups`, `rpc_companies` and `rpc_budgets` registries. The old provider list/flat registry
  is rejected, including a third id that 0.6.0 silently ignored. Reviewed provider companies
  must be disjoint between A and B; repeated URL templates with different sealed credentials
  are allowed within a group.
- RPC groups select in-process with bounded failover or weighted round robin, shared account/key
  admission, refused redirects and no cache. Every real member send retains the existing usage
  counter. Fixed numeric log windows commit evidence, review coverage and progress atomically.
- **Breaking:** migrate the database before starting 0.7.0: persisted hash watermarks, configuration acceptance,
  historical review coverage and audited recovery are required. Legacy height-only cursors need
  an A/B-agreed hash anchor. Rollback requires the stopped-service recovery procedure in
  [the RPC runbook](deploy/RPC.md); configuration rollback never lowers a watermark.
- RPC company aliases additionally use pinned PSL registrable-domain evidence; accepted A/B
  role/group ids cannot be renamed or swapped. Receipt/head/nonce evidence is member-pinned,
  and typed decoding participates in failover. Dense-window deadlines account for real
  verification work, recursive log splits, factory checks and shared quotas; pinned sends
  retain the operation deadline. Same-height latest/safe reorgs replay through the production
  poll, recording deposits below prior confirmation progress without skipping unread ranges.
  Recovery probes isolate member heads and validate existing deposit and flush ledgers.
  Singleton historical replay and nonfinal reorg replay
  retain durable progress; authorized numeric-watermark recovery isolates old branch evidence
  in its audit epoch.

## [0.6.0] - 2026-10-02

### Added

- Per-account payment settings, `GET` and `POST /v1/payment_settings` (docs/integration.md §1.9,
  docs/design/payment-settings.md): per mode, the chains and assets the account accepts, a stricter
  `confirmations` per chain, and its terms per asset (quote window, spread, two-sided tolerance,
  minimum credit, deposit bounds, refund floor) within the operator's bounds, plus one customer's
  quote creations per minute. `chains`, when sent, replaces the list; writes are last-write-wins.
  `available` lists the operator's catalog of the mode with its defaults, bounds, and each chain's
  status. Each change has a new `revision` and is announced as `payment_settings.updated`, an
  account event delivered to every endpoint. Reading needs `account.read`; writing needs
  `account.write`, which a restricted key never holds.
- `rejected` deposits carry `rejection_reason: "asset_not_accepted"` for a routed token the payment
  settings the deposit is bound to do not accept; it is refundable like any rejected deposit.
- Error codes `asset_not_accepted` (a quote or deposit address of an asset the account does not
  accept) and `payment_settings_unconfirmed` (after a service restore, until the merchant
  reconfirms its settings).
- A quote carries `terms`, the terms it was issued with, which it keeps whatever the settings say
  later. `GET /v1/config` adds `quote_creations_per_customer_per_minute`, and each asset
  `min_deposit_atomic` and `quote_amount_decimals`.
- Admin: `GET /v1/admin/accounts/{account}`, with each mode's payment settings and the `legacy`
  revision the 0.6.0 cutover bound its earlier deposits and quotes to, and
  `POST /v1/admin/recording/resume`, which lifts the 0.6.0 cutover's recording hold. The admin
  deposit view names the deposit's `settings_revision` or `settings_hold`.

### Changed

- **Breaking:** an account accepts nothing until it configures its payment settings. A treasury no
  longer enables a chain by itself, and a routed asset is no longer accepted by default: quotes and
  deposit addresses answer `400 asset_not_accepted`, `GET /v1/config` lists no asset, and a
  payment to an existing address is `rejected(asset_not_accepted)` until the merchant lists what it
  takes. `GET /v1/config` is the account's effective payment config: the accepted assets on chains
  with a treasury, with the account's terms.
- **Breaking:** a deposit is governed by the payment settings current when it is recorded, or, for
  a valid payment of a quote, by the quote's terms; a change applies to deposits recorded after it.
  A deposit waits for the stricter of its bound confirmation and the chain's current floor; a
  stricter confirmation no longer applies to deposits already recorded. A payment the receipt
  corrects to the quote's asset waits for the quote's confirmation too.
- A chain's confirmation floor is that of its current route versions: a new version may raise it,
  and an earlier version keeps its own value only for the terms of what it governed. A quote's
  `terms` are always the stored ones, `confirmations` included; a deposit's refund floor, when no
  accepted terms govern it, is the default of the route version it was recorded on. An unloaded
  bound version fails closed rather than using the current default.
- **Breaking:** route files replace `quote:` and `limits:` with a `merchant:` section of each
  term's operator default and bounds (`quote_ttl_seconds`, `quote_spread_bps`,
  `quote_tolerance_bps`, `min_amount`, `min_deposit_atomic`, `max_deposit_atomic`,
  `min_refund_atomic`), with code ceilings; quote amount decimals become
  `asset.quote_amount_decimals`; `quote.max_creations_per_minute` is removed (now per account and
  mode, default 10, at most 60). Every environment's route files are converted.
- **Breaking:** after a restore from backup, every account's payment settings are `held` until the
  merchant sends its complete configuration with `POST /v1/payment_settings` (`chains` required,
  and nothing of the restored settings carried over); deposits recorded meanwhile wait, and the
  reconfirmation binds them. No imported delivery lifts the hold. A delivered outcome stands once
  the chain shows the transfer it names (account, transaction, recipient, token, sender, and
  amount; otherwise the deposit is held for reconciliation): a rebuilt deposit with an imported
  `deposit.rejected` stays rejected, and a delivered credit is never rejected or bounded. A
  sanctions hit on a delivered credit keeps the credit, raises `TopupDeliveredCreditSanctioned`,
  blocks refunds (including pending refunds from being marked paid or completing verification),
  and keeps its forwarder out of `GET /v1/forwarders?sweepable`. Delivered rejection identity
  contradictions also appear in `GET /v1/admin/restore` for reconciliation.
- **Breaking (operators):** the upgrade to this release is a cutover (docs/architecture.md §14):
  `topup migrate --config FILE` binds every existing deposit and quote to the 0.5.0 model in one
  transaction with the schema change, serialized through commit by an advisory lock, after loading
  the configuration (the compose's `migrate` service mounts it), `topup run` refuses to start before
  it, and recording stays held until the accounts are configured and
  `POST /v1/admin/recording/resume`.

### Removed

- **Breaking:** `confirmation_policies` (the `GET /v1/account` field) and `POST /v1/account`: a
  chain's stricter confirmation is part of the payment settings.

### Python SDK (`phala-pay`)

#### Added

- `pay.payment_settings.retrieve()` and `.update(chains=, quote_creations_per_customer_per_minute=)`
  (`TopupClient.get_payment_settings`, `update_payment_settings`), and the generated
  `PaymentSettingsObject`, `UpdatePaymentSettingsRequest`, `QuoteTerms`, and catalog models. The
  account export writes `payment_settings.json`. `PaymentSettingsStatus` and `RejectionReason`
  name the documented values.

#### Removed

- **Breaking:** `pay.account.update(confirmation_policies=)` and `TopupClient.update_account`,
  the generated `ConfirmationPolicy` and `UpdateAccountObjectRequest` models, and
  `AccountObject.confirmation_policies`.

## [0.5.0] - 2026-10-01

### Added

- The customer's view of a deposit address (`GET /v1/deposit_addresses/{id}?client_secret=…`,
  `ClientDepositAddress`) carries `typical_credit_seconds` on each network: the typical time from
  paying to the credit at the account's confirmation for that chain, as `GET /v1/config` and the
  payer's view of a quote report it, so the page no longer assumes Ethereum's 30 seconds (Base's
  depth 3 is about 7 seconds, a `safe` policy about 5 minutes, a `finalized` policy about 15).
  It is required: a chain's routes share one confirmation floor, so every network has one value.

### Changed

- **Breaking:** the service and both SDKs share one version from this release, released together
  by one `v<version>` tag: `@phala/pay` and `phala-pay` go from 0.4.0 to 0.5.0. Use the SDK
  version equal to your operator's service version (docs/integration.md §5.9); the SDKs' earlier
  releases stay in their frozen changelogs in `sdk/js` and `sdk/python`.
- OP-stack chains (OP Mainnet, Base, Base Sepolia, OP Sepolia) credit at a depth on the sequencer's
  unsafe head, as Ethereum does, by owner decision (design D1): the family default is 3 blocks,
  about 7 seconds after paying (`GET /v1/config` reports `confirmations: "3"` and
  `typical_credit_seconds: 7`), instead of `safe`, about 5 minutes. This is a product-risk
  choice: Base reports a single reorged L2 block ever, and none after batching to Ethereum. As on
  Ethereum, the per-account `max_unfinalized_credit` cap bounds credit that is not final, and the
  finality watch sends `deposit.reversed` when a reorganization proves the payment replaced (its
  nonce spent by another transaction, or another transfer at its receipt position at finality). A
  payment removed with its nonce unspent is not reversed: it stays credited and not final, holding
  its share of the cap, and raises `TopupDepositPendingAfterReorg` after an hour. Staging's Base
  Sepolia routes credit at depth 3.
- Every route of a chain must resolve to the same `chain.confirmations`, defaults included: a
  route set whose routes of one chain disagree is refused at load and by `topup config check`.
  Before, the first loaded route's value silently governed the scanner and the confirm step while
  the API could report another route's.
- A route's `chain.confirmations` and an account's `confirmation_policies` accept a depth on an
  OP-stack chain; `safe` and `finalized` remain as stricter values. A policy may be any depth
  deeper than the route's, `safe` (OP-stack only), or `finalized`: from weaker to stricter, a depth,
  `safe`, `finalized`. A value the chain's family does not accept, such as `safe` on Ethereum, is
  `400` with its own message.
- The head loop polls a chain whose route credits at a depth once per block of its family: every
  2 s on an OP-stack chain, 12 s on Ethereum (`--head-poll-interval-s` still overrides it). An
  OP-stack chain crediting at a depth takes about six times the head polls and per-block log
  requests on provider A of one crediting at `safe` (deploy/README.md, "Measuring RPC usage").
- **Breaking:** `deploy.sh` generates the admin key with the Python SDK of its own release, which
  `scripts/version.sh` pins with the other version files, instead of `phala-pay==0.3.0`. A
  pre-release publishes no SDK, so its `deploy.sh` needs `TOPUP_ADMIN_PUBLIC_KEY`.

### Removed

- **Breaking:** Every backward-compatibility path for an earlier release, in the service, the SDKs,
  the demo, and the documentation. An SDK works only with the service release of its own version
  (integration guide §5.9, "Compatibility"); no other pairing is supported.

### JS SDK (`@phala/pay`)

#### Added

- `ClientDepositAddress.networks` (`parseClientDepositAddress`, `retrieveDepositAddress`): each
  network's `chain_id`, `address`, and `typical_credit_seconds`, the typical credit time at the
  account's confirmation on that chain. `ClientDepositAddressNetwork` is exported.

#### Removed

- **Breaking:** Support for a service of another version: `parseClientDepositAddress` requires each
  network's `typical_credit_seconds`, so it refuses a v0.3.5 service's view of a deposit address.

#### Fixed

- `<DepositAddress>` told the payer "usually in about 30 seconds" on every network. With
  `clientSecret` and `apiBase` it now states each network's typical credit time from the address's
  public view ("usually in about 30 seconds on Sepolia and about 7 seconds on Base Sepolia"; 15
  minutes under a `finalized` policy). Before the view is read it names none: "credited at the
  market rate once it is confirmed on its network".

### Python SDK (`phala-pay`)

#### Added

- `ClientDepositAddressNetwork.typical_credit_seconds` (`topup_client`): the typical credit time at
  the account's confirmation on the network's chain.

#### Removed

- **Breaking:** Support for a service of another version: `ClientDepositAddressNetwork` requires
  `typical_credit_seconds`, so it refuses a v0.3.5 service's view of a deposit address.

## [0.3.5] - 2026-10-01

### Added

- Staging adds USDT on both chains: `phala-cloud-sepolia-usdt-usd` and
  `phala-cloud-base-sepolia-usdt-usd`, for Aave's testnet USDT (Sepolia
  `0xaA8E23Fb1079EA71e0a56F48a2aA51851D8433D0`, Base Sepolia
  `0x0a215D8ba66387DCA84B284D18c3B4ec3de6E54a`, 6 decimals; Tether publishes no testnet USDT, and
  Aave's faucet contracts mint it to anyone, which the demo's mint button does from the visitor's
  wallet), valued at one dollar (pricing mode `stablecoin`, guarded by Coin Metrics' `usdt`
  reference rate) with no quote spread, as USDC is. `GET /v1/config` lists it beside PHA and USDC,
  and a deposit address takes all three tokens.
- `examples/phala-cloud-usdt.yaml`, a mainnet route template for Tether's USDT on Ethereum
  (`0xdAC17F958D2ee523a2206206994597C13D831ec7`), and the runbook
  `deploy/runbooks/usdt-issuer-controls.md` for Tether's fee switch and blacklist: a blacklisted
  forwarder still receives and is credited but cannot be flushed, a blacklisted treasury still
  receives flushes, and a nonzero fee makes every sweep deliver less than it credited.

### Changed

- Compliance is each operator's responsibility: Phala Pay is software, and beyond the service's
  direct sanctions screening, KYC, KYT, and the Travel Rule are for each operator and its merchants
  to handle. The legal review that was to gate live mode for third-party merchants on Phala's
  instance is removed from the design (D12, former §17), the architecture, and the plan: Phala's
  instance serves only Phala Cloud.

## [0.3.4] - 2026-10-01

### Added

- The payer's view of a quote (`GET /v1/quotes/{id}?client_secret=…`, `ClientQuote`) carries
  `amount_credited`: while `payment_status` is `credited`, what the payment credited in cents (the
  deposit's `amount`), which differs from the quoted `amount` for a payment valued at spot (another
  amount, or paid late); otherwise `null`. It also carries `typical_credit_seconds`, the typical
  time from paying to the credit at the account's confirmation for the quote's chain, as
  `GET /v1/config` reports it, so the page no longer assumes Ethereum's 30 seconds.

## [0.3.3] - 2026-10-01

### Fixed

- A provision completes on Phala Cloud. v0.3.1 and v0.3.2 waited for a new CVM to boot by its
  `instance_id` in `cvms get`, which Phala Cloud reports as `null` in practice, so the one-command
  deploy's quick start timed out after 15 minutes with nothing printed, though the CVM was healthy,
  and Deploy's provision timed out the same way. `deploy/phala-cvm.sh wait --unsealed` now waits
  only until the CVM is settled with the new compose, in any status; that the CVM booted the compose
  is the attestation's to show, and the instance id comes from its event log's `instance-id` event
  (`deploy/phala-cvm.sh instance-id`), as Deploy's DNS records already did. The quick start waits
  for no instance id, as it is served at its gateway domain; a custom domain waits for the
  attestation of its gateway's compose and reads the TXT record's instance id from it.
- The one-command deploy binds a custom domain's gateway upgrade to the compose it rendered, as
  Deploy does: the attested app-compose must carry that compose and the kit's pre-launch script,
  and both the compose hash the API reports and the event log's must be that app-compose's hash,
  so another update's compose fails instead of being accepted as "a new hash". The binding is
  `deploy/attested-compose.sh`, which `deploy/verify-attestation.sh` now uses too; it also requires
  the event log to name that hash exactly once.
- The one-command deploy prints the CVM id, the URL, and how to finish or remove the CVM on every
  exit once the CVM exists, Ctrl-C included, including a step that fails or times out later.
- The one-command deploy refuses an instance name the Phala Cloud workspace already has, before
  writing anything (an admin seed included), with how to find, finish, or remove that CVM: its
  recorded `cvm-id` is a file in the directory it ran from or the chosen environment directory,
  which a run from elsewhere cannot see. It fails closed: a CVM list it cannot read as one complete
  page of CVMs (page 1 of 1, or of 0 for no match; every match on it, its total the items' count;
  each item's name and app id) is refused, never read as "no such name".
- The one-command deploy writes the sealed env file on tmpfs (`$XDG_RUNTIME_DIR`) where the session
  has one, mode 0600, and shreds it (where `shred` exists) and removes it on every exit.
- The one-command deploy generates an admin key with the Python SDK pinned to `phala-pay==0.3.0`,
  the version this release documents, as does the guide's `uvx` command; its messages name the
  release's locked CLI (`kit/deploy/phala`) and link the guide at the release's tag.

## [0.3.2] - 2026-10-01

### Added

- A one-command deploy, `curl -fsSL https://pay.phala.com/deploy.sh | bash`
  (docs/self-hosting.md, "One-command deploy"). Each release publishes `deploy/deploy.sh` as its
  attested asset `deploy.sh`, set to deploy that release and listed in `SHA256SUMS`, which
  `deploy/verify-release.sh` verifies; pay.phala.com redirects `/deploy.sh` to the latest
  release's asset and `/deploy/v<version>.sh` to that release's. The command is an HTTPS bootstrap,
  trusting pay.phala.com and Cloudflare as well as GitHub; the guide's high-assurance path verifies
  the script's attestation first. From the owner's machine it verifies the release (with the
  GitHub CLI 2.101 or later as Deploy does, otherwise against `SHA256SUMS` only, which it says
  proves no provenance; `--strict` or `PHALA_PAY_REQUIRE_ATTESTATION=1` requires the GitHub CLI),
  asks for the settings and secrets or reads them with `--non-interactive` from the environment,
  and provisions either the Phala Cloud template variant
  (a testnet quick start at the gateway domain) or the service variant on a custom domain, with
  the kit's render, preflight, route-mode check, locked CLI, and pre-launch script. It seals the
  secrets at provision from a mode 0600 file in a temporary directory it removes, prints none, and
  writes a generated admin seed only to the file the owner names. The Phala Cloud CLI runs in an
  empty directory, so a `phala.toml` in the caller's directory cannot turn the new CVM into an
  update of another; the new CVM's id is recorded (`cvm-id`), and a rerun creates no second CVM.
  It prints the CVM id, the URL,
  a custom domain's DNS records, and the acceptance steps: a provision proves nothing about the
  instance's health.
- `deploy/preflight.sh --template` checks a Phala Cloud template compose and its env file, with the
  deploy form's values.
- Preflight refuses an env file value with a `#`, a quote, or surrounding whitespace: the Phala
  Cloud CLI reads the file as dotenv does and would seal another value (`alpha#bravo` as `alpha`).
- SDK releases are never marked Latest, and stable service releases always are, so
  `releases/latest` (and `https://pay.phala.com/deploy.sh`) is the service's; the Release workflow
  checks that the URL serves the new release's `deploy.sh`.

### Fixed

- `deploy/verify-attestation.sh` accepts a CVM whose `allowed_envs` leaves out a sealed name, such
  as the optional `SENTRY_DSN`. The Phala Cloud CLI, and the template's deploy form, put in
  `allowed_envs` only the names of the env they send, so a template CVM deployed without a Sentry
  DSN failed verification, which required exactly the compose's sealed names. `allowed_envs` must
  now name only sealed names of the compose (`compose-policy.jq`, `allowed_envs_violations`): any
  other name, the template's `DSTACK_APP_DOMAIN` included, is still refused. A name left out is
  unset. Preflight applies the same rule to the env file, and still refuses a required secret that
  is empty or missing.
- The postgres-walg entrypoint refuses S3 storage unless both `AWS_ACCESS_KEY_ID` and
  `AWS_SECRET_ACCESS_KEY` are set, on every start of PostgreSQL and the backup job. Only an empty
  data directory listed the prefix, and `/healthz` reads only PostgreSQL, so a restarted CVM whose
  storage credentials were unset served without archiving and passed the acceptance upgrade.

## [0.3.1] - 2026-10-01

### Fixed

- Deploy declares its one secret, `PHALA_CLOUD_API_KEY` (optional), so that an operator's
  repository in another organisation can pass it from a repository secret: GitHub supports
  `secrets: inherit` only within an organisation or enterprise, and without it a called workflow's
  Environment secret resolves empty (actions/runner#4453). v0.3.0 read only the Environment
  secret, so every caller passing no secrets failed with an empty key. A caller in Phala-Network's
  organisation passes `secrets: inherit` and keeps the key as the Environment's secret. An empty
  key now fails with the setup each caller needs (docs/self-hosting.md, step 5, with the trade-off
  of a repository secret).
- Deploy runs when called at a release's annotated tag, not only pinned to its commit. A workflow
  called at an annotated tag runs with `job.workflow_sha` the tag object's SHA, so v0.3.0's Deploy,
  called at `v0.3.0`, refused its own release ("Deploy runs at e42120e…, not v0.3.0's commit
  659bd26…"). `deploy/verify-release.sh VERSION DIR CALLED_AT` peels the tag to its commit and
  accepts either SHA. Pinning the commit SHA remains the recommendation.
- Deploy's provision completes on the unsealed CVM it creates. Without the storage credentials
  PostgreSQL refuses to start, so app-compose fails by design and Phala Cloud shows the CVM as
  `error`; provision waited for `running` and timed out after 15 minutes, before the DNS records and
  the sealing step. A provision now only creates the CVM: it waits until the CVM is settled
  (`in_progress` false) with the new compose and has booted (an instance id), in any status
  (`deploy/phala-cvm.sh wait --unsealed`), and redeploys the gateway's compose without the CLI's
  `--wait`. It proves nothing about the CVM's health: the upgrade after the sealing is the acceptance
  step, and still requires `running`, `/healthz`, the attestation, and the certificate evidence.
- An upgrade retries the certificate evidence every 30 seconds for at most 10 minutes instead of
  failing at once: right after a DNS change the domain can still reach the previous instance, or the
  new one can still be obtaining its certificate. `deploy/verify-ingress-evidence.sh` bounds its TLS
  handshake to 30 seconds.
- Deploy names a new CVM after its run (`phala-pay-<environment>-<run id>`,
  `phala-pay-staging-product-<run id>`): Phala Cloud refuses a duplicate name (`ERR-01-004`), so a
  provision beside a stopped CVM kept for rollback, as in a reset, failed. A CVM is identified by
  its id variable, never by its name.

## [0.3.0] - 2026-10-01

### Added

- Versioned releases. A `v<version>` tag of a `main` commit runs CI, then publishes the images to
  GHCR, built on GitHub-hosted runners with pinned Buildx and BuildKit, each with a GitHub build
  provenance attestation (`phala-pay` and the reference product are reproducible; `postgres-walg`
  has provenance only), and a GitHub release whose assets are `images.json`, the deploy kit
  `phala-pay-deploy-v<version>.tar.gz` (`git archive` of `LICENSE`, `deploy/`, and `docs/`), the
  Phala Cloud template's compose `phala-cloud-template.yml`, and `SHA256SUMS`, each attested.
  `deploy/verify-release.sh` verifies a release: its commit in `main`'s history, the checksums,
  and every asset's and image's provenance for that commit.
- Self-hosting without a fork: an operator's repository holds only its environment directory and
  a workflow that calls Deploy at a release (`docs/self-hosting.md`); Deploy runs the release's
  verify-release.sh and requires its own commit to be the release's. The kit's `deploy/phala`
  runs the Phala Cloud CLI with its dependencies locked (`deploy/tools`).
- The environment's `compose.yaml` may set only its documented settings (WAL-G's location,
  dstack-ingress's `DOMAIN`, the RPC key names): `render.sh` refuses any other change, and every
  rendered image must be the release's or one the kit pins.
- Deploy sends the kit's reviewed pre-launch script (`deploy/phala-cloud-pre-launch.sh`, Phala
  Cloud's v0.0.20) on provision and upgrade, and `verify-attestation.sh` requires exactly it.
- The Phala Cloud template variant (`deploy/render.sh --template`): Phala's staging routes on a
  one-click testnet instance served at the app's gateway domain. Exactly the deploy form's values
  come from the CVM's env and are unattested: the admin public key and the origin's host, which
  `topup run` reads with `--admin-public-key-env` and `--public-origin-host-env` when the
  configuration leaves them out, and the backup location. A template instance has no restore-check
  path.
- postgres-walg starts PostgreSQL or a backup only with WAL-G's file backend or all three S3
  settings well formed: `WALG_S3_PREFIX` a valid bucket, `AWS_ENDPOINT` an `https` origin with a
  valid host and port, and `AWS_REGION`.
- Deposits carry `receipt_log_index` and `revision`, the position and revision their `id` is
  derived from, and `block_hash` and `block_time` (Unix seconds), in the object and every
  `deposit.*` snapshot.
- Admin: `POST /v1/admin/restore/treasuries/apply` applies again, while frozen after a restore, a
  treasury change that applied after the restore point, from the merchant's delivery of its
  `treasury.updated`: only a delivery the service signed, of the restored pending change becoming
  `active`, whose time-lock ended, and screened again when screening answers (a treasury a
  sanctions list names now is refused). It applies at the event's `created`, audited in the same
  transaction, and its events are not sent again. `POST /v1/admin/restore/treasuries/verify`
  reports such a change as `application_lost`, and the treasury it replaced, received `replaced`,
  as `replacement_lost` when that change is sent in the same request as `active` (both were
  `differs`); both are `matches` once the change is restored. A change on a chain without a current
  route stays pending, as the time-lock leaves it.
- Admin: each result of `POST /v1/admin/restore/events` carries `reversed_deposit` for a
  `deposit.reversed`: `restored`, `recorded`, `address_unknown`, or `rescanned` (the rescan recorded
  its position first; also a finding status of `GET /v1/admin/restore`).
- Deposits carry `replaces` and `replaced_by` (`dep_…` or `null`), in the object and every
  `deposit.*` snapshot: a deposit recorded for the transfer that took a reversed deposit's receipt
  position after a reorganization names that deposit, and the reversed one names it (see Fixed).
  Both are `null` when the other deposit is in another account or mode.
- Webhook delivery honors a receiver's `Retry-After` on `429` and `503`, in seconds or as an HTTP
  date: the retry waits at least that long, at most an hour.
- Admin: `POST /v1/admin/deposits/{id}/nudge` answers `400 deposit_unexpected_state` for a deposit
  the pump does not process (anything but `detected` or `confirmed`); it was a silent no-op.
- Admin: `POST /v1/admin/restore/quotes` re-issues a quote given out after the restore point from
  the merchant's record of it (the address must be the one its `qt_` id derives over the current
  treasury), backfilled from the restored cursor so a payment made to it is found. Its terms are
  the merchant's record, kept but never applied: a payment to it is credited at spot unless an
  imported, signed `deposit.credited` carries its credit, and its `expires_at` is the restore's
  detection at the latest. A `client_secret` the service issued for the quote is kept, so the
  payer's page reads it again; `POST /v1/admin/restore/deposit_addresses` takes one too.
- Integration guide §2.3, obligation 6: keep each webhook delivery as your receiver got it, once
  per `webhook-id`, in the transaction that applies it: the raw body bytes and the `webhook-id`,
  `webhook-timestamp`, and `webhook-signature` headers. After a service restore only a delivery
  the service signed is imported (§5.12), so a parsed or re-serialized event cannot prove a credit;
  keep every quote and deposit address response whole too, its `client_secret` stored like a
  credential.
- The reference product (`deploy/product`) keeps a webhook inbox (each verified delivery as
  received, with its processing state, committed with its ledger effect; a redelivery with another
  body keeps the first and is logged) and each quote and deposit address response it gets, client
  secret included, in its ledger, now mode 0600.
  `python -m reference_product export-restore-records` (from the ledger, read-only) or
  `fetch-restore-records` (from its account API, `GET /accounts/restore-records`, signed with the
  driver key) prints them as the bodies of `POST /v1/admin/restore/treasuries/verify`,
  `/treasuries/apply`, `/deposit_addresses`, `/quotes`, and `/events`; `--since` keeps what was
  created or recorded from five minutes before the restore point on. The controlled restore drill runs the product's receiver and uses
  only what it exports, not events the drill made up; it now also restores a treasury change lost
  with the restore, an unvalued reversed deposit, and a reorganized deposit's revisions.
- Admin: `GET /v1/admin/attestation?account=&livemode=&nonce=` returns `GET /v1/attestation` of any
  account and mode, so the operator verifies a restored instance, where merchant keys are refused.
- Admin: `POST /v1/admin/restore/unfreeze` requires `quotes_reissued`.
- Admin: `POST /v1/admin/restore/delivered_credits/discard` releases a deposit held because its
  transfer contradicts the delivered event imported for it (a `contradicted` finding of
  `GET /v1/admin/restore`); the deposit is then valued from the chain.
- Deposits carry `final_at` (Unix seconds; `null` until `final`), when the finality watch found
  the deposit's block final, in the object and every `deposit.*` snapshot.
- A path or method the API does not serve answers `404 resource_missing` with the error object
  (it had an empty body). The error object's `doc_url` is optional in the OpenAPI schema, as in
  Stripe's; every error of the service still carries it.

- Staging's route `phala-cloud-sepolia-pha-usd` is version 3 on the deterministic factory
  `0x45466D37587E6E46DC35eB96b74ba3D3b1E5b747` (implementation
  `0x49F2F1F1a25269Ea0C6FF2AB1C7B09dCBE9c5bA9`), with `confirmations: 2`.
- Staging adds a second test-mode route, `phala-cloud-sepolia-usdc-usd`: Circle's testnet USDC on
  Sepolia (`0x1c7D4B196Cb0C7B01d743Fbc6116a902379C7238`, 6 decimals; <https://faucet.circle.com>),
  valued at one dollar (pricing mode `stablecoin`) with no quote spread, so a $10 quote asks 10 USDC.
  `GET /v1/config` lists it beside PHA, and a deposit address takes both tokens.
- Staging adds Base Sepolia (84532), with the same two test-mode routes:
  `phala-cloud-base-sepolia-pha-usd` (test PHA `0x1a6F260377e42ead1418C7C1afDFD5DE371A9284`, 18
  decimals, public `mint`) and `phala-cloud-base-sepolia-usdc-usd` (Circle's testnet USDC
  `0x036CbD53842c5426634e7929541eC2318f3dCF7e`, 6 decimals, at one dollar with no quote spread), on
  the same factory and implementation. Deposits there are credited at the chain's `safe` head
  (`GET /v1/config` reports `confirmations: "safe"`), typically about 5 minutes after inclusion.

- Launch hardening (docs/design/multi-tenant.md, "launch hardening" amendment):
  - Restricted keys: `POST /v1/api_keys {"type": "restricted", "permissions": [...]}` issues a
    `ppay_rk_{test,live}_` key holding only those permissions (a `write` includes its `read`);
    `api_key` objects gain `permissions`. Restricted keys can no longer be granted `account.write`
    or `endpoints.write`: keys, treasuries, webhook endpoints, webhook keys, and account settings
    need a secret key.
  - `POST /v1/account/webhook_keys/roll`: in live mode `expires_in` is 172800 (48 hours) to 604800;
    `0` is refused there. The default is 172800 (was `0`). The roll's `account.updated` is signed
    by the retiring key too, whenever it is delivered.
  - Treasuries gain `crediting_paused` and `crediting_paused_by`; `POST /v1/treasuries/{id}/pause`
    and `/resume` (secret key), and the admin `POST
    /v1/admin/accounts/{account}/treasuries/{treasury}/pause|resume {reason}`, hold deposits to
    every forwarder over a treasury `pending` without `deposit.credited` until resumed; each change
    is `treasury.updated`.

- Ledger correctness (docs/design/multi-tenant.md, "ledger correctness" amendment):
  - Deposits carry `amount_refunded` (the cents of `amount` succeeded refunds take back, pro rata
    to the refunded tokens, rounded down, cumulative) and `amount_reversed` (`amount` once
    `reversed`), in every `deposit.*` snapshot. Balance rule: a deposit nets to
    `amount - amount_refunded - amount_reversed` while `credited` or `reversed`, 0 otherwise;
    merge snapshots per deposit (the later status and the larger amounts win) whatever the order.
  - A refund with a transaction attached (`mark_paid`) can no longer be canceled
    (`400 refund_unexpected_state`); it is `failed` with the new `failure_reason`s
    `transaction_dropped` (its nonce consumed by another transaction at finality) or
    `transaction_not_found` (never seen within 24 hours), after which a new refund can be
    requested. A deposit's reversal cancels only its refunds without a transaction.
  - `mark_paid` takes `receipt_log_index`, the paying log's position in the transaction's receipt,
    and the refund reports it, replacing the block-wide `log_index`.
  - Per account and mode, the credit of deposits credited but not final is capped
    (`max_unfinalized_credit`, 100 000 cents by default, set by the operator with
    `POST /v1/admin/accounts/{account}`); a deposit past it stays `pending` and is credited once
    final.

- API conformance with Stripe (docs/design/multi-tenant.md, "API conformance" amendment):
  - Business-state failures are `400` (`deposit_not_final`, `deposit_not_refundable`,
    `quote_unexpected_state`, `quote_payment_received`, `quote_window_closed`, `paused`,
    `chain_frozen`, `treasury_not_set`, `treasury_change_pending`, `treasury_unchanged`,
    `treasury_unexpected_state`, `exposure_cap_exceeded`, `deposit_address_cap_exceeded`,
    `webhook_endpoint_cap_exceeded`, `webhook_endpoint_disabled`, `deposit_address_retired`,
    `refund_unexpected_state`, `transfer_already_used`, `api_key_inactive`, `last_api_key`); `409`
    is only `idempotency_key_in_use`. The unused generic `conflict` code is gone. The admin API's
    `signature_replayed` is `401`.
  - A customer's quote-creation and deposit address rotation limits are `429 customer_rate_limit`
    (was `rate_limit`); every `429` carries `Retry-After`.
  - Every response carries `Request-Id: req_…`, replacing `x-request-id`.
  - An `Idempotency-Key` saves the result of every request that started executing, `500`s
    included, and replays it; a request that failed validation (`parameter_*`), was rate limited,
    or met `503 unavailable` is not saved. Validation failures were saved before, `500`s were not.
  - Event `data.object` is rendered in the transaction of the change, not at the first delivery or
    read, and never changes.
  - Treasury events are `treasury.created` (every proven treasury, pending or at once active),
    `treasury.updated` (a pending treasury took effect, or was replaced), and `treasury.canceled`,
    replacing `account.treasury.pending|updated|canceled`; stored events and endpoints'
    `enabled_events` are renamed.
  - A quote's address salt is `keccak256(abi.encode(account, client_reference_id, "quote",
    quote_id))` (was tagged `"lock"`).
  - Admin paths: `POST /v1/admin/reconciliation_blocks/{block_key}/lift` and
    `GET /v1/admin/reports/daily` (were `reconciliation-blocks` and `report/daily`); a route pause
    names its path parameter `{route}`.
  - The OpenAPI document `openapi.json` is the merchant API only; the admin API is
    `openapi.admin.json` (also served at `/openapi.admin.json`). Each object's `object` is a
    single-value enum.

- API vocabulary (docs/design/multi-tenant.md §16 PR 10, and the Stripe-conventions audit): the
  merchant's customer is `client_reference_id` everywhere (`POST /v1/quotes`, quotes, deposits,
  `GET /v1/deposits?client_reference_id=`, and the admin path
  `/v1/admin/accounts/{acct}/customers/{client_reference_id}/pause|resume`).
- Deposit `status` is `pending` (recorded at the route's confirmation, being valued and
  screened, or held by a `settlement` pause), `credited`, `rejected`, or `reversed`; the new
  booleans `final` (its block is final) and `swept` (a finalized `Flushed` event after it moved its
  forwarder's balance) replace the `detected`, `confirmed`, and `swept` statuses. The status filter
  takes the new values.
- A quote's `payment` is the shared `Payment` object: `status` `seen` or `recorded` (was `final`),
  with `chain_id` and `asset`; `matches_quote` is `null` on a deposit address.
- `GET /v1/attestation`'s `quote` is `tdx_quote` (and so is `topup attest`'s output).
- `GET /v1/admin/deposits/{id}` returns the `Deposit` with an `admin` object (`state`, route,
  `transitions`, `events`); the separate admin deposit shapes are gone.
- `livemode` and `metadata` are required on every object in the OpenAPI document.
- `ForwarderFactory` bounds the gas of every call a target makes (`BALANCE_OF_GAS` 30 000 for a
  token's `balanceOf`, `FLUSH_GAS` 200 000 for a forwarder's `flush`), so a token whose
  `balanceOf` reverts, burns gas, or returns short data, or a transfer or treasury hook that burns
  gas, emits `FlushFailed` for its own target only; a `flush` whose gas cannot cover a call's
  whole bound reverts with `InsufficientGas`. The factory and implementation addresses change
  (`deploy/CONTRACTS.md`).

- Events carry `request: {id, idempotency_key}` (the request that caused them; `null` for the
  service's workers), and every `*.updated` event `data.previous_attributes`. New events
  `refund.created`, `refund.updated` (marked paid, canceled, succeeded, failed, metadata), and
  `quote.canceled`.
- Delivery health: webhook endpoints report `pending_deliveries`, `oldest_pending_at`, and
  `last_attempt {at, status_code}`; `GET /v1/events` takes `delivery_success` and `types[]`; the
  admin daily report lists `failing_webhook_endpoints` older than `failing_for_hours` (24).
- Error objects carry `doc_url`, the code's section of the API reference
  (<https://phala-network.github.io/phala-pay/>), built with Redoc from `openapi.json` and
  published from `main`.
- `GET /v1/api_keys` and `GET /v1/treasuries` take `limit`, `starting_after`, and `ending_before`;
  `GET /v1/deposits` takes `created[gt]` and `created[lt]` beside `created[gte]` and
  `created[lte]`, all compared at whole seconds.
- The OpenAPI documents have `servers`, `tags`, and an example of every object and body.
- Restore mode (docs/design/multi-tenant.md §13, architecture §14): after a restore from backup
  the service is frozen until the operator has reconciled it. Every request with an API key
  answers `503 service_restoring` with `Retry-After: 300`, reads included, and no event is
  delivered and no deposit credited meanwhile. Merchants give the operator their records since the restore point
  (integration guide §5.12). Operators: `GET /v1/admin/restore` and
  `POST /v1/admin/restore/{api_keys/revoke, treasuries/verify, webhook_endpoints/delete,
  deposit_addresses, quotes, events, delivered_credits/discard, unfreeze}`
  (`deploy/runbooks/restore.md`); `treasuries/verify`
  re-applies lost treasury cancellations and the merchant's crediting pauses and resumes. On a restore-check
  instance, writes other than these answer `503 service_restoring` (was `503 unavailable`).
- `POST /v1/account {confirmation_policies}` requires, per chain, a confirmation stricter than the
  route's floor (a depth, `safe`, or `finalized`), applied to every deposit not credited yet;
  `GET /v1/config` reports the effective `confirmations` and `typical_credit_seconds`, and the
  account lists its `confirmation_policies`. `POST /v1/account/pause|resume {scopes: ["quotes"]}`
  pauses the merchant's own quotes and deposit addresses; an operator's pause stays until the
  operator lifts it. Both announce `account.updated`.
- `GET /v1/balance` (per chain and token, unswept and final unswept amounts), `GET /v1/sweeps`
  (finalized `Flushed` events as `sw_…` objects), and `GET /v1/forwarders` (`fwd_…`, every issued
  address with its `factory`, `salt`, `treasury`, `quote` or `deposit_address`, and
  `superseded_at`; `sweepable=<token>` lists only forwarders safe to sweep, never one holding a
  sanctioned deposit or paying a sanctioned treasury).
- `GET /v1/quotes` and `GET /v1/refunds` lists.
- Deposit addresses carry `payments` (the last 24 hours, `seen` within about a block, then
  `recorded`) and each create or rotation returns a `client_secret`; with it and no API key,
  `GET /v1/deposit_addresses/{id}?client_secret=` returns the customer's `ClientDepositAddress`.
- `ClientQuote.livemode`, and `payment_status: "reversed"`.

- Treasuries through the API (docs/design/multi-tenant.md D10, §16 PR 7).
  `POST /v1/treasuries/challenge {chain_id, address}` returns an EIP-4361 `treasury_challenge`
  (`message`, `nonce`, `expires_at`; single-use, 10 minutes, or 24 hours for an address that holds
  code); `POST /v1/treasuries {chain_id,
  message, signature}` sets the chain's treasury in the key's mode when the signature is the
  address's EIP-191 signature, or a contract deployed at the address returns `0x1626ba7e` from
  EIP-1271 `isValidSignature` at `finalized` on both providers (ERC-6492 and undeployed contracts
  are refused; the address is screened for sanctions). `GET /v1/treasuries`,
  `GET /v1/treasuries/{id}`, and `POST /v1/treasuries/{id}/cancel`. A `treasury` (`trs_…`) has
  `chain_id`, `address`, `kind` (`eoa` or `contract`), `status` (`pending`, `active`, `replaced`,
  `canceled`), `effective_at`, `replaced_at`, `canceled_at`, and `cancellation_reason`
  (`requested`, or `sanctioned` when a sanctions list named it at its effective time). Current
  treasuries are screened again daily; a listed one pauses the account's `quotes` and
  `settlement`. Safe owners sign the challenge as a Safe message (EIP-712 `SafeMessage`, the
  Safe{Core} SDK's `signMessage`), or approve it with `SignMessageLib`. A chain's first treasury and
  test-mode changes apply at once; a later live change applies after 48 hours unless canceled.
  New events `account.treasury.pending`, `account.treasury.updated`, and
  `account.treasury.canceled` go to every enabled endpoint of the mode whatever its
  `enabled_events`. When a change applies, the chain's network of every deposit address moves to
  a forwarder over the new treasury; the old address stays credited and pays the old treasury.
  New errors: `treasury_proof_invalid`, `treasury_challenge_expired`, `treasury_challenge_used`,
  `treasury_not_deployed`, `treasury_sanctioned`, `treasury_change_pending`,
  `treasury_unchanged`, `treasury_unexpected_state`, and `treasury_not_set`.
- Quotes carry `treasury`, the treasury their address pays.
- Admin `POST /v1/admin/accounts/{account}/pause` and `/resume` `{scopes, reason}`: pause or resume
  scopes of a whole account in both modes, audited and announced as `account.updated`.
- Webhook endpoints managed by the merchant (docs/design/multi-tenant.md D11, §11, §16 PR 8):
  `POST /v1/webhook_endpoints {url, enabled_events, description?, metadata?}`,
  `GET /v1/webhook_endpoints` (cursor pagination), `GET|POST|DELETE /v1/webhook_endpoints/{id}`
  (`disabled: true|false` disables or re-enables), and `POST /v1/webhook_endpoints/{id}/test`
  (a `webhook_endpoint.test` event to that endpoint only). At most 16 per account and mode
  (`409 webhook_endpoint_cap_exceeded`); `url` is `https` on port 443, or in test mode also `http`
  on port 80. The object carries `livemode`, `url`, `enabled_events` (types or `["*"]`), `status`
  (`enabled`, `disabled`), `disabled_reason` (`gone`), `description`, and `metadata`.
- Events API: `GET /v1/events?type&created[gt|gte|lt|lte]` (a type, or a group such as
  `deposit.*`; cursor pagination), `GET /v1/events/{id}`, and
  `POST /v1/events/{id}/resend {webhook_endpoint}` (the same event to one enabled endpoint;
  `409 webhook_endpoint_disabled` otherwise). Events carry `actor` (`key_…`, `admin`, or
  `system`) in the API and in webhook bodies, and `pending_webhooks` in the API: the audit log.
- Account events `webhook_endpoint.created`, `webhook_endpoint.updated` (with
  `data.previous_attributes`), and `webhook_endpoint.deleted`. Account events (`account.*`,
  `api_key.*`, `webhook_endpoint.*`) reach every enabled endpoint of the mode whatever its
  `enabled_events`, and a changed or deleted endpoint receives the event about itself first, at
  its previous URL.
  Permissions `endpoints.read`, `endpoints.write`, and `events.read` are enforced.

- Deposit addresses (docs/design/multi-tenant.md "Deposit addresses"), restored per the owner's
  2026-09-21 requirement, with one address per customer for every supported token on every chain
  (the owner's 2026-09-28 decision, exchange practice). `POST /v1/deposit_addresses
  {client_reference_id}` returns the customer's active `deposit_address` (`da_…`), issuing it the
  first time and adding a network supported since; `GET /v1/deposit_addresses/{id}`,
  `GET /v1/deposit_addresses?client_reference_id&status` (cursor pagination), and
  `POST /v1/deposit_addresses/{id}/rotate`, which retires it and returns the next version, a new
  address on every chain. The object carries `livemode`, `address` (the address shared by every
  network, or `null` when a network's treasury, and so its address, differs), `version`, `salt`
  (`keccak256(abi.encode(account, livemode, client_reference_id, "deposit_address", version))`, no
  chain or asset), `status` (`active` or `retired`), `created`, `retired_at`, `metadata` (set on
  create by merging, updated by `POST /v1/deposit_addresses/{id}`, carried by rotation, and copied
  to each deposit to the address), and `networks`: per chain of the mode, `chain_id`, `address`,
  `treasury`, and `assets` (`asset`, `contract`, `decimals`, and an EIP-681 `payment_uri` without an
  amount). A transfer of any supported token to an active or retired deposit address is credited
  at spot through the quote pipeline, in about 30 seconds; an unsupported token is rejected as at
  a quote's address. Its deposit has `quote: null` and the new field `deposit_address`, and
  `GET /v1/deposits` filters by `deposit_address`. A treasury change on one chain changes only that
  chain's address; the old one stays credited and its refunds are paid from the old treasury. New
  errors: `409 deposit_address_cap_exceeded` (active addresses per account and mode, default
  100 000 live and 1 000 test), `409 deposit_address_retired`, and `429 rate_limit` past 10
  rotations per customer per hour. New addresses are refused with `409 paused` while `quotes` is
  paused, and with `409 chain_frozen` when every chain is frozen; a frozen chain gets no new
  network.
  Permissions `deposit_addresses.read` and `.write` join the authorization table.

- `POST /v1/account/webhook_keys/roll {expires_in}` (docs/design/multi-tenant.md D11, §16 PR 6):
  the next version of the mode's webhook key signs every delivery, and the current one keeps
  signing beside it for up to 7 days (`0` stops it at once), so each delivery carries one `v1a`
  entry per key. `GET /v1/account` lists the versions as `webhook_keys` (`version`, `expires_at`);
  the roll is announced as `account.updated`. Needs `account.write`.
- `livemode` on quotes, deposits, refunds, and `/v1/config`; events carry `account` (`acct_…`) and
  `livemode`.

- `GET /v1/account`; `GET|POST /v1/api_keys`, `GET|DELETE /v1/api_keys/{id}`, and
  `POST /v1/api_keys/{id}/roll {expires_in}` (the old key works for up to 7 days; `0` revokes it).
- Events `api_key.created`, `api_key.updated`, `api_key.revoked`, and `account.updated`; every
  event records its `actor` (an API key id, `admin`, or `system`).
- Stripe-style `metadata` on quotes, deposits, and refunds (docs/design/multi-tenant.md D15,
  [docs.stripe.com/api/metadata](https://docs.stripe.com/api/metadata)): up to 50 string
  key/value pairs, keys of up to 40 characters without square brackets, values of up to 500
  characters. Set it with `metadata` on `POST /v1/quotes` and `POST /v1/refunds`; update it with
  the new `POST /v1/quotes/{id}`, `POST /v1/deposits/{id}`, and `POST /v1/refunds/{id}`, which
  merge (`""` unsets a key, `metadata: ""` unsets all). Invalid metadata is
  `400 parameter_invalid` with `param` `metadata[key]` or `metadata`. A deposit starts with a
  copy of its quote's metadata, so it arrives in `deposit.credited`'s `data.object`. Objects and
  webhook payloads always carry `metadata` (`{}` when empty); the `client_secret` view does not.
  Secret keys gain `deposits.write`. Do not store sensitive information in metadata.

- Accounts and tenancy (docs/design/multi-tenant.md §14, D13, PR 3). The tenant is an account,
  `acct_…`. Its request signing key id is `{acct_…}/v1`, and the key is live or test: it quotes on
  the routes of its mode and reads only its mode's objects. Another account's object, or the same
  account's object in the other mode, answers `404` like a missing one. Webhook events go to every
  enabled endpoint of the event's account and mode.
- `POST /v1/admin/accounts {name, livemode, public_key, webhook_url}` issues an account and
  `PUT /v1/admin/accounts/{account}` replaces its key and webhook URL;
  `POST /v1/admin/accounts/{account}/customers/{customer}/pause | resume` pauses one customer.
  The admin deposit view carries the deposit's `account` and `livemode`.

- Fast credit and reversal (docs/design/multi-tenant.md §4, D1). A route's
  `chain.confirmations` (a depth, `safe`, or `finalized`, per chain family; default 2 on
  Ethereum L1, `safe` on OP-stack, `finalized` elsewhere) sets when a deposit is credited: at the
  default, `deposit.credited` is sent about 30 seconds after paying instead of about 15 minutes.
  Deposits are watched to finality. A transaction re-included in another block keeps its deposit
  and is followed; one proven dropped (its nonce consumed by another transaction), or whose
  transfer is missing from its final receipt, makes the deposit `reversed` and sends
  **`deposit.reversed`** (event id `uuid_v5(NS, "deposit.reversed:" + deposit UUID)`) when the
  deposit was reported credited or rejected. Claw the credit back as for `deposit.refunded`. A
  quote the deposit completed opens again while its window lasts, otherwise expires with
  `quote.expired`. `confirmations: finalized` keeps the earlier behaviour.
- `GET /v1/config` assets carry `confirmations` (`"2"`, `"safe"`, or `"finalized"`) and
  `typical_credit_seconds`; the admin deposit view carries `receipt_log_index` and `final_at`.
- `POST /v1/refunds` answers `409 deposit_not_final` for a deposit that is not final yet, so
  nothing is paid back for a payment that could still be reversed.

### Changed

- **Breaking**: the SDKs of this release are `@phala/pay` 0.3.0 and `phala-pay` 0.3.0
  ([sdk/js/CHANGELOG.md](sdk/js/CHANGELOG.md), [sdk/python/CHANGELOG.md](sdk/python/CHANGELOG.md)):
  webhook keys only as `whpk_…`, and the event envelope's `actor` and `request`, a deposit's
  receipt position, revision, and block, and a client view's `confirmations` required.
- **Breaking**: `GET /v1/attestation` lists each webhook key's `public_key` in Standard Webhooks'
  form, `whpk_` and the standard base64 of its 32 raw bytes, which `report_data` binds; it was
  lowercase hex, and `standard_webhooks_public_key` is gone. Pin the keys in this form: both SDKs'
  verifiers take no other. `topup attest` prints them the same way.
- **Breaking**: a deposit's `receipt_log_index`, `revision`, `block_hash`, and `block_time` are
  required in the OpenAPI schema, and `POST /v1/admin/restore/events` refuses a deposit event whose
  snapshot lacks them; `reversed_deposit` is never `identity_missing`.
- **Breaking**: Admin: `POST /v1/admin/restore/events` and `/treasuries/apply` take event ids only
  as `evt_…`, as every delivery's `webhook-id` is.
- **Breaking**: Admin: the deposit view and `nudge` take a deposit only by its `dep_…` id; a bare
  UUID is `404`. The service's logs, and a nudge's audit subject, name deposits, events, refunds,
  and an outbox delivery's object by their prefixed ids (`dep_…`, `evt_…`, `re_…`), the form the
  API takes.
- **Breaking** for operators: the database enforces what the service reads as constraints
  (`20261023000000_current_invariants`): a deposit carries its transaction's `tx_from` and
  `tx_nonce` unless it is a reversed deposit restored from a delivered event, every event's `data`
  holds its `object`, and a deposit event's snapshot its `receipt_log_index`, `revision`,
  `block_hash`, and `block_time`. A row that breaks one fails `topup migrate`.
- **Breaking**: a client quote's `confirmations`, and a client deposit address payment's, are
  required in the OpenAPI schema, an integer or `null`, as the service always sends them.
- The reference product applies a `deposit.*` event only with a valid deposit snapshot: a
  `deposit.credited` without one is logged and credits nothing.
- **Breaking** for operators: Deploy is a reusable workflow that deploys a release (`version`),
  not a Release images run (`release_run_id`), from the caller's `environment_dir`; Phala's
  instance deploys through "Deploy Phala's instance". Images are published only by the Release
  workflow, from a tag, tagged with the version.
- `deploy/contracts/verify-deployment.sh` compares each chain with the committed reference
  deployment `deploy/contracts/reference.json`, which CI checks against a fresh build
  (`reference-manifest.sh --check`), so it needs no Solidity build and runs from the kit.
- The example environment's header no longer names a value preflight refuses, so a filled-in copy
  that keeps its comments passes.
- While the service is frozen after a restore, a merchant request without a well-formed API key
  answers `401 api_key_missing` or `401 api_key_invalid`, as when not frozen (it answered
  `503 service_restoring`): the key's form and checksum are checked first, without a database
  read. A well-formed key still answers `503 service_restoring`, reads included, and nothing is
  saved for its `Idempotency-Key`.
- An `Idempotency-Key` older than 24 hours is pruned in the background, not while a `POST` claims
  its own key, so no request pays for pruning every account's keys; such a key is still free for
  any request.
- **Breaking**: A key rolling itself (`POST /v1/api_keys/{id}/roll` with the
  requesting key's own id) must keep working for at least an hour: `expires_in` under `3600`,
  including the default `0`, is `400 parameter_invalid`. A replay never returns the new key's
  secret, so an immediate self-roll whose response was lost locked the account out; now the old
  key rolls the new one (its id is in the replay) to recover. To stop the old key sooner, revoke
  it with the new key. Another key may still roll a key with `expires_in: 0`.
- **Breaking**: A `client_secret` is `{id}_secret_{nonce}{tag}`, 64 lowercase hex
  digits after `_secret_` (was 48), where `tag` is the service's HMAC of everything before it. A
  forged or malformed secret is refused in memory (`404`) without touching the database or any
  budget, so forgeries can no longer throttle checkout polling; a genuine secret is limited to 120
  reads per minute of its quote or deposit address, with `Retry-After`.
- **Breaking**: Route files no longer take `unit_decimals`: credit is always USD
  cents, the API's `amount`. A route file that sets it is refused.
- **Breaking**: Open-quote caps are per account and mode only (design §12), set by the operator per account
  and mode (defaults: 1 000 open quotes, $50 000 of open quotes per account, $5 000 per customer
  in live mode; 100, $10 000, and $5 000 in test mode). There is no global cap, and test-mode
  quotes never count against live mode. `GET /v1/config` reports the effective caps:
  `max_open_quotes` and `max_open_amount_per_customer` are new, and `max_open_amount_per_account`
  is now the account's cap in the mode (it was the per-customer cap). `400 exposure_cap_exceeded`
  also answers a quote past `max_open_quotes`. Route files no longer take
  `limits.max_open_minor`.
- **Breaking**: Admin: `POST /v1/admin/accounts/{account}` takes `limits {livemode, max_open_quotes,
  max_open_amount_per_account, max_open_amount_per_customer, max_active_deposit_addresses}`, and
  the admin account response carries the effective `limits` of both modes.
- **Breaking**: Deploy runs one production deployment for both modes: every route's `livemode` must match its
  chain (live on a mainnet, test on a test network), and staging takes no live route
  (`deploy/check-route-modes.sh`); production no longer requires every route to be on chain 1.
- **Breaking**: while the service is frozen after a restore from backup, no API
  key authenticates, reads included: every request with a key answers `503 service_restoring`
  with `Retry-After` (only writes did). The restored database can hold a key you revoked after the
  restore point as valid; keys work again once the operator has revoked such keys again and
  unfrozen the service. A quote's or deposit address's `client_secret` read, the admin API, and
  `/healthz` are unaffected. A restore-check instance refuses every merchant key, whether or not
  the freeze is recorded yet.
- **Breaking**: Admin: `POST /v1/admin/restore/events` takes `deliveries`, each
  delivery as the merchant's receiver got it (`webhook_id`, `webhook_timestamp`,
  `webhook_signature`, and the raw `body`), instead of bare event objects, and imports only
  deliveries whose `v1a` signature verifies with the account's webhook keys.

- **Breaking**: quotes and deposit address networks pay the account's treasury of the chain, set
  through the API, instead of the route's: `POST /v1/quotes` is `409 treasury_not_set` on a chain
  without one, and `POST /v1/deposit_addresses` issues networks only on chains with one (`409
  treasury_not_set` when none has). Route files no longer have `chain.treasury` (a route file that
  still names it is refused), and the admin daily report drops `treasury_balance_atomic` and
  `treasury_balance_note`.
- **Breaking**: webhook delivery (§16 PR 8). Retries still continue until delivered (backoff
  capped at 1 h) and a failing endpoint is never disabled (owner decision); `410 Gone` from the
  receiver disables its endpoint at once (`disabled_reason: gone`), announced to the account's
  other endpoints as `webhook_endpoint.updated`. A disabled or deleted endpoint's pending
  deliveries stop; resend them with `POST /v1/events/{id}/resend`. Each endpoint has at most 4
  deliveries in flight, slots go round-robin across endpoints, a failing endpoint is probed one
  delivery at a time after a backoff, and events are not ordered. Deliveries leave through an egress proxy (smokescreen) that refuses
  addresses that are not publicly routable.
- **Breaking**: the operator no longer manages merchants' webhooks: `webhook_url` is removed from
  `POST /v1/admin/accounts` and `POST /v1/admin/accounts/{account}` (an unknown field is `400`),
  and `POST /v1/admin/outbox/{event_id}/replay` and the `topup outbox replay` command are removed.
  Existing endpoints are kept and are now managed through `/v1/webhook_endpoints`.
- **Breaking**: webhooks are signed with a key per account and mode (docs/design/multi-tenant.md
  D11, §16 PR 6), derived in the attested CVM at `settlement/{acct}/{live|test}/v{n}`, instead of
  the one shared `settlement/v1` key: an event signed for one account never verifies at another.
  `GET /v1/attestation?nonce=` now needs an API key (`401` without) and returns `{object:
  "attestation", account, livemode, webhook_keys: [{version, public_key, expires_at}],
  report_data, quote}`, where `report_data = sha256(len(nonce) ‖ nonce ‖ len(account) ‖ account ‖
  livemode ‖ (version ‖ public_key)*)`; `keyid` and `settlement_pubkey` are removed. Pin your
  account's key per mode and check the event's `account` and `livemode`. Test and live events
  are delivered by separate workers.
- **Breaking**: API keys replace RFC 9421 request signing for merchants
  (docs/design/multi-tenant.md D7, D8, D12, §16 PR 5). Send `Authorization: Bearer
  ppay_sk_test_…` or `ppay_sk_live_…`; the key selects the account and the mode. A missing,
  invalid, or revoked key is `401 api_key_missing` or `401 api_key_invalid`, a rolled key past its
  expiry `401 api_key_expired`, and a live key of an account not enabled for live mode
  `403 testmode_charges_only`. Requests are limited per account and mode (100/s live, 25/s test,
  with a test-mode platform ceiling): `429 rate_limit`.
- **Breaking**: every `POST` is idempotent by `Idempotency-Key` for 24 hours per account and mode:
  a repeat of the same request replays the first response (`Idempotent-Replayed: true`), another
  request with the same key is `400 idempotency_key_reused` (was `409`), and a repeat while the
  first runs is `409 idempotency_key_in_use`. A repeated quote creation now returns the same
  `client_secret` instead of a new one.
- **Breaking**: accounts are created only by the operator: `POST /v1/admin/accounts {name,
  contact, due_diligence, charges_enabled, reason, webhook_url?}` returns the first secret keys;
  `POST /v1/admin/accounts/{account}` (was `PUT`) updates live mode, the restricted flag, the
  contact, or the webhook URL, and enabling live mode returns the first live key;
  `POST /v1/admin/accounts/{account}/api_keys {livemode, revoke_existing, reason}` issues a
  recovery key. Customer pauses take `livemode`.

- Every issued address is scanned at every block, not only open quotes' addresses: a late,
  repeated, or wrong-amount payment, or one to a persistent address, is credited at the route's
  confirmation (about 15 seconds after inclusion on Ethereum at depth 2) instead of at finality,
  and shows as `seen` in the quote's `payment` meanwhile. RPC usage no longer grows with polling
  (docs/architecture.md §8): one `eth_blockNumber` per block time and one `eth_getLogs` per new
  block per chain, whatever the number of addresses; the admin-signed `GET /v1/admin/metrics`
  reports the calls per provider, chain, and method (deploy/README.md, "Measuring RPC usage").

- **Breaking:** refunds are paid by the merchant (docs/design/multi-tenant.md D5, PR 9), in
  BTCPay's two-step payout flow. `POST /v1/refunds` creates a `pending` refund of a final deposit
  and reserves its amount; its destination is screened for sanctions
  (`400 destination_sanctioned`, `503 unavailable` when screening cannot answer). Pay it from the
  refund's new `treasury` field (the treasury of the deposit's own address, not the account's
  current one), then attach the transaction with **`POST /v1/refunds/{id}/mark_paid
  {transaction_hash, log_index?}`**. At finality on both providers, a `Transfer` of the deposit's
  token from that treasury to the destination for exactly the amount, in a log no other refund
  holds, makes the refund `succeeded` and sends `deposit.refunded`; anything else makes it `failed`
  with a `failure_reason`, releases the reservation, and sends **`refund.failed`** (Stripe's
  event; event id `uuid_v5(NS, "refund.failed:" + refund UUID)`, `data.object` the refund). **`POST /v1/refunds/{id}/cancel`** cancels
  a pending refund; a reversed deposit cancels its pending refunds. The Refund object gains
  `treasury`, `failure_reason`, and `log_index`, renames `tx_hash` to `transaction_hash`, and its
  `status` is Stripe's `pending`, `succeeded`, `failed`, or `canceled`. New `409` codes:
  `refund_unexpected_state`, `transfer_already_used`. The operator's
  `POST /v1/admin/refunds/{id}/approve` and `/record` are removed, and the daily report's
  `refunds_by_status` counts the new statuses.
- **Breaking:** the service sends no transactions (docs/design/multi-tenant.md §5, §13, PR 4).
  Anyone, usually the merchant with its own wallet or Safe, sweeps forwarders with the
  permissionless factory's `flush(treasury, salts, token)` and pays the gas. The finalized scanner
  indexes the factory's `ForwarderCreated`, `Flushed`, and `FlushFailed` events for the account's
  own `(address, treasury)` pairs, whoever sent them, and a final credited deposit becomes `swept`
  once a finalized `Flushed` event follows it. A `FlushFailed` target keeps its balance and its
  deposits stay `credited`. Reconciliation compares every active forwarder's finalized balance
  with its deposits minus its finalized sweeps; a mismatch freezes crediting on the chain
  (`409 chain_frozen`) until the operator lifts it.
- **Breaking:** attestation binds only the settlement key: `GET /v1/attestation` drops
  `operators`, `report_data` is `sha256(nonce ‖ settlement_pubkey)`, and `topup attest` drops
  `--route` and `--operator-key-version` and its `operators`, `operator_keyid`, and
  `operator_address` fields.
- **Breaking:** route files drop `chain.operator_key_version`, `chain.flush`,
  `limits.min_flush_atomic`, and `alerts.stuck_after_s.credited` (a credited deposit waits for
  its merchant's sweep); the pause scope `flush` is gone. The daily report drops `flush_planning`,
  and its `unflushed_balance_atomic` is deposits not reversed minus finalized `Flushed` amounts.
- **Breaking:** route files drop `product` and require `livemode`, checked against the chain.
- **Breaking:** products are gone. `POST /v1/admin/products`, `PUT /v1/admin/products/{slug}`,
  and `POST /v1/admin/products/{slug}/accounts/{account_id}/pause | resume` are replaced by the
  account endpoints above; the quote address salt's first input is the `acct_…` id instead of the
  product slug.
- A quote's `account_id` holds 1 to 200 characters (was 255 bytes).

- **Breaking**: a deposit id is `uuid_v5(NS,
  "{chain_id}:{tx_hash}:{receipt_log_index}")`, the transfer's position among its transaction's
  receipt logs (0 for a plain token transfer), instead of the block-wide `log_index`, so a
  re-included transaction keeps its id. `log_index` and `block_number` stay on the deposit as
  evidence and change when the transaction is re-included.
- Deposit `status` gains `reversed`; the quote's `payment.status` `final` now means recorded at
  the route's confirmation, and the payer's `payment_status` `confirming` likewise.

- `POST /v1/products/{p}/accounts/{ext}/rate-locks` and `POST …/deposit-address` create the
  account when it does not exist, so a quote or an address is one call; `POST …/accounts` is no
  longer required. Reads (`GET`, rotate, cancel, pause) of an unknown account still answer `404`.

- `DepositResponse` (deposits, deposit, and support lookup) carries `external_id`, the account
  of the receiving address, and `price_source` (`lock` or `spot`).

- `PUT /v1/admin/products/{slug} {public_key, webhook_url, reason}` (administrative API) replaces
  an issued product's verification key and webhook URL, which `POST /v1/admin/products` refuses
  with `409`. The key id stays the route's `destination.product_kid`. The cut is immediate: the
  old key stops verifying when the change commits, with no overlap. The `audit` row
  (`product.update`) carries the reason and the replaced values; a repeat with the stored values
  changes nothing. An unknown slug is `404`, an unrouted slug or invalid value `400`.

- `POST /v1/admin/reconciliation-blocks/{block_key}/lift {reason}` lifts a reconciliation block
  (`chain:{chain_id}` or `address:{address_id}`), which production could not do without a database
  owner session. Lifting is manual: the reconciler blocks again if the finding still reproduces.
  The `audit` row (`reconciliation_block.lift`) carries the reason and the removed block; a repeat
  returns the first lift, and a key that never blocked is `404`. `GET /v1/admin/report/daily`
  lists the active `reconciliation_blocks`.

- `POST /v1/admin/outbox/{event_id}/replay {reason}` queues an existing webhook event for
  delivery again with the same id and payload (audited as `outbox.replay`); a repeat while the
  event is due changes nothing. The product-signed support lookup
  (`GET /v1/products/{p}/deposits?tx_hash=|address=|lock_ref=`) lists each deposit's webhook
  `events` (`id`, `event_type`, `created_at`, `delivered_at`).

- `GET /v1/admin/report/daily` returns `exposure_minor`, the global open rate-lock credit in
  destination minor units (#94).

- **Breaking**: webhooks are Stripe's Event object, `{"id": "evt_…", "object": "event", "type",
  "created", "data": {"object": …}}`, where `data.object` is the deposit (`deposit.credited`,
  `deposit.rejected`, `deposit.refunded`) or the quote (`quote.expired`, which replaces
  `rate_lock.expired`) as the API returns it, rendered at the first delivery attempt. The
  `webhook-id` is the `evt_` id, derived for every type from the event type and its object, so
  every re-emission deduplicates. `deposit.pending` and `deposit.confirmed` are no longer sent:
  the quote's `payment` shows a transfer before finality. The admin outbox replay and deposit view take and show
  `evt_` ids.
- **Breaking**: quotes replace rate locks (docs/architecture.md §9, §12). `POST /v1/quotes
  {account_id, amount, currency, chain_id, asset}`, `GET /v1/quotes/{id}`, and
  `POST /v1/quotes/{id}/cancel` replace `…/accounts/{ext}/rate-locks[/{ref}]`; the quote id
  (`qt_…`) replaces `product_lock_ref`, `Idempotency-Key` makes creation safe to retry, amounts
  are integer cents with `currency: "usd"`, timestamps are Unix seconds, and statuses are `open`,
  `complete`, `expired`, and `canceled`. A new quote's address salt uses its id as the reference.
  Quoting by token amount is removed. `GET /v1/config` lists the payable assets, limits, and
  quote terms; `POST …/accounts` and `GET …/accounts/{ext}/limits` are removed (the first quote or
  address creates the account).
- **Breaking**: quotes are the only flow. `GET|POST …/accounts/{ext}/deposit-address`,
  `…/deposit-address/rotate`, `GET …/accounts/{ext}/pending-deposits`, and the `addresses` pause
  scope are removed.
- **Breaking**: deposits and refunds are top-level resources. `GET /v1/deposits` (a Stripe list
  object with `starting_after`/`ending_before`/`limit` and filters `account_id`, `quote`, `status`,
  `tx_hash`, `created[gte|lte]`) and `GET /v1/deposits/{id}` return `Deposit` objects (`dep_` ids,
  `status`, `amount` in cents, `exchange_rate`, `price_source` `quote` or `spot`, `quote`,
  `amount_refunded_atomic`, `refunded`, Unix timestamps); `POST /v1/refunds {deposit,
  destination_address, amount_atomic?}` with `Idempotency-Key` and `GET /v1/refunds/{id}` return
  `Refund` objects (`re_` ids, status `pending` or `succeeded`). `expand[]` expands a deposit's
  `quote`, a quote's `deposit`, and a refund's `deposit`. The old deposit list, deposit, support
  lookup, and refund-request paths are removed; the operator's `GET /v1/admin/deposits/{id}` shows
  a deposit's transitions and webhook events, and account pause and resume move to
  `POST /v1/admin/products/{slug}/accounts/{account_id}/pause|resume`.
- `POST /v1/quotes` returns a `client_secret`, like Stripe's PaymentIntent. The payer's browser
  reads the quote's public view, `ClientQuote`, from `GET /v1/quotes/{id}?client_secret=…` without
  a signature (any origin; rate-limited). Only the secret's hash is stored: `GET` returns `null`,
  and a repeat with the same `Idempotency-Key` returns a new secret.
- **Breaking**: the product is identified by the request signature's key id, `{product}/v1`,
  not by the path.
- **Breaking**: errors are Stripe's error object, `{"error": {"type", "code", "message",
  "param"}}`, with Stripe-style codes (`parameter_invalid`, `resource_missing`,
  `signature_invalid`, `rate_limit`, `idempotency_key_reused`, …). `paused` and `chain_frozen`
  answer `409` instead of `423`.
- Route files name only what differs per route or environment (`route`, `version`, `product`,
  `chain.{chain_id, forwarder_factory, treasury}`, `asset.{symbol, contract, decimals}`,
  `pricing.{primary, check}`, and `limits`); every other value is a code default, overridable
  under its key (architecture §14). `topup route show FILE` prints the resolved route. The
  implementation defaults to the factory's first `CREATE`, the sanctions oracle to Chainalysis's
  address on chains that have one, and a product's key id is `{product}/v1`. `finality`,
  `destination.product_kid`, and `rate_lock.enabled` are removed; the `quotes` pause scope stops
  quote creation. Staging's route moves to version 2.
- A new quote's `amount_atomic` (and its `payment_uri`) is rounded up to the route's
  `quote.amount_decimals` token decimals, default 4, so the payer is asked for `273.9185` PHA
  rather than 18 decimals. The rounding overpays by less than one unit of the last decimal; the
  quote's `amount` credit is unchanged.
- The admin deposit `nudge` and refund `approve`/`record` paths take the `dep_` and `re_` ids the
  product API returns, as the admin deposit view and outbox replay already did. Their responses (`AdminRefundResponse.id`, `NudgeResponse.deposit_id`, and the
  deposit view's `id`) show the prefixed id instead of the UUID.
- A malformed path parameter, query string, or JSON body on any route, product or admin, answers
  the `400` error object (`parameter_invalid`, `parameter_missing`, or `parameter_unknown`, with
  `param`) instead of plain text; the admin routes' JSON bodies were plain text before.

- **Breaking: webhook fulfillment replaces the settlement protocol**
  (architecture §7, §11; integration guide §5). A deposit that passes screening is `credited`
  directly (`confirmed → credited`; the `cleared` state is gone), and `deposit.credited` is the
  fulfillment event: the product credits `amount_minor` to `external_id` once per deposit id and
  answers `2xx`. Its payload is now `product_id`, `external_id`, `deposit_id`, `state`, `unit`,
  `amount_minor`, `price_source`, `price_scaled`, `price_scale`, `valuation_at`,
  `product_lock_ref` (the receiving address's lock, also for spot-priced payments), `address`,
  `route`, `route_version`, `chain_id`, `asset_contract`, `tx_hash`, `log_index`, and
  `amount_atomic` (no `destination_tx_id`), and its `webhook-id` is
  `uuid_v5(DEPOSIT_NAMESPACE, "deposit.credited:<deposit_id>")`, the same on every delivery and
  after a restore. Deliveries retry until `2xx`. The service no longer sends
  `POST {settlement_url}` or `GET {settlement_url}/{key}`, and no deposit becomes
  `rejected(product_refused)` any more: a product refuses a credit by holding it and requesting a
  refund. Allowed inside `/v1` without a deprecation window because no product consumed the
  settlement protocol in production (owner decision on #143).

- The attested route's `destination.settlement_url` is removed (routes that set it no longer
  load). A product's `webhook_url` may be `http` only when the service's own public origin is.

- `GET /v1/admin/report/daily` route entries replace `settlements_by_status` with
  `credited_undelivered` and `credited_undelivered_max_age_seconds`: `deposit.credited` events the
  product has not acknowledged yet (administrative API).

- `POST /v1/products/{p}/deposits/{id}/refund-requests` accepts `credited` and `swept` deposits
  too (still not `sanctioned`, still at least the route's `min_refund_atomic`): a product asks to
  refund a credit it did not apply or has reversed, for example for a closed workspace; finance
  approves every request (integration guide §5.4).

- **Settlement conformance:** the `unknown_get` case now requires `404` for `GET` of an unknown
  settlement key and fails `200 {"status":"unknown"}`, which it used to accept. The service
  resends a settlement only after a `404` by key; the other answer made it poll without ever
  resending. `topup-conformance-reference --broken unknown-status` answers the old form and fails
  exactly that case.

- **Breaking (base URL):** the service is served on a custom domain, `https://crypto-topup-api.phala.com`
  (staging `https://crypto-topup-api-staging.phala.com`), with TLS terminated inside the CVM and
  its certificate evidence at `/evidences/`. Sign `@target-uri` for that origin; the gateway URL
  `https://<app_id>-8080.<gateway domain>` no longer answers.

- Removed the unreachable `501` response from `/v1/attestation` and the `work_package` error field
  from `openapi.json`; both belonged only to the pre-C11 placeholder, and production never
  returned them (#90).
- Rate locks carry an optional `payment` object, chosen by the lock consumption rule: the
  deposit that consumed the lock, otherwise the first payment that would consume it, otherwise
  the first payment. `status` is `"seen"` while it is above `finalized` (with `confirmations`
  and `estimated_final_at`, block time plus 15 minutes) and `"finalized"` once it is a deposit
  (`deposit_id` locates it); `supported`, `in_time`, and `amount_within_tolerance` describe it
  against the lock and are false on a cancelled lock.
- New `GET /v1/products/{p}/accounts/{ext}/pending-deposits` lists transfers to the account's
  persistent addresses seen above `finalized`. They are not deposits and are not credited; once
  final they leave this list and appear under `deposits`, and a reorg can remove them.

See `docs/architecture.md` §8 and §12. Both are display only: crediting is unchanged and still
happens only from two-provider finalized data.

- New event `deposit.pending`, sent at most once per chain event when a non-zero transfer of a
  routed token to a watched address is first seen above `finalized`. Its payload is marked
  `provisional: true`; it never changes a balance, and the transfer may still disappear in a
  reorg. It may arrive after `deposit.credited` for the same deposit, so act on fetched state,
  not event order. Receivers that do not handle it must ignore it, as with any unknown event
  type.
- `deposit.credited` and `deposit.rejected` payloads now include `chain_id`, `state`
  (`credited` or `rejected`), and `route` (null when no route was selected); `chain_id` and
  `route` match the fields already on `deposit.confirmed`. This covers every producer, including
  the scanner's `unsupported_asset` rejection. The change is additive; existing fields are
  unchanged. See `docs/architecture.md` §12.

- A lock now expires by chain time: `rate_lock.expired` is emitted only once the finalized chain
  has passed `expires_at` and no payment mined inside the window awaits confirmation, so a payment
  made in the last minutes of the window is consumed at the lock price and never reported as
  expired. Until then `GET …/rate-locks/{ref}` returns `status: open` with
  `remaining_seconds: 0`; expiry events arrive about 15 minutes after `expires_at`. See
  `docs/architecture.md` §9.
- `DELETE …/rate-locks/{ref}` on a lock whose payment window has closed but which has not yet
  expired now answers `409` with the new error code `window_closed` ("payment window has
  closed") instead of `conflict`. `conflict` remains for consumed or expired locks.
- `GET …/limits` `reset_at` is the earliest payment-window close among open reserved locks. It can
  be in the past: exposure is released only at chain finality, about 15 minutes later.

### Removed

- The Release images workflow and the fork requirement: nobody needs a fork or their own image
  build to deploy (building from source stays possible and yields the same `phala-pay` digest).
- The reference product's `team_addresses` table, written with each quote and deposit address but
  never read: the quote and deposit address records hold them.
- The reference product's ledger migrations: it creates its one current schema in a new ledger
  and reads no older one, so an existing ledger is reset (Phala's staging's is).
- Webhook events written before Stripe-style events (outbox format 1) and their old envelope;
  every event is `{id: "evt_…", object: "event", type, created, data: {object}}`.
- The retired `rejected(product_refused)` reason and `cleared` state, and addresses issued before
  quotes (persistent addresses).
- **Settlement conformance suite** (`topup-conformance`, `topup-conformance-reference`,
  `docs/conformance.md`, `make product-conformance`) and the reference product's conformance mode
  (test accounts and the `_conformance/ledger` hook). The settlement endpoint it tested is being
  replaced by webhook fulfillment (integration guide §5); webhook receivers are
  tested with `topup-sdk send-test-event`.

- **Breaking (administrative API):** `GET /v1/admin/report/daily` route entries no longer carry
  `exposure_minor`, `exposure_minor_reason`, `pnl_minor`, or `pnl_minor_reason` (#94). They were
  always null placeholders; route exposure now comes from the report-level `exposure_minor`, and
  PnL is not defined precisely enough in the design to compute.

### Fixed

- A `client_secret`'s 120 reads per minute of its quote or deposit address refill at two a
  second instead of all at once when a one-minute window rolls over, so a page can no longer read
  120 times just before a rollover and 120 more just after it. A read over the budget is retryable
  after `Retry-After: 1` rather than at the end of the window.
- Admin: `POST /v1/admin/restore/deposit_addresses` refuses, `400`, a `version` more than 32 past
  the customer's latest one, before anything is issued: it issued every version between in one
  transaction, however many, so a huge `version` held its connection and locks until it exhausted
  them. A customer further behind is re-issued in steps (`version` 32, 64, …); an `address` was
  already looked for only that far.
- Admin: a restore across a treasury change no longer deadlocks the reconciliation. Deposit
  addresses and quotes are re-issued over a treasury in force when they were issued, within 5
  minutes (any since the restore point for a deposit address, around its `created` for a quote),
  not only the current one, once the lost change is applied again with `POST
  /v1/admin/restore/treasuries/apply`; before, they could be re-issued only over the restored
  current treasury, while the change would apply only after the unfreeze those re-issues must
  precede. Each re-issued deposit address version, by address or by version, keeps a superseded
  network over every treasury in force since the restore point, still credited. A restore without
  a restore point re-issues nothing, and a quote the restored database does not hold, created well
  before the restore point, is refused (one it holds is returned, `reissued: false`).
- A quote's `created` is taken once its chain's treasury is read under the treasury lock, and a
  time-locked treasury change records `applied_at` as it applies under that lock rather than when
  the time-lock's pass started, so each falls while the other's treasury is in force.
- Admin: a deposit reversed after the restore point because a re-included transaction put
  another transfer at its receipt position keeps its identity through the restore. Its imported
  `deposit.reversed` rebuilds it, reversed, at its revision, so the rescan records the final
  transfer as its successor again, with the same id, `replaces`, and delivered credit; before, the
  rescan recorded it under the reversed deposit's id, held as `contradicted`, and the successor
  could never be rebuilt.
- Admin: `POST /v1/admin/restore/events` imports the `deposit.reversed` of a deposit that was never
  valued (rejected, such as a token without a route); it refused the whole request with `400`. A
  `deposit.credited` still needs its valuation.
- Idempotent requests are atomic (architecture §12; Brandur Leach's
  [Stripe-like idempotency keys in Postgres](https://brandur.org/idempotency-keys)): every
  merchant `POST` saves its response in the transaction of its changes, so a retry after a crash,
  a dropped connection, or a request slower than a minute replays the result and never runs the
  request twice (a quote, a partial refund, an API key, a webhook endpoint, or a webhook key roll
  was created twice before). A key whose request never saved a response is still taken over by the
  same request after a minute, and the request it replaced can no longer commit: it answers
  `409 idempotency_key_in_use`. A request already making its changes commits, and the repeat
  waits for it (at most 5 seconds, then `409 idempotency_key_in_use`) and replays its response. A
  failure while rendering a response now creates nothing and is replayed as it failed (a quote was
  created before). A request the database cannot begin, or rolls back on a deadlock or
  serialization failure, is an unsaved `503` with `Retry-After`, as is one that finds no database
  connection to claim its key (it was a `500`).
- Admin: `POST /v1/admin/restore/quotes` and `/deposit_addresses` accept a `client_secret` only
  when the service issued it for that id to that account. The secret's nonce now carries an owner
  tag of the account (its length and format are unchanged, and it is still opaque): before, any
  account's record of a lost id with the owner's secret, which the payer's page holds, re-issued
  it under that account and address, and the owner's payer page showed that address.
- Authorization runs before the idempotency lookup, as Stripe's: a restricted key no longer
  replays a response to a request its permissions refuse, and a `401` or `403` is no longer saved,
  so the same request by a key that holds the permission then runs.

- A payment made through a contract (a router, a swap output) whose transaction is re-included
  before finality against other state, so that the transfer at the same receipt position pays
  another amount or another issued address, is now recorded and credited. The first deposit is
  `reversed` (`deposit.reversed` if you were told of it), and the transfer in the final chain is a
  new deposit with a new id and its own `deposit.credited` (or `deposit.rejected`), already final,
  whose `replaces` names the first one; a quote the first one completed goes to it without
  `quote.expired`. The two deposits' events arrive in no set order: the balance rule nets them
  whatever the order. The new transfer was never recorded, and custody reconciliation froze the
  chain. Existing deposit ids are unchanged, and a transaction re-included unchanged keeps its
  deposit.
- After a restore from backup, a deposit the merchant was told was credited keeps that credit: the
  amount, exchange rate, price source, and valuation time of the imported `deposit.credited` or
  `deposit.reversed` are the deposit's valuation when the rescan re-derives it, instead of a
  re-valuation at spot, so `amount`, `amount_refunded`, and `amount_reversed` match what was
  delivered. A deposit whose transfer on chain contradicts the delivered event is held, not
  credited, until the operator discards the delivered credit.
- A token without a route sent to an issued address is again recorded as
  `rejected(unsupported_asset)`, with its `deposit.rejected` event, once final. Since the per-block
  scanning change, routes in token mode (the default) never saw such transfers: the missing-deposit
  check now reads every issued address's transfers of any token in both modes.
- A webhook endpoint's `pending_deliveries` and `oldest_pending_at`, and the admin daily report's
  `failing_webhook_endpoints`, no longer count the notice of a URL change still pending at the
  endpoint's former URL: it is not a delivery to the endpoint as it is now, so a former URL that
  was taken down no longer makes the endpoint look unhealthy. The notice is still retried until
  delivered.
- Webhook deliveries no longer stall behind a URL change's notice. The notice goes to the
  endpoint's former URL, and its failures there counted as the endpoint's: once that URL was
  taken down, the endpoint cooled down and every probe picked the failing notice first, so new
  events were held for up to an hour at a time. A notice's outcome now neither cools nor clears
  the endpoint.

[unreleased]: https://github.com/Phala-Network/phala-pay/compare/v0.18.0...HEAD
[0.18.0]: https://github.com/Phala-Network/phala-pay/compare/v0.17.1...v0.18.0
[0.17.1]: https://github.com/Phala-Network/phala-pay/compare/v0.17.0...v0.17.1
[0.17.0]: https://github.com/Phala-Network/phala-pay/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/Phala-Network/phala-pay/compare/v0.15.0...v0.16.0
[0.15.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.15.0
[0.14.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.14.0
[0.13.19]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.19
[0.13.18]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.18
[0.13.17]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.17
[0.13.16]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.16
[0.13.15]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.15
[0.13.14]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.14
[0.13.13]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.13
[0.13.12]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.12
[0.13.11]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.11
[0.13.10]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.10
[0.13.9]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.9
[0.13.8]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.8
[0.13.7]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.7
[0.13.6]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.6
[0.13.5]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.5
[0.13.4]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.4
[0.13.3]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.3
[0.13.2]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.2
[0.13.1]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.1
[0.13.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.13.0
[0.12.2]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.12.2
[0.12.1]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.12.1
[0.12.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.12.0
[0.11.4]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.11.4
[0.11.3]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.11.3
[0.11.2]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.11.2
[0.11.1]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.11.1
[0.11.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.11.0
[0.10.10]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.10
[0.10.9]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.9
[0.10.8]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.8
[0.10.7]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.7
[0.10.6]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.6
[0.10.5]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.5
[0.10.4]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.4
[0.10.3]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.3
[0.10.2]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.2
[0.10.1]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.1
[0.10.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.10.0
[0.9.2]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.9.2
[0.9.1]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.9.1
[0.9.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.9.0
[0.8.3]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.8.3
[0.8.2]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.8.2
[0.8.1]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.8.1
[0.8.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.8.0
[0.7.0]: https://github.com/Phala-Network/phala-pay/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/Phala-Network/phala-pay/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/Phala-Network/phala-pay/compare/v0.3.5...v0.5.0
[0.3.5]: https://github.com/Phala-Network/phala-pay/compare/v0.3.4...v0.3.5
[0.3.4]: https://github.com/Phala-Network/phala-pay/compare/v0.3.3...v0.3.4
[0.3.3]: https://github.com/Phala-Network/phala-pay/compare/v0.3.2...v0.3.3
[0.3.2]: https://github.com/Phala-Network/phala-pay/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.3.1
[0.3.0]: https://github.com/Phala-Network/phala-pay/releases/tag/v0.3.0
