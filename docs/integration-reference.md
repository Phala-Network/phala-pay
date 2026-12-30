# Integration reference

The payment rules, tables and limits of Phala Pay, self-hosted crypto payments software, behind the
[integration guide](integration.md). Every endpoint, field, permission and error code is
in the [API reference](https://phala-network.github.io/phala-pay/), built from [openapi.json](../crates/topup/openapi.json); every SDK method and option is in the
[Python](../sdk/python/README.md) and [Node](../sdk/js-server/README.md) READMEs. The specification is
[architecture.md](architecture.md).

**Contents:** [Quotes](#quotes) · [Payment outcomes](#payment-outcomes) ·
[Timing and discovery](#timing-and-discovery) · [Confirmations and caps](#confirmations-and-caps) ·
[Deposit addresses](#deposit-addresses) · [Payment settings](#payment-settings) ·
[Metadata](#metadata) · [Address derivation](#address-derivation) · [Events](#events) ·
[Webhook delivery](#webhook-delivery) · [Webhook endpoints](#webhook-endpoints) ·
[Refund verification](#refund-verification) · [API keys](#api-keys) · [Requests](#requests) ·
[Versioning](#versioning)

## Quotes

- **Amounts.** `amount` is an integer in US cents. `amount_atomic` is the exact token amount to pay, in
  base units, rounded up to the asset's `quote_amount_decimals` so that the payer reads a short number:
  show exactly what is returned. The rounding is the payer's; the credit stays exactly `amount`.
- **Price.** A quote is priced at `spot / (1 + quote_spread_bps / 10 000)`. A payment credited at the
  market (spot) price carries no spread. Network and exchange fees are the payer's.
- **`amount` of a deposit is a valuation** in cents at the locked or spot price. Phala Pay converts
  nothing: you receive the tokens, and carry their price risk until you sell them.
- **Window.** The price holds for `(window_start, expires_at]`. One window is open per customer, chain
  and asset; a new quote closes the previous one, whose `replaced_by` names it. The first eligible
  transfer in the window to be confirmed completes the quote.
- **Status.** `open`, `complete`, `expired` or `canceled`. A quote stays `open` after `expires_at` until
  the finalized chain is covered beyond it, so that a payment mined in time is never reported as expired.
  Hide the address at `expires_at` anyway.
- **Cancel** ends the window and sets `cancel_requested_at`; `quote.canceled` follows once the chain is
  covered. A payment that was made in time still completes the quote. After a payment of the asset was
  received in the window, canceling is `400 quote_payment_received`.
- **Terms.** A quote keeps the terms it was issued with, in its `terms`, whatever you change later.
- **`payment`** shows a transfer once it is seen, for display only: `seen`, which a reorganization can
  undo, then `recorded`. `matches_quote` says whether it is credited at the quoted price. `deposit` is
  the deposit that completed the quote.
- **Caps.** Your open quotes are capped by number and credit, and by credit per customer
  (`max_open_quotes`, `max_open_amount_per_account`, `max_open_amount_per_customer` in
  `GET /v1/config`). A quote above a cap is `400 exposure_cap_exceeded`. A quote that expired or was canceled frees its share
  once the chain is covered past their window, about 70 minutes later.
- **Prices** are never stale: when no fresh one is available, or the day's price budget is spent,
  creating a quote is `503 price_unavailable`.
- **The payer's view,** `GET /v1/quotes/{id}?client_secret=…`, needs no API key, works from any origin
  and is rate-limited per quote. It names no account, deposit or transaction. Its `payment_status` is
  `none`, `seen`, `confirming`, `credited`, `rejected` or `reversed`, and `amount_credited` is what was
  credited. It follows only payments mined in the quote's window. A forged secret reads nothing (`404`).

## Payment outcomes

Bridge to your own wallet first, then send a signed ERC-20 transfer to the deposit address.
A direct bridge withdrawal delivered by Arbitrum system messages or Polygon state sync lacks
a user transaction nonce. Phala Pay records the funds in custody without creating a deposit,
credit, webhook or automatic refund. For manual recovery, give the operator the network,
destination address and destination transaction hash.

A deposit is `pending` from the required confirmation until it is valued and screened, or while it is
held; then `credited`, or `rejected` with a `rejection_reason`; and `reversed` if the payment is
replaced before finality. `final` turns true about 15 minutes after paying on Ethereum: a final deposit
is never reversed, and only a final one is refunded. `swept` says that its tokens reached your treasury.

**A deposit names a `quote` only when it completed it.** Its `price_source` is then `quote` and its
`amount` is the quote's, but it is paid only once it is `credited`. Any other payment has `quote: null`
and the `deposit_address` it reached; its `price_source` is `spot`, or `null` when it is rejected before
it is valued.

| Payment | Outcome |
|---|---|
| The quoted amount, within `quote_tolerance_bps`, mined in the window | Completes the quote: `credited` at exactly its `amount`, unless screening rejects it. |
| Too little or too much, beyond the tolerance | `credited` at spot for what arrived. The quote is not completed and later expires. Payments do not add up to one quote: offer a new quote for a shortfall. |
| Mined after `expires_at`, before the window, or after it closed | `credited` at spot. The quote expires separately; `quote.expired` can come before or after the credit. |
| A second payment, or one to a canceled quote's address | `credited` at spot. |
| A listed token within its limits, without a quote | `credited` at spot. |
| A token with a route that your payment settings do not accept | `rejected` (`asset_not_accepted`), [refundable](integration.md#refund) once final if at or above the refund minimum. The settings current when the payment is recorded decide; one that completes a quote is honored at the quote's terms. |
| Worth less than your `min_amount` | `rejected` (`below_minimum`). |
| Outside `min_deposit_atomic` to `max_deposit_atomic`, or more credit than can be represented | `rejected` (`out_of_bounds`, `out_of_range`). |
| From a sanctioned sender, also one that completed a quote | `rejected` (`sanctioned`), not refundable. |
| A token without a route, a zero amount, or less than the operator's guaranteed floor | No deposit and no webhook (below). |
| Replaced before finality: another transaction with the payer's nonce became final, or the transfer is gone at finality | `reversed`; `deposit.reversed` if you were told of the deposit. A quote it completed opens again. |
| Left the chain, with the payer's nonce unspent | Stays `credited` and not final, since it can still be included. It counts toward your [cap](#confirmations-and-caps), and the operator is alerted. |
| Included again in another block | The same deposit. |
| Made through a contract, and included again with another amount or recipient | The first deposit is `reversed`, and the final transfer is a **new deposit** with a new id: its `replaces` and the old one's `replaced_by` name each other. Their events come in any order; the balance rule nets both. |

**Transfers without a deposit.** Unsupported tokens, zero amounts and transfers below the guaranteed
floor appear neither in `GET /v1/deposits` nor in webhooks. The floor is the route's lowest minimum
across its versions, or, for stablecoins, the smallest possible quote payment when that is larger. The
tokens stay in the forwarder, count in your balance, and move with a sweep. For a mistaken transfer,
contact your operator with the payer's transaction hash: only its manual recovery procedure can return
it.

## Timing and discovery

| Payment | Found |
|---|---|
| The checkout's wallet submitted its hash | At once; credited after the confirmation, typically 30 seconds after paying on Ethereum and 7 on Base. |
| An open quote | Every 15 to 60 seconds, while the operator's daily budget for it lasts (none by default). |
| An address in recent use: a quote in the last 24 hours, or a deposit in the last 7 days | Within 5 minutes. |
| Any other address | Within about 70 minutes, by the hourly full scan. |

Add the confirmation to each. These hold while the RPC providers work and scanning is caught up.
`GET /v1/config` reports each chain's `typical_credit_seconds` and `typical_finality_seconds`.

**Submit a transaction hash** when you have your own wallet flow; `<Checkout>` does it itself. A hint
only speeds up discovery: it never binds a transaction to a quote or credits anything.

```ts
// Browser (@phala/pay): use the secret of the quote or deposit address.
await browser.submitTransaction(clientSecret, transactionHash);
await browser.submitTransaction(addressClientSecret, transactionHash, { chainId: 84532 });

// Server (@phala/pay-server): use the corresponding id.
await server.quotes.submitTransaction(quoteId, { transaction_hash: transactionHash });
await server.depositAddresses.submitTransaction(addressId, { transaction_hash: transactionHash, chain_id: 84532 });
```

Python has `pay.quotes.submit_transaction` and `pay.deposit_addresses.submit_transaction`. A quote takes
three hints in 24 hours, a deposit address 3 a minute and 10 a day.

**Ask for a check** when a payer reports a payment you have no hash for: `pay.checkQuote(clientSecret)`
in the browser, `pay.quotes.check(id)` on the server. Only an open, unexpired quote qualifies: three
checks in 24 hours, 15 seconds apart per address.

Both answer `202` with `"status": "received"`, also for an unknown object, a duplicate or a spent limit,
and work within an operator budget per day. Only an overloaded service refuses them, with a `503`. The answer says nothing about the payment:
keep polling, and credit from webhooks. What a hint or check misses, the scan finds.

## Confirmations and caps

- **Confirmation.** Each chain has a floor, by default two blocks on Ethereum (the payment's and one
  more) and 21 blocks of 200 ms on Base. OP Mainnet defaults to three blocks. The other
  [operator networks](self-hosting.md#adding-another-evm-network) require `finalized`.
  `confirmations` in your payment settings can only be stricter:
  from weaker to stricter, a depth such as `"12"`, `"safe"` (Base and OP Mainnet, about 5
  minutes), `"finalized"` (about 15 minutes on Ethereum). A payment waits for the settings it is bound
  to or the operator's current floor, whichever is stricter. A change applies to payments recorded after
  it; to hold those already recorded, pause crediting of the treasury.
- **Cap on credit before finality.** Your credited deposits that are not final are capped per mode at
  $1,000 by default (`max_unfinalized_credit`); the operator changes it on request. A deposit that would
  exceed the cap stays `pending` and is credited when it is final, or when others make room. Plan your
  waiting page for it.
- **Pauses.** `pay.account.pause_quotes()` stops new quotes, deposit addresses and networks in both
  modes; `resume_quotes()` lifts your own pause, not the operator's (`paused_scopes`). Payments to
  existing addresses are still credited.

## Deposit addresses

- An address has one version per rotation. A customer rotates at most 10 times an hour
  (`429 customer_rate_limit`); rotating a retired address is `400 deposit_address_retired`.
- By default, an account has at most 100 000 active addresses in live mode and 1 000 in test mode
  (`400 deposit_address_cap_exceeded`); ask the operator to raise it. The operator also limits all
  addresses ever issued per chain: at that limit, a first quote or a rotation is
  `422 address_capacity_reached`, which a retry does not solve.
- `networks` lists the chains and assets your payment settings accept when it is read. `min_amount`,
  `min_deposit_atomic` and `max_deposit_atomic` are current terms, not a promise for a later transfer.
  Convert atomic amounts with `decimals` in integers, never in floating point.
- `payments` lists the last 24 hours, newest first, at most 10. The customer's page reads the same with
  the `client_secret`. Each create or rotation issues a new secret, and the newest 10 stay valid.
- `GET /v1/deposits?deposit_address=da_…` lists the deposits that reached an address.
- A network is issued only on a chain where you have a treasury, and pays that treasury for good.

## Payment settings

Per mode, managed with the secret key; `account.read` lets a restricted key read them.

| Level | Terms |
|---|---|
| Account | `quote_creations_per_customer_per_minute` (1 to 60) |
| Chain | `confirmations`, stricter than the floor |
| Asset | `quote_ttl_seconds`, `quote_spread_bps`, `quote_tolerance_bps` (under and over), `min_amount` (cents), `min_deposit_atomic`, `max_deposit_atomic`, `min_refund_atomic` |

- A term that is absent or `null` follows the operator's default, and changes with it. `available` lists
  every chain and asset with its defaults and bounds; a value outside them is `400 parameter_invalid`
  with its exact `param`.
- A parameter you do not send is unchanged. `chains` replaces the whole list; `"chains": []` accepts
  nothing. The last write wins. Each change has a new `revision` and is announced as
  `payment_settings.updated`.
- A chain is offered only once you have a treasury on it (`available[].status`).
- A payment that completes a quote is credited on the quote's terms. Every other payment follows the
  settings current when it is recorded.
- An asset whose terms no longer fit together, after the operator tightened a bound, is
  `enabled: false`: it is neither offered nor credited until one of you changes it.
- After a [service restore](integration.md#after-a-service-restore), settings are `held` until you send
  them again.

## Metadata

Quotes, deposit addresses, deposits, refunds and webhook endpoints carry `metadata`, as
[Stripe](https://docs.stripe.com/api/metadata) objects do: up to 50 pairs of strings, keys of up to 40
characters without square brackets, values of up to 500. Phala Pay never reads it. **Do not store
sensitive information in it**: keep that in your database, and put its record id here.

- Set it on create, and update it on the object in any status. An update merges: a key set to `""` is
  removed, a key you do not send is kept, and `"metadata": ""` removes all.
- **A deposit starts with a copy of the metadata of the quote it completed, and otherwise of its deposit
  address.** So an order id on a quote reaches you only with the payment that completes it. Afterwards the
  copies are independent. A rotation carries an address's metadata to the next one.
- Reads with your API key and webhooks include it; the payer's view does not.
- A violation is `400 parameter_invalid` with `param` naming `metadata[key]` or `metadata`.

## Address derivation

The SDKs do this for every quote and active deposit address, from your pins. By hand: the salt is
`keccak256(abi.encode(account, livemode, client_reference_id, "deposit_address", version))`, with the
types `(string, bool, string, string, uint256)`, your `acct_…` id, and the address's `version` (a quote's
`deposit_address_version`). The address is the factory's `CREATE2` clone of the implementation over
**your pinned treasury** of the chain and that salt. The factory and implementation are in
[CONTRACTS.md](../deploy/CONTRACTS.md). Offline helpers: `phala_pay.deposit_address` in Python,
`verifyQuoteAddress` and `verifyDepositAddress` in `@phala/pay-server/helpers`.

Never check an address against the response's own `treasury`: a compromised service could return an
attacker's.

## Events

Events have the shape of [Stripe's](https://docs.stripe.com/api/events/object):

```json
{"id": "evt_26a20351ab10595a852f9c1aa0372d73", "object": "event", "account": "acct_…",
 "livemode": false, "type": "deposit.credited", "created": 1790409590,
 "actor": "system", "request": null,
 "data": {"object": {"id": "dep_3f1c2b9e6a8d5c479e210b7d4f6a8c13", "object": "deposit",
                     "client_reference_id": "team-42", "quote": "qt_…", "status": "credited",
                     "amount": 2500, "amount_refunded": 0, "amount_reversed": 0,
                     "currency": "usd", "price_source": "quote",
                     "metadata": {"order_id": "6735"}, "…": "…"}}}
```

- `data.object` is the object as it was when the event happened. It is never rendered again: every
  endpoint, retry and `GET /v1/events` returns the same. Fetch the object for its current state.
- `*.updated` events add `data.previous_attributes`: the changed fields with their former values.
- `actor` is the key (`key_…`), `admin` for the operator, or `system`. `request` names the API request
  that caused the event, or is `null`.
- A deposit's `amount_refunded` is the share of `amount` its succeeded refunds take back, rounded down,
  and all of it once fully refunded. `amount_reversed` is all of `amount` once reversed. Both are
  cumulative; a deposit has one or the other.
- Only `deposit.*` events move a balance.

| Type | When |
|---|---|
| `deposit.credited` | Confirmed, priced and screened. |
| `deposit.rejected` | Will not be credited; `rejection_reason` says why. |
| `deposit.reversed` | Replaced before finality; sent if you were told of the deposit. |
| `deposit.refunded` | A refund's transaction is final; one per refund. |
| `refund.created`, `refund.updated` | A refund was requested; it was marked paid, canceled, finished, or its metadata changed. |
| `refund.failed` | The final transaction does not pay the refund: create a new one. |
| `quote.expired` | The covered chain passed `expires_at` with the quote unpaid. |
| `quote.canceled` | A requested cancellation is complete. |
| `treasury.created`, `treasury.updated`, `treasury.canceled` | A treasury was proven, took effect, was replaced or paused, or its change was canceled. |
| `account.updated` | Live mode, a pause or restriction, or your webhook keys changed. |
| `payment_settings.updated` | Your settings changed or were confirmed again. |
| `api_key.created`, `api_key.updated`, `api_key.revoked` | A key was created, rolled or revoked. |
| `webhook_endpoint.created`, `webhook_endpoint.updated`, `webhook_endpoint.deleted` | An endpoint changed. |
| `webhook_endpoint.test` | You asked for it; sent to that endpoint only. |

`account.*`, `api_key.*`, `payment_settings.*`, `treasury.*` and `webhook_endpoint.*` (except `webhook_endpoint.test`) are
security notices: every enabled endpoint of the mode gets them, whatever its `enabled_events`.

## Webhook delivery

Deliveries follow [Standard Webhooks](https://www.standardwebhooks.com/) with its asymmetric `v1a`
scheme:

```text
webhook-id: evt_…                      the event's id, the same on every retry and resend
webhook-timestamp: 1790409600          of this attempt
webhook-signature: v1a,<base64 Ed25519 over "{webhook-id}.{webhook-timestamp}.{raw body}">
```

- Verify over the raw body bytes. During a key rotation the header holds several signatures separated by
  spaces: accept when one verifies. The SDKs allow five minutes of clock difference.
- Delivery is at least once and in no order. Deduplicate by `webhook-id`.
- While the endpoint is enabled, a timeout (20 seconds), redirect or other non-`2xx` response
  triggers a retry, except for `410 Gone` (below). The random delay has a ceiling that doubles
  from 30 seconds to 1 hour. A `429` or `503` with `Retry-After` waits at least that
  long, up to 1 hour. Only `webhook_endpoint.test` stops, after 8 attempts.
- A failing endpoint is probed one event at a time with the same backoff. After its first `2xx`
  the backlog follows. Once you have repaired it, send a test event: it goes out at once, and its `2xx` releases the
  backlog.
- `410 Gone` disables the endpoint (`disabled_reason: "gone"`), unless you changed its `url` meanwhile:
  the event is then retried at the new one. No other answer disables it.
- Deliveries never go to private, loopback, link-local or other addresses that are not publicly routable.

## Webhook endpoints

Up to 16 per mode, managed with the secret key, in the shape of
[Stripe's](https://docs.stripe.com/api/webhook_endpoints). `enabled_events` lists types, or `["*"]`.

- `disabled: true` stops an endpoint and its pending deliveries, `false` enables it again.
- A change is announced as `webhook_endpoint.updated` or `.deleted` to every enabled endpoint, and first
  to the changed one at its former URL. Treat a change you did not make like a leaked key.
- Undelivered events stay in `GET /v1/events`. After you enable an endpoint again, list what it missed
  with `created[gte]` and resend each.
- `GET /v1/events` is also your audit log: filter by `type` (or a group such as `deposit.*`), `types[]`
  (up to 20), `delivery_success` and `created`.

## Refund verification

- A matching transfer goes from the refund's `treasury` to its `destination_address`, for exactly
  `amount_atomic` of the deposit's token. A final transaction without one makes the refund `failed`, with
  a `failure_reason`, and releases its reservation.
- `receipt_log_index` is the transfer's position among the logs of its own transaction's receipt, from 0;
  not the block-wide `logIndex` that explorers show. Without it, any matching transfer counts.
- One transfer log pays one refund. Naming a log that another refund holds is
  `400 transfer_already_used`, and a refund whose only matching log another pending refund names waits
  until that one ends.
- Marking a refund paid again with the same transaction returns it; another transaction is
  `400 refund_unexpected_state`.
- The transaction is looked up within minutes at first, then less often, every six hours after a day. If
  neither provider has found it after 24 hours, the operator is alerted and the refund stays `pending`.
  Neither time nor a spent nonce proves that a transaction cannot pay anymore.

**A replaced transaction.** Call `mark_paid` again with the original `transaction_hash` and the
`replacement_transaction_hash`. The service checks, on both providers, that the replacement is final and
has the original's sender and nonce:

- If the replacement pays the refund, as a wallet's speed-up does, the refund becomes `succeeded` with the
  replacement as its `transaction_hash`. Repeating `mark_paid` with either hash returns it.
- If it does not, the refund becomes `failed` with `transaction_dropped`, and you can create a new one.
- Anything unknown or disputed keeps the reservation. If the providers no longer know the original, also
  pass `original_signed_transaction`, its signed bytes (`0x…`), whose hash must be the original's.
- One replacement is checked at most eight times. After that and 24 hours, submit it or another one again
  with a new `Idempotency-Key`, at most once in 24 hours.

The operator's limits on refunds in verification cover all merchants and both modes, with a further cap
per account (one by default). Repeating an attachment or adding its replacement uses no further quota.

## API keys

`ppay_{sk|rk}_{test|live}_`, 43 random base62 characters, and a 6-character checksum, so that a mistyped
key is refused at once and secret scanners recognize a leaked one. The service stores only a hash and
shows a key once.

Permissions of a restricted key: `account.read`, `api_keys.read`, `quotes.read`, `quotes.write`,
`deposit_addresses.read`, `deposit_addresses.write`, `deposits.read`, `deposits.write` (metadata),
`refunds.read`, `refunds.write`, `events.read`, `endpoints.read`, `treasury.read`, `sweeps.read`,
`forwarders.read`. A `write` includes its `read`. No other permission can be granted.

A rolled key keeps working for `expires_in` seconds, up to 7 days; `0`, the default, revokes it at once.
A key that rolls itself needs at least 3600. The last secret key of a mode that does not
expire cannot be revoked.

## Requests

- **Authentication:** `Authorization: Bearer ppay_rk_…`. The key selects the account and mode; objects of
  others answer `404`.
- **Rate limits:** 100 requests a second per account in live mode and 25 in test mode, with a
  shared limit of 500 a second across test accounts. A `429` says when to retry in `Retry-After`.
- **Request ids:** every response has a `Request-Id`; quote it to support.
- **Idempotency:** every `POST` but transaction hints and checks accepts an `Idempotency-Key` of up to
  255 characters, kept for 24 hours per account and mode. Once a request has started, its outcome is saved, an error included, and a repeat
  returns it with `Idempotent-Replayed: true`. A request that was refused before it started
  (authentication, permissions, validation, `429`, `503`) runs again. A replayed key creation or roll has no
  `secret`.
- **Errors** have Stripe's shape: an `error` object with `type`, `code`, `message`, `param` and `doc_url`. Branch on
  `code`; messages change. `400` cannot succeed as sent, or in the object's current state. `409` is only
  `idempotency_key_in_use`.
- **Retry** transport errors, `429`, `500`, `502` to `504` and `409` with the same key and backoff, as
  the SDKs do; a replayed error is final. The same key with another body is
  `400 idempotency_key_reused`.

## Versioning

The service, the Python package and the three JavaScript packages share one version and are released
together. A minor release may break the API (under the same `/v1`) or the SDKs without a deprecation
window; a patch release only fixes or adds. Any release may add fields, error codes and
event types, so ignore what you do not know. [CHANGELOG.md](../CHANGELOG.md) marks what is **Breaking**;
your operator tells your contact when it deploys a new minor release.

### Compatibility

Use the SDK version that equals your operator's service version, `info.version` of its
`GET /openapi.json`, and pin it exactly. No other pairing is supported: upgrade the SDKs when your
operator upgrades the service.
