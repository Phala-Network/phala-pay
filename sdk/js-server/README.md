# @phala/pay-server

`@phala/pay-server` is the merchant server SDK for Phala Pay, self-hosted crypto payments software, for Node.js >=20.3, Bun, and Deno. It contains the keyed `PhalaPay` client, transport, generated server types, bound and standalone webhook verification, pins, address helpers, ledger helpers, and sweep/Safe builders. It has no React dependency.

`viem` is the only runtime dependency because the offline EVM address derivation and Safe/sweep
builders use its ABI, hashing, and checksum primitives.

```sh
npm install @phala/pay-server
```

## Networks

Phala's live networks are Ethereum and Base. Self-hosted routes can also use OP Mainnet,
Arbitrum One, Polygon PoS, Avalanche C-Chain, BNB Smart Chain, Unichain, World Chain, Ink,
Celo, Sonic and Monad. See the [network list](../../docs/self-hosting.md#adding-another-evm-network)
for testnets and confirmation timing. Use `networkName` and `isTestnet` alongside `transactionUrl` and `addressUrl` for receipts.

## Merchant server client

Import `PhalaPay` from `@phala/pay-server` on Node.js >=20.3, Bun or Deno. Server runtimes
must provide `fetch`, `AbortSignal.any` and WebCrypto (including `randomUUID`). The `@phala/pay` package remains keyless and browser-safe. The server entry rejects browser-like
environments before reading credentials; keep this package out of browser bundles.

```ts
import { PhalaPay, ApiError, SignatureVerificationError } from "@phala/pay-server";
import type { CheckoutParams } from "@phala/pay-server";

// Reads exactly PHALA_PAY_API_KEY and PHALA_PAY_PINS from process.env.
const pay = PhalaPay.fromEnv();
// Or: new PhalaPay({ apiKey, pins, timeoutMs: 15000, maxAttempts: 4,
//                   requestDeadlineMs: 60000, fetch });

try {
  const quote = await pay.quotes.create(
    { client_reference_id: "team-42", amount: 2500, currency: "usd", chain_id: 11155111, asset: "pha" },
    { idempotencyKey: "persisted-order-42" },
  );
  const checkout: CheckoutParams = pay.checkoutParams(quote);
  // Return checkout only to this order's authenticated browser; spread it into <Checkout>.
  // Fulfill from the verified webhook, never from browser success.
  const event = await pay.webhooks.constructEvent(originalBodyBytes, requestHeaders);
  // Atomically commit your ledger snapshot and balance delta before acknowledging delivery.
  await applyVerifiedEvent(event);
} catch (error) {
  if (error instanceof SignatureVerificationError) {
    // Return 400 for an invalid webhook, without exposing exception text.
  } else if (error instanceof ApiError) {
    // Use statusCode/code/requestId internally; return a generic payment error to the caller.
  } else {
    // Return 5xx for failures before the ledger transaction commits.
  }
} finally {
  await pay.close();
}
```

`pins` accepts the versioned `ppay_pins_v1.…` string or a `Pins` value returned by
`parsePins` from `@phala/pay-server/helpers`. `encodePins` from that entry produces its canonical
encoding. Pins are recursively frozen and bind the normalized API origin, account, mode,
forwarder contracts, chain treasuries and public webhook
keys. Both test and live clients require pins. An explicit `apiBase` must match that origin;
HTTP is permitted only for explicitly configured test loopback origins. No trust discovery occurs.
`fromEnv(env, { apiBase })` reads no other variables and loads no files or dotenv configuration.

Every open quote and active deposit-address network is checked against the pinned treasury and
recomputed address, including list pages, actions and expanded objects. Historical objects cannot
be handed to checkout. `checkoutParams` requires a create/replay quote from this client with its
original `client_secret`; retrieval cannot manufacture a checkout secret. It rechecks pins and
payability and returns `{ clientSecret, expectedAddress, apiBase }`.

### Resources and types

Wire fields remain snake_case. Params and responses, including `QuoteCreateParams`, `Quote` and
`Deposit`, are aliases of the generated OpenAPI definitions exported from `@phala/pay-server`.
`Forwarder` at that entry is the API response type returned by `pay.forwarders`; the offline
contract pins type `Forwarder` is exported from `@phala/pay-server/helpers`.
Response fields and future enums are retained; unsafe JSON integers are rejected before rounding.

| Resource | Methods |
| --- | --- |
| `quotes` | `create`, `retrieve`, `listPage`, `list`, `update`, `cancel`, `check`, `submitTransaction` |
| `depositAddresses` | `create`, `retrieve`, `listPage`, `list`, `update`, `rotate`, `submitTransaction` |
| `deposits` | `retrieve`, `listPage`, `list`, `update` |
| `refunds` | `create`, `retrieve`, `listPage`, `list`, `update`, `cancel`, `markPaid` |
| `paymentSettings` | `retrieve`, `update` |
| `config`, `balance` | `retrieve` |
| `account` | `retrieve`, `pauseQuotes`, `resumeQuotes`, `rollWebhookKey` |
| `treasuries` | `challenge`, `create`, `retrieve`, `listPage`, `list`, `cancel`, `pause`, `resume` |
| `apiKeys` | `create`, `retrieve`, `listPage`, `list`, `roll`, `revoke` |
| `webhookEndpoints` | `create`, `retrieve`, `listPage`, `list`, `update`, `delete`, `test` |
| `events` | `retrieve`, `listPage`, `list`, `resend` |
| `sweeps`, `forwarders` | `listPage`, `list` |

Create/singleton-update/challenge use `(params, options?)`; resource updates and actions with
bodies use `(id, params, options?)`. Actions without bodies use `(id, options?)`. Retrieve uses
`(id, params?, options?)` (pass `undefined` for endpoints without query params); singleton retrieve
uses `(options?)`. Lists accept `(params?, options?)`. `listPage` returns `{ data, has_more, … }`;
`list` is an `AsyncIterable` that validates every page and rejects empty continuing pages or
repeated cursors. Omitting `apiKeys.create` permissions creates a secret key; supplying a list
creates a restricted key.

### Transport and errors

Per-call options are `{ idempotencyKey?, signal?, requestDeadlineMs?, upgradeTolerance? }`.
Defaults are a 15-second attempt timeout (including body reads), four total attempts, and a 60-second overall deadline
(including sleeps). POST requests freeze their body and one automatically generated UUID across
retries; persist an explicit order key to survive process restarts. Keys have a 255-character limit.
Retries cover network/timeouts, 429, 500/502/503/504, and only `409 idempotency_key_in_use`, with
bounded exponential jitter and Retry-After as a minimum. A delay that exceeds the remaining budget
returns the last error immediately. Replayed errors, DELETE, cancellation and redirects do not
retry. Redirects are refused. `close()` aborts outstanding requests without closing injected fetch.
An unsaved `503 unavailable` from authentication admission uses this same retry policy and
retains the original POST body and idempotency key.

Set `upgradeTolerance: true` on the client or per call for backend work that can wait through a
CVM upgrade. A maintenance 503, gateway 502/503/504 (even a non-JSON body), or network/attempt
timeout allows up to five minutes of retries from the original request start, with backoff capped
at 10 seconds. This applies only to GET and replayable POST and preserves the same body/key.
Explicit deadlines, cancellation, and replayed-error handling still take precedence. The option
defaults to false so interactive requests keep the existing timeout/attempt budget. See
[planned upgrades](../../docs/integration.md#ride-out-a-planned-upgrade).

Errors inherit `PhalaPayError`: `ApiError`, `TransportError`, `ConfigurationError`,
`ResponseValidationError`, `AddressMismatchError`, `AttestationError`,
`SignatureVerificationError` and `LedgerSnapshotError`.
`ApiError` exposes `statusCode`, `code`, `message`, `errorType`, `param`, `docUrl`, `requestId` and
`retryAfter` in seconds; absent optional fields are null. `TransportError.code` is `network`,
`timeout` or `cancelled`. Malformed responses expose status/request ID without raw bodies or causes.

### Bound webhooks and pure ledger helpers

`pay.webhooks.constructEvent(body, headers, { tolerance: 300 })` uses only this client's pinned
public keys, account and mode. Pass original bytes or exact UTF-8, before JSON middleware. Headers
are case-insensitive; duplicate signing headers fail. Ed25519 v1a verification, the envelope and ID
must pass. The inclusive time window is bilateral; tolerance zero requires an exact timestamp.
Known deposit events expose the typed `event.deposit`; unknown event types retain their raw object
and should be ignored before accessing it. Change overlapping webhook pins manually after
attestation; security notices never modify trust.

`depositNetAmount(deposit)` returns integer minor units. `balanceDelta(previousSnapshot, deposit)`
returns `{ snapshot, contribution, delta }` without IO or mutation. Import both from
`@phala/pay-server/helpers`. Commit the returned snapshot and delta together in your own
transaction before acknowledging a webhook. Duplicate and reordered
snapshots converge through monotone statuses and cumulative deductions. Refund events retain
`status: "credited"`; unknown statuses, identity/valuation conflicts and impossible deductions
raise `LedgerSnapshotError`. These helpers provide no SQL adapter or authorization policy.

## Server helpers

Keyless pins, ledger, address, signature and sweep helpers are exported only from
`@phala/pay-server/helpers`, including for WebCrypto-capable non-Node runtimes. The root
`@phala/pay-server` entry exports the merchant client, its errors and types, and the generated API
types. Import offline functions and their types from the helpers entry:

```ts
import { constructEvent, flushTransactions, safeBatch, verifyQuoteAddress } from "@phala/pay-server/helpers";

// Your pins, configured on your server and never read from the service. The address is derived
// from your treasury, not the quote's: a mismatch throws AddressMismatchError, and in live mode a
// chain without a pinned treasury fails closed.
const pins = { account: "acct_…", factory: FACTORY, implementation: IMPLEMENTATION, treasuries: { 1: TREASURY } };
const expectedAddress = verifyQuoteAddress(pins, quote); // pass it to <Checkout expectedAddress>

// Standard Webhooks v1a (ed25519, WebCrypto: Node 20.3+, Deno, Bun, edge runtimes). Fails closed
// unless the signature verifies with a pinned key and the event is your account's in this mode.
// WEBHOOK_PUBLIC_KEYS: your account's keys in this mode, `whpk_…`, pinned from GET /v1/attestation.
const event = await constructEvent(rawBody, request.headers, WEBHOOK_PUBLIC_KEYS, {
  expectedAccount: "acct_…",
  expectedLivemode: false,
});

// Sweeping, offline: forwarders from GET /v1/forwarders?sweepable=<token>.
const calls = flushTransactions(forwarders, PHA);
const batchFile = safeBatch(1, TREASURY_SAFE, calls); // Safe Transaction Builder JSON
```

`verifyDepositAddress(pins, address)` checks every network of a deposit address the same way.
`quoteAddress`, `depositAddress`, `forwarderAddress`, and `depositAddressSalt`
recompute an address offline from a treasury you pass, as the Python SDK does.

## Development

```sh
pnpm install
pnpm run check   # typecheck, lint, unit tests, build
```

It is released with the service and the other SDKs
([CONTRIBUTING.md, "Releasing"](../../CONTRIBUTING.md#releasing)); its changes are in the top-level
[CHANGELOG.md](https://github.com/Phala-Network/phala-pay/blob/main/CHANGELOG.md), under "JS SDK".

## Requesting a quote check

`await pay.quotes.check(quoteId)` requests an immediate read-only discovery pass for an open,
unexpired quote's issued address. Quiet 202 receipt acknowledges the request only; keep normal
polling/webhook crediting. Checks permit three/quote/rolling day, 15-second address spacing and
a separate per-chain daily budget. Concurrent requests coalesce; exhaustion leaves normal scanning
running.

## Receipt helpers

`@phala/pay-server/helpers` exports `stripeReceiptInvoice(deposit, { customer, description? })`,
`stripeReceiptInvoiceItem(deposit, { invoice, customer })`, and
`stripeReceiptCreditNote(deposit, { invoice, previousRefunded, previousReversed })`.
They return typed plain Stripe parameters for a credited `Deposit` (`ReceiptDeposit` subset),
without a Stripe dependency. Invoices include transaction hashes, explorer links for known networks and live/test
metadata; credit notes cover new refund/reversal growth only (`null` for no growth). Amounts
always use the deposit currency. Use the official `stripe` library from a queue and persist one
invoice per deposit; see [the receipt flow and examples](../../docs/receipts.md).

`transactionUrl(chainId, txHash)` and `addressUrl(chainId, address)` are available from both
`@phala/pay-server` and `/helpers`, with the same explorers as `@phala/pay`; they return
`undefined` for an unknown chain or malformed hash/address.
