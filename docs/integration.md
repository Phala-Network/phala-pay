# Integration guide

How to take crypto payments in an app with Phala Pay, self-hosted crypto payments software. Each
section is one task; the [quickstart](quickstart.md) comes first, and rules, limits and tables are in the [integration reference](integration-reference.md).

You integrate with your own instance of Phala Pay ([self-hosting](self-hosting.md)), at its service URL,
written here as `https://api.phala-pay.example`. The **operator** is whoever runs the instance, and the
**merchant** whoever takes payments through an account on it: often one team is both, and an instance can
[serve multiple merchants](self-hosting.md#serve-multiple-merchants). Test in the instance's test mode or in the
[local sandbox](../deploy/sandbox/README.md).

The samples use the [Python](../sdk/python/README.md) and [Node](../sdk/js-server/README.md) SDKs.
Every step is plain HTTP and Ed25519, so another backend language can do the same from the
[API reference](https://phala-network.github.io/phala-pay/). Two complete backends to copy from:
[fastapi_app.py](../sdk/examples/fastapi_app.py), and the
[reference product](../deploy/product/reference_product) with holds and refunds.

**Contents:** [Set up](#set-up) · [Take a payment](#take-a-payment) ·
[Give a customer an address](#give-a-customer-an-address) · [Fulfill](#fulfill) · [Sweep](#sweep) ·
[Refund](#refund) · [Test](#test) · [Go-live checklist](#go-live-checklist) · [Operate](#operate) ·
[Where sections moved](#where-sections-moved)

<a id="quickstart"></a>

## Set up

`phala-pay setup` does this section for you, in test and in live mode ([quickstart](quickstart.md#2-set-up-your-account-and-treasury),
step 2). Read on to do a step by hand, or to change something later.

<a id="51-your-account-and-first-keys-done-by-the-operator"></a>

### Get your account

There is no signup and no dashboard. On your own instance you [create the
account](self-hosting.md#6-onboard-your-first-account) yourself. On an instance someone else runs,
send your operator your company's details and a security contact (name and email). After its due
diligence, the operator creates your account, `acct_…`, and sends the contact, over an encrypted
channel, your first test-mode secret key, the service URL, and the deployment's app id and compose
hash. Replace that key at once (`setup` does), so that no one at your operator holds a working one.

Live mode is the operator's decision. Enabling it returns your first live key, handed over the same
way; until then a live key answers `403 testmode_charges_only`. The key selects the mode, and each
mode has its own treasuries, payment settings, endpoints and webhook keys.

<a id="54-manage-and-roll-keys"></a>

### Manage API keys

Run your servers with a **restricted key**, `ppay_rk_…`, which holds only the permissions it was
created with. Keep the **secret key**, `ppay_sk_…`, offline: only it manages keys, treasuries,
endpoints, webhook keys and settings, so a leaked server key cannot redirect your payments. A checkout
server needs:

```python
runtime = pay.api_keys.create(name="checkout server", permissions=[
    "quotes.write", "deposit_addresses.write", "deposits.read", "events.read", "refunds.read",
    "account.read",  # GET /v1/config
])
```

Grant `refunds.write` only to the internal admin that requests refunds. The reference lists
[every permission](integration-reference.md#api-keys).

- **Planned rotation:** roll with an overlap, `pay.api_keys.roll(id, expires_in=86400)`, deploy the
  new key, and let the old one expire.
- **Leaked restricted key:** roll it with the offline secret key, which revokes it at once
  (`expires_in=0`, the default). A restricted key can neither roll nor revoke a key.
- **Leaked secret key:** roll it with `expires_in=3600`, then revoke it with the new key. A key that rolls
  itself keeps working for at least an hour. If the roll's response is lost, a retry with the same
  `Idempotency-Key` returns the new key's id without its secret: roll that new key with the old one.
- **Every key lost, or an attacker who rolls too:** ask your operator from the recorded contact. They
  verify the request and issue a recovery key
  ([runbook](../deploy/runbooks/api-key-compromise.md)).

Every key change is an `api_key.*` event to all your endpoints. Treat one you did not make as a leak.

<a id="16-treasuries"></a>

### Set your treasury

Your treasury is the only address your deposit addresses can pay: one per chain and mode, an EOA or a
Safe deployed on that chain. You set it by signing an EIP-4361 (Sign-In with Ethereum) message, which
proves that you control it. The operator has no call to set it. An operator that issued itself a key
of your account could prove a treasury of its own for addresses made later, which is why your server
[pins yours](#pin-what-you-trust) and the SDKs refuse any other.

```python
challenge = pay.treasuries.challenge(chain_id=11155111, address=TREASURY)
# Sign challenge.message exactly as returned: an EOA within 10 minutes, a Safe within 24 hours.
pay.treasuries.create(chain_id=11155111, message=challenge.message, signature=signature)
```

- **EOA:** sign with `personal_sign`, for example `cast wallet sign "$MESSAGE"`.
- **When it applies:** a chain's first treasury, and any test-mode change, at once. A later live
  change is `pending` for 48 hours; every endpoint of the mode gets `treasury.created` at once,
  whatever it subscribes to. Cancel a change you did not request with
  `POST /v1/treasuries/{id}/cancel`, and roll your keys. One change waits per chain.
- **After a change,** new quotes and the chain's network of each deposit address pay the new treasury.
  Every address issued before keeps paying the old one for good: those payments are still credited and
  their refunds are paid from the old treasury, so keep control of it. Update your pins when
  `treasury.updated` arrives, not before.
- **Compromised treasury:** `pay.treasuries.pause(id)` stops crediting every deposit to addresses that
  pay it. New payments there stay `pending`, so you do not credit funds a thief can sweep; `resume`
  credits them. Your resume does not lift a pause the operator set
  ([runbook](../deploy/runbooks/treasury-credit-pause.md)).
- The address is screened for sanctions when you set it, when a pending change is due, and every day.
  A listed treasury pauses your account's quotes and crediting until the operator reviews it with you.

#### Safe treasuries

The Safe must be deployed on the chain at its `finalized` block (about 15 minutes on Ethereum), with
the default `CompatibilityFallbackHandler` (v1.3.0 and later). Counterfactual Safes and ERC-6492
signatures are refused. The service calls the Safe's EIP-1271 `isValidSignature` with the message's
EIP-191 hash, on two RPC providers at the current `finalized` block; `503` means that they could not
answer: retry. The handler checks the owners' signatures of the
EIP-712 `SafeMessage` that wraps that hash, so owners sign the challenge as a **Safe message**, never
with `personal_sign`. Safe's Protocol Kit does this for a string message
([Safe docs](https://docs.safe.global/sdk/protocol-kit/guides/signatures/messages)):

```typescript
import Safe, { hashSafeMessage, SigningMethod } from '@safe-global/protocol-kit'

let protocolKit = await Safe.init({ provider: RPC_URL, signer: OWNER_1_KEY, safeAddress: SAFE_ADDRESS })
let safeMessage = protocolKit.createMessage(challenge.message) // unchanged
safeMessage = await protocolKit.signMessage(safeMessage, SigningMethod.ETH_SIGN_TYPED_DATA_V4)
// Up to the threshold, each further owner signs the same object:
protocolKit = await protocolKit.connect({ provider: RPC_URL, signer: OWNER_2_KEY })
safeMessage = await protocolKit.signMessage(safeMessage, SigningMethod.ETH_SIGN_TYPED_DATA_V4)

const signature = safeMessage.encodedSignatures() // submit this
await protocolKit.isValidSignature(hashSafeMessage(challenge.message), signature) // true
```

- **Owners in different places:** one owner proposes the message with API Kit,
  `apiKit.addMessage(SAFE_ADDRESS, {message: challenge.message, signature:
  buildSignatureBytes([ownSignature])})`. The others add theirs with
  `apiKit.addMessageSignature(safeMessageHash, …)`, where `safeMessageHash =
  await protocolKit.getSafeMessageHash(hashSafeMessage(challenge.message))`, or in Safe{Wallet} at
  `https://app.safe.global/transactions/messages?safe=<prefix>:<Safe>`. At the threshold, submit
  `(await apiKit.getMessage(safeMessageHash)).preparedSignature`.
- **On chain instead:** the owners execute a Safe transaction with `operation: DelegateCall` to the
  Safe's `SignMessageLib`, calling `signMessage(hashSafeMessage(challenge.message))`. Submit the
  signature `0x` once that transaction is at `finalized`, within the challenge's 24 hours.

With `phala-pay setup`, pass the result as `--signature CHAIN:HEX`.

### Choose what you accept

A new account accepts nothing. List your chains and assets, per mode, with the secret key:

```python
pay.payment_settings.update(chains=[
    {"chain_id": 11155111, "assets": [{"asset": "usdc"}, {"asset": "usdt"}]},
    {"chain_id": 84532, "confirmations": "safe", "assets": [{"asset": "usdc", "min_amount": 500}]},
])
```

`chains` replaces the whole list. A term you leave out follows the operator's default. The response's
`available` shows every chain and asset with its defaults and bounds
([all terms](integration-reference.md#payment-settings)).

If you sell what you cannot take back, such as withdrawable balances or gift cards, set
`"confirmations": "finalized"`: a credit before finality can still be reversed.

<a id="53-pin-your-accounts-webhook-keys"></a>

### Pin what you trust

Pins are the values your server checks the service against. They come from your own records and from
verified attestation, never from an ordinary API response: a compromised service could return an
attacker's treasury together with that treasury's valid address. `PHALA_PAY_PINS` holds the service
origin, your account and mode, the forwarder factory and implementation, **your own treasury on each
chain**, and the webhook public keys. The SDKs recompute every address and check every event from
them, and refuse anything a pin is missing for. `phala-pay setup` writes them; `encode_pins` (Python)
and `encodePins` (Node) encode them by hand.

The service signs your webhooks with a key of your account and mode, derived inside its confidential
VM. You hold only the public key, so nothing you store can forge a credit. To verify the key yourself,
from a clone of this repository:

```sh
export TOPUP_ORIGIN=https://api.phala-pay.example NONCE="$(openssl rand -hex 32)"
curl -fsS -H "Authorization: Bearer $PHALA_PAY_SECRET_KEY" \
  "$TOPUP_ORIGIN/v1/attestation?nonce=$NONCE" > attestation.json
# The official dstack verifier, pinned by digest (Docker): quote, TCB, event log, OS image.
jq '{quote: null, attestation: .tdx_quote}' attestation.json |
  deploy/dstack-verifier.sh > verification.json
# APP_ID and COMPOSE_HASH come from your operator, and the approved OS image from the verifier's own
# pin; never from the response.
jq -e --arg app "$APP_ID" --arg compose "$COMPOSE_HASH" \
  --arg os "$(sed -n 's/^os_hash=//p' deploy/dstack-verifier.sh)" \
  --arg report_data "$(jq -r '.report_data' attestation.json)" '
  .is_valid == true and .details.tcb_status == "UpToDate"
  and .details.app_info.os_image_hash == $os
  and .details.app_info.app_id == $app and .details.app_info.compose_hash == $compose
  and .details.report_data == $report_data + ("0" * 64)' verification.json
```

Then check that `report_data` binds your nonce, account, mode and keys. This step alone is worthless:
it proves only that the response is consistent with itself.

```python
import json, os
from phala_pay import verify_attestation_binding
from phala_pay.models import AttestationResponse

response = AttestationResponse.from_dict(json.load(open("attestation.json")))
verify_attestation_binding(  # raises AttestationError
    response, bytes.fromhex(os.environ["NONCE"]),
    expected_account="acct_…", expected_livemode=False,
)
print([key.public_key for key in response.webhook_keys])  # whpk_…, current first: pin them
```

**Roll a webhook key** with `pay.account.roll_webhook_key(expires_in=…)`. The next version signs every
delivery, and the old one signs beside it for 48 hours (the default) to 7 days in live mode; test mode
also accepts `0`. The roll is announced as `account.updated`, signed by the retiring key too. Verify
the new key from attestation, pin it next to the old one, restart your receivers, and drop the old one
once it expires. Treat a roll you did not make as a leaked key.

<a id="511-webhook-endpoints-and-events"></a>

### Register your webhook endpoint

```python
endpoint = pay.webhook_endpoints.create(
    url="https://shop.example/webhooks/phala-pay",
    enabled_events=["deposit.credited", "deposit.refunded", "deposit.reversed", "deposit.rejected"],
)
pay.webhook_endpoints.test(endpoint.id)  # sends a signed webhook_endpoint.test
```

The URL is `https` on port 443; test mode also takes `http` on port 80. Your server must have a public
address. On your own machine, use [`phala-pay listen`](#test) instead.

<a id="1-quotes"></a>
<a id="12-creating-and-showing-a-quote"></a>

## Take a payment

A **quote** is for a known price: the customer sees an exact token amount at a locked rate, for a
limited time, like a PaymentIntent in Stripe. For top-ups of any amount, or payers who send from an
exchange, use a [deposit address](#give-a-customer-an-address). [How Phala Pay works](overview.md)
explains the model.

```mermaid
sequenceDiagram
    autonumber
    actor Payer
    participant UI as Web app
    participant BE as Backend
    participant PP as Phala Pay
    participant ETH as Ethereum
    Payer->>UI: top up $25
    UI->>BE: create top-up
    BE->>PP: POST /v1/quotes
    PP-->>BE: the quote
    BE-->>UI: client_secret
    UI->>PP: poll the quote (client_secret)
    Payer->>ETH: pay the exact amount
    PP-->>UI: payment seen, confirming
    Note over PP,ETH: after the required confirmations, both RPC providers agree
    PP->>BE: deposit.credited
    Note right of BE: verify the signature, apply the deposit snapshot
    BE-->>PP: 2xx
    PP-->>UI: credited
    Note over PP,ETH: watched until final
    opt Dropped before finality (rare)
        PP->>BE: deposit.reversed
    end
    BE->>ETH: flush to your treasury
    Note right of PP: a finalized Flushed event marks the deposit swept
    opt Refund (your staff)
        BE->>PP: POST /v1/refunds
        BE->>ETH: pay it from your treasury
        BE->>PP: mark_paid
        PP->>BE: deposit.refunded
    end
```

### Create the quote on your server

```python
quote = pay.quotes.create(
    client_reference_id=team.id,  # your customer's id; the credit names it
    amount=2500,  # US cents
    chain_id=body.chain_id, asset=body.asset,
    idempotency_key=body.idempotency_key,  # from the payment element
    metadata={"order_id": order.id},
)
return pay.checkout_params(quote)  # clientSecret, expectedAddress, apiBase
```

- Offer what `pay.config.retrieve()` lists, instead of hardcoding it: the assets you accept on chains
  where you have a treasury, with their limits, typical credit times and your caps.
- Use the payment element's idempotency key, not an order id. The element makes a new key for each
  quote the payer asks for, and repeats it only to retry a lost response. A repeat within 24 hours
  returns the same quote, with its `client_secret`, which no other response carries.
- The SDK has recomputed the quote's address from your pins, and raises `AddressMismatchError` for one
  you could not have derived. Without an SDK, do the same: see
  [address derivation](integration-reference.md#address-derivation).
- A quote is an instruction at a locked price, not a guarantee of payment in full. **An order is paid
  only when a `credited` deposit names its quote:** screening can still reject a deposit that completed
  one. Wait until the deposit is `final` before you deliver what you cannot take back. Every other
  payment follows the [payment outcomes](integration-reference.md#payment-outcomes), most at the market
  price for what arrived.
- When the customer switches token, cancel the old quote with `pay.quotes.cancel(id)` before you create
  the next, and hide its address.

Map a refused creation (`ApiError.code`) to your own words, never the service's message:

| `code` | Tell the customer |
|---|---|
| `amount_too_small` | The minimum top-up is `min_amount`, or the token's `min_deposit_atomic` where that is worth more. |
| `amount_too_large` | The amount is above the maximum for one payment; split it. |
| `exposure_cap_exceeded` | Too many unpaid quotes are open; pay one, wait, or enter a smaller amount. |
| `paused`, `chain_frozen` | Crypto top-ups are temporarily unavailable. |
| `price_unavailable`, `unavailable`, `service_restoring`, `rate_limit`, `customer_rate_limit` | Try again in a minute (`Retry-After` says when). |

### Show the checkout

`<PaymentElement>` offers your tokens and networks, calls your `createQuote` when the payer submits,
and then shows that quote: a browser wallet, a QR code and manual details, with live status. The
[quickstart](quickstart.md) has the component. For a quote you already created, use
`<Checkout clientSecret expectedAddress apiBase>` alone; without React,
[`@phala/pay`](../sdk/js/README.md#without-react) gives the same status.

- Give the `client_secret` only to the paying customer's page, and do not log it. It reads the quote's
  public view without an API key.
- `expectedAddress` is the address your backend recomputed. The checkout shows nothing to pay when the
  quote names another.
- `onSuccess` is for display. Credit from the webhook, never from the browser.
- **Resume after a reload:** keep the client secret and `onChange`'s `txHash` in the browser until the
  status is final, and pass both back to `<Checkout>`, so that a payer who closed the tab does not pay
  twice.
- **Avoid a second payment:** hide your own "new payment" control while `onChange` reports `inFlight`,
  and say beside it not to pay again after paying. Match credits by the deposit in your webhook, not by
  the browser's hash.
- Tell a waiting payer that the credit arrives on its own after about `typical_credit_seconds` and that
  they can close the page.

The [`@phala/pay` README](../sdk/js/README.md) covers every status, a payment that is not seen before
the quote closes, your own submit button and wallet connection, and
[theming](../sdk/js/README.md#appearance).

<a id="15-deposit-addresses"></a>

## Give a customer an address

A deposit address is the customer's own, for all the tokens and networks you accept. It never expires,
and eligible transfers are credited at the market price after confirmation unless they complete a
quote at its locked price. Both send the same `deposit.credited` webhook.

```python
address = pay.deposit_addresses.create(client_reference_id="team-42",
                                       metadata={"team_id": "team-42"})
```

Call it whenever the page opens: it returns the customer's active address with a new `client_secret`,
issues it the first time, and adds networks supported since. The SDK checks every network against your
pins. Pass `address`, `networks` and `client_secret` to the page:

```tsx
<DepositAddress depositAddress={{ address, networks }} clientSecret={clientSecret}
  apiBase="https://api.phala-pay.example" />
```

- **One address or several.** Where your treasury is the same on every chain, so is the address, and
  the top-level `address` holds it. Otherwise that is `null`: show each network's own
  `networks[].address`, never one address for all.
- **Show only what is listed:** the networks in `networks`, the tokens in their `assets`. An unlisted
  token is not credited. Funds sent on an unlisted network are not seen; contact the operator.
- **State the limits.** `min_amount` (cents) and `min_deposit_atomic` both apply, and
  `max_deposit_atomic` caps one transfer. Example: "Send at least $5.00 and up to 10,100 USDC per
  transfer on Base. Other tokens and networks aren't credited. Credited at the market rate after
  confirmation." When a limit is missing, state none, and never promise credit for any amount.
- **Do not promise a time.** A payer who sends from an exchange gives the page no transaction hash, so
  the payment waits for [discovery](integration-reference.md#timing-and-discovery): about five minutes
  for an address in recent use, up to about 70 for one that has been idle.
- **Rotate** an exposed address with `pay.deposit_addresses.rotate(id)`. The retired one is still
  credited: stop showing it, but never call a payment to it lost.
- When your treasury on a chain changes, that network's address changes and the others stay.

`<DepositAddress>` renders this copy and shows payments as they arrive
([props](../sdk/js/README.md#a-customers-deposit-address)). Limits on issuing are in the
[reference](integration-reference.md#deposit-addresses).

<a id="2-webhooks-and-fulfillment"></a>
<a id="22-the-fulfillment-function"></a>
<a id="23-obligations"></a>
<a id="the-balance-rule-and-event-ordering"></a>

## Fulfill

You own the balance. The service tells you about each deposit with signed `deposit.*` events; each
carries the whole deposit as it was then. Do not act on the event's type or its order of arrival:
merge the snapshot and move the balance by the change.

**A deposit nets to `amount - amount_refunded - amount_reversed` cents while it is `credited`, and to
zero while it is `pending`, `rejected` or `reversed`.** `balance_delta` (Python) and `balanceDelta`
(Node) apply that rule. Store the returned snapshot and the balance in one transaction that locks the
deposit's row:

```python
@app.post("/webhooks/phala-pay")
async def webhook(request: Request) -> Response:
    body = await request.body()  # the raw bytes, before any JSON parsing
    try:
        event = pay.webhooks.construct_event(body, request.headers)
    except SignatureVerificationError:
        return Response(status_code=400)
    with db.transaction():
        deliveries.keep(event.id, body, request.headers)  # the first of each id, whatever its type
        if isinstance(deposit := event.data.object, Deposit):  # acknowledge any other event
            row = deposits.lock_or_insert(deposit.id)  # before reading; one delivery at a time
            try:
                change = balance_delta(row.snapshot, deposit)
            except LedgerSnapshotError as error:
                alert(event.id, error)  # keep the first credit
            else:
                row.save(change.snapshot)
                ledger.credit(deposit.client_reference_id, change.delta)
    return Response(status_code=200)  # only after the commit
```

[fastapi_app.py](../sdk/examples/fastapi_app.py) is this on SQLite, with tests of partial refunds,
reversals and deliveries out of order. The merge gives the same balance in any order, and a repeat
changes nothing: a `deposit.reversed` that arrives before `deposit.credited` leaves zero, and the late
credit then adds nothing.

Your receiver must:

1. **Verify** the signature over the raw body, and that the event is your account's in your mode.
   `construct_event` does both. Answer `400` otherwise.
2. **Credit once per deposit id** (`dep_…`), under a unique index. Deliveries repeat, and can be
   concurrent.
3. **Answer `2xx` only after the commit,** within 20 seconds. Send emails from a queue. Any other
   answer is retried until one succeeds, except `410 Gone`, which disables the endpoint. Only a
   `webhook_endpoint.test` stops after eight attempts.
4. **Refuse by holding,** never by failing the delivery (below).
5. **Keep the first credit** when the SDK raises `LedgerSnapshotError`, for example because the same
   deposit names another amount: change nothing, answer `2xx`, and report it to the operator. Only a
   service restored from backup reprices a deposit, and only one whose delivery you did not give the
   operator.
6. **Keep each delivery as received,** also one you do not apply, once per `webhook-id`: the raw body bytes and the three
   `webhook-*` headers, in the transaction that applies it. After a
   [restore](#after-a-service-restore), only the service's own signature proves a credit.

Ignore event types and fields you do not know. The [events](integration-reference.md#events) and
[delivery rules](integration-reference.md#webhook-delivery) are in the reference.

Optional hardening: fetch `GET /v1/deposits/{id}` and compare before you credit; verify the transfer on
your own node at finality; hold large credits for review. None is needed for correctness: as with a
card processor, the service's signature authorizes the credit.

<a id="24-refusing-a-credit"></a>

### Refuse a credit

The service never asks whether you accept a deposit. To refuse one (an unknown, closed or suspended
customer, or your own caps), record it as held, do not apply it, and answer `2xx`. Later your staff
[refund it](#refund). To stop new quotes and addresses for everyone, use
`pay.account.pause_quotes()`; payments to existing addresses are still credited. Only the operator can
hold one customer's crediting.

<a id="promotions-are-your-own-logic"></a>

### Add a promotion

Phala Pay reports each deposit's exact value and has no promotion setting. Fix the bonus rate on the
order when you credit, keep the bonus as a ledger line of its own, and bring it, in the same
transaction, to its share of what the deposit nets to:

```python
bonus_target = change.contribution * bonus_bps // 10_000  # cents, rounded down
bonus_change = bonus_target - bonus_so_far  # one ledger line when non-zero
```

A partial refund then takes back its share of the bonus, and a reversal all of it.
[fulfillment.py](../deploy/product/reference_product/fulfillment.py) of the reference product does this.

To issue Stripe invoices for credited deposits, see [Receipts](receipts.md).

<a id="17-balance-sweeps-and-the-forwarder-export"></a>

## Sweep

Payments wait at their deposit addresses, which are forwarder contracts, until you sweep them. The
service cannot move them, and each can pay only its own treasury. You choose when, and pay the gas.

- `pay.balance.retrieve()`: what your forwarders hold per chain and token. `final_amount_atomic` is
  safe to sweep.
- `pay.forwarders.list(sweepable=TOKEN)`: the forwarders with a final balance of that token, never one
  that holds a deposit rejected as sanctioned.
- `pay.sweeps.list()`: finished sweeps, whoever sent them. A deposit is `swept` once a sweep after it
  moved its forwarder's balance.

```python
from phala_pay import flush_transactions, safe_batch, write_safe_batch

forwarders = list(pay.forwarders.list(chain_id=1, sweepable=PHA))
calls = flush_transactions(forwarders, PHA)  # one {to, data, value} per treasury and 200 forwarders
# An EOA, or any wallet: send each call as an ordinary transaction.
# A Safe: a batch file for its owners.
write_safe_batch("sweep.json", safe_batch(1, SAFE, calls, name="Phala Pay sweep"))
```

A Safe owner opens Safe{Wallet} > Apps > Transaction Builder, drags the file in and creates the batch;
the owners sign it as any transaction
([Safe help](https://help.safe.global/en/articles/40841-transaction-builder)). Node has the same
`flushTransactions` and `safeBatch` in `@phala/pay-server/helpers`.

`pay.export_account(directory)` writes every list to JSON files. Its `forwarders.json` keeps your funds
sweepable without Phala Pay: keep a copy.

<a id="3-refunds"></a>

## Refund

You pay every refund from your own treasury; the service records and verifies it. A refund is
irreversible, so make it a staff action in your internal admin, never a button for the customer. Start
it from the deposit id, so that a payment to a deleted account can be refunded too, and ask the payer
for an address they control: `from_address` may be an exchange.

```python
refund = pay.refunds.create(deposit="dep_…", destination_address="0x…",
                            metadata={"ticket": "T-1"}, idempotency_key="refund-T-1")
# Transfer exactly refund.amount_atomic of the token from refund.treasury, then:
pay.refunds.mark_paid(refund.id, transaction_hash="0x…")
```

1. **Request it.** `amount_atomic` defaults to what is not refunded yet. A pending refund reserves its
   amount. The deposit must be final, about 15 minutes after its block on Ethereum
   (`400 deposit_not_final` before). `400 deposit_not_refundable` means that it is smaller than the
   asset's `min_refund_atomic`, sanctioned, or neither credited nor rejected. The destination is screened
   too: `400 destination_sanctioned` needs another address, and `503 unavailable` a retry.
2. **Agree on capacity.** The operator limits how many refunds can be in verification at once and how
   many are attached per day, across all merchants. Ask before you pay a batch. An attachment that is
   refused with `422 refund_attachment_limit_exceeded` keeps its reservation: do not pay again.
3. **Pay it** from the refund's `treasury`, the one the deposit's address pays, even after you changed
   yours. A transfer from any other address does not count.
4. **Mark it paid.** When one transaction pays several refunds, pass `receipt_log_index`, the
   transfer's position in its transaction's receipt. Once the transaction is final, the refund is
   `succeeded` and `deposit.refunded` arrives, which [takes the credit back](#fulfill). A final
   transaction that does not pay it makes the refund `failed`: create a new one.

`pay.refunds.cancel(id)` cancels a refund that is not marked paid. After `mark_paid` it cannot be
canceled, since the transaction may still be mined. **While a refund is `pending`, never create or pay
another in its place,** however long it takes: contact your operator. If your wallet replaced the
transaction, supply the [replacement](integration-reference.md#refund-verification).

<a id="4-testing-and-go-live"></a>
<a id="42-testing-your-receiver"></a>

## Test

Two commands of the Python package work with a server in any language, in test mode only. They read the
`.env` that `setup` wrote:

```sh
uvx phala-pay@X.Y.Z trigger deposit.credited --quote qt_… --check \
  --forward-to http://localhost:3000/webhooks/phala-pay
uvx phala-pay@X.Y.Z listen --forward-to http://localhost:3000/webhooks/phala-pay
```

- `trigger` sends your server a signed event of a deposit that would pay the quote, without coins:
  `deposit.credited`, `deposit.refunded` (half of it) or `deposit.reversed`. The deposit does not exist
  in the service, so `GET /v1/deposits/{id}` answers `404`.
- `--check` also sends the event again, a copy signed by another key, and another account's event, and
  expects `2xx`, `2xx`, `400`, `400`. Look at your ledger too: exactly one credit.
- `listen` forwards your account's real test events, without an endpoint or a tunnel.

Both sign with the key in `.phala-pay/test.webhook-seed`, which `setup` pins in test mode only. Whoever
holds that file can forge test credits on a server that uses those pins. Never add it to live pins.

Then pay a test quote and a deposit address with test tokens, too little, too much and late as well,
sweep one and refund one. The [sandbox](../deploy/sandbox/README.md) plays these payments
automatically.

<a id="44-go-live-checklist"></a>

## Go-live checklist

- [ ] The operator has enabled live mode, and `phala-pay setup` has finished with the live key: the
      service verified, your live treasury proven on every chain you accept, live pins written.
- [ ] The live secret key is offline. Production servers run with a restricted key from your secret
      store, never in code or logs.
- [ ] Your live payment settings accept exactly the chains and assets you sell for, with
      `"confirmations": "finalized"` for anything you cannot take back.
- [ ] `phala-pay trigger --check` passes against the code you deploy, and the ledger holds one credit.
- [ ] Every `deposit.*` event is applied by the [balance rule](#fulfill), under a unique index on the
      deposit id and committed before `2xx`; tested with a partial refund, a reversal, and deliveries out
      of order.
- [ ] Refusals are recorded as holds, never answered `5xx`.
- [ ] Every delivery is kept as received, with its headers.
- [ ] The live webhook endpoint is registered and has received a test event.
- [ ] Addresses shown to payers come from the SDK or from your own recomputation, and reach
      `<Checkout>` as `expectedAddress`. The `client_secret` goes only to the paying customer's page.
- [ ] The page resumes a checkout after a reload, hides "new payment" while `inFlight`, and maps
      refusals to your own messages. The
      [architecture](architecture.md#customer-experience-obligations-product-ui) lists the copy for each
      state.
- [ ] A sweep path works: a wallet that sends the calls, or a batch file for the Safe's owners.
- [ ] Refunds work from your internal admin, by deposit id, also for held credits and unknown customers.
- [ ] You are alerted on `treasury.created`, other account events you did not cause, a growing
      `pending_deliveries`, signature failures (rate-limited: anyone can post to the URL), a
      `LedgerSnapshotError`, and held credits that wait for a refund.
- [ ] In test mode, one quote payment and one deposit address payment were credited end to end, one
      swept and one refunded.

## Operate

<a id="delivery-health"></a>

### Watch your deliveries

Only an answer of `410 Gone` disables an endpoint; any other failure builds a backlog of every event but
tests. Since there is no dashboard or email, poll `GET /v1/webhook_endpoints` from your monitoring: a
growing `pending_deliveries` or an old `oldest_pending_at` means that your endpoint fails, and
`last_attempt` has its last answer. Once it works, the backlog is delivered within the hour.
`pay.events.list(delivery_success=False)` lists what an endpoint has not received, and
`pay.events.resend(id, webhook_endpoint=…)` sends one again with the same id and body.

<a id="planned-upgrades-and-reconnecting"></a>

### Ride out a planned upgrade

An upgrade restarts the service's confidential VM; the outage seen on staging was about 160 seconds.
While it drains, writes answer `503 service_maintenance`, and nothing ran: retry with the same
`Idempotency-Key`. Payments made meanwhile are found after the restart, and webhooks are retried.

For backend work that can wait, let the SDK retry for up to five minutes:
`new PhalaPay({ apiKey, pins, upgradeTolerance: true })`, or `upgrade_tolerance=True` in Python, for the
client or for one call. When it gives up, keep the order's key for a later retry, and do not turn an
unknown outcome into a new payment. The React components keep their last view, say that they are
reconnecting, and resume on their own.

<a id="512-after-a-service-restore"></a>

### After a service restore

If the service's database is lost, it is restored from backup, which loses at most the last minute
before the loss (the **restore point**). The service then starts frozen: every request with an API key
answers `503 service_restoring`, and nothing is credited or delivered, until the operator has
reconciled it with you. Payments keep arriving at your addresses and are credited afterwards. The
operator asks you for your records since the restore point:

- **API keys** you revoked or rolled (the `key_…` id, or the prefix and last four characters): the
  restore made them valid again.
- **Treasuries:** the latest object of each one you received an event about, so that a canceled change
  stays canceled and a paused treasury stays paused.
- **Webhook endpoints** you deleted.
- **Deposit addresses and quotes** you received (`client_reference_id`, address, and `version` or
  `deposit_address_version`): the operator issues the same addresses again. Quote windows and prices are
  not restored; their payments are credited at the market price, unless a delivery you kept proves a
  credit.
- **Every `deposit.credited`, `deposit.rejected` and `deposit.reversed` delivery** you received, byte for
  byte with its three `webhook-*` headers. Each proves the outcome you were told of, which then stands.
  No other type is accepted.

So keep these from the start, and store a `client_secret` like a credential. What you cannot produce is
lost with the restore: a payment to a lost address is not found, and a spot credit is valued again.

After the freeze lifts, create again the keys and endpoints you made after the restore point, and put
your refunds in order:

- **Created before the restore point, marked paid after it:** the refund is `pending` again and still
  reserves its amount. Mark that same refund paid with the original transaction.
- **Created after it:** the refund is missing. Create it again and mark it paid with the original
  transaction; its `deposit.refunded` has a new event id.

Never pay again. `amount_refunded` is cumulative, so the [balance rule](#fulfill) takes nothing back
twice.

Then **send your complete payment settings**, even if unchanged. Until you do, they are `held`: nothing is
quoted, and new payments wait, neither credited nor rejected.

When the operator moves to a new app or KMS instead, your webhook keys and client secrets change and
your addresses do not. Verify the new app id and compose hash, then
[replace your pins](#pin-what-you-trust) as the operator coordinates.

## Where sections moved

Older links and texts name the sections of the former, single guide.

| Former section | Now |
|---|---|
| <a id="11-how-it-works"></a>1.1 How it works | [How Phala Pay works](overview.md), [Take a payment](#take-a-payment) |
| 1.2 Creating and showing a quote | [Take a payment](#take-a-payment), [Quotes](integration-reference.md#quotes) |
| <a id="13-payment-outcomes"></a>1.3 Payment outcomes | [Payment outcomes](integration-reference.md#payment-outcomes) |
| <a id="14-metadata"></a>1.4 Metadata | [Metadata](integration-reference.md#metadata) |
| 1.5 Deposit addresses | [Give a customer an address](#give-a-customer-an-address), [limits](integration-reference.md#deposit-addresses) |
| 1.6 Treasuries | [Set your treasury](#set-your-treasury) |
| 1.7 Balance, sweeps, and the forwarder export | [Sweep](#sweep) |
| <a id="18-confirmations-and-pausing"></a>1.8 Confirmations and pausing | [Confirmations and caps](integration-reference.md#confirmations-and-caps) |
| <a id="19-payment-settings"></a>1.9 Payment settings | [Choose what you accept](#choose-what-you-accept), [all terms](integration-reference.md#payment-settings) |
| <a id="transaction-hash-hints"></a><a id="on-demand-quote-checks"></a>Transaction-hash hints, on-demand quote checks | [Timing and discovery](integration-reference.md#timing-and-discovery) |
| 2 Webhooks and fulfillment, 2.2, 2.3 | [Fulfill](#fulfill) |
| <a id="21-the-event"></a>2.1 The event | [Events](integration-reference.md#events) |
| 2.4 Refusing a credit | [Refuse a credit](#refuse-a-credit) |
| <a id="25-phala-cloud-ledger-mapping"></a>2.5 Phala Cloud ledger mapping | [Architecture §11](architecture.md#11-fulfillment-webhook) |
| <a id="26-delivery-and-event-types"></a>2.6 Delivery and event types | [Webhook delivery](integration-reference.md#webhook-delivery), [Events](integration-reference.md#events) |
| <a id="27-receipts"></a>2.7 Receipts | [Receipts](receipts.md) |
| 3 Refunds | [Refund](#refund), [verification](integration-reference.md#refund-verification) |
| <a id="41-your-operators-service"></a><a id="43-test-mode"></a>4.1 to 4.3 Testing | [Test](#test) |
| 4.4 Go-live checklist | [Go-live checklist](#go-live-checklist) |
| <a id="5-reference"></a><a id="52-keys-and-modes"></a>5.1, 5.2 Keys and modes | [Get your account](#get-your-account), [API keys](integration-reference.md#api-keys) |
| 5.3 Pin your account's webhook keys | [Pin what you trust](#pin-what-you-trust) |
| 5.4 Manage and roll keys | [Manage API keys](#manage-api-keys) |
| <a id="55-authentication"></a><a id="56-idempotency-and-retries"></a><a id="58-errors"></a>5.5, 5.6, 5.8 Authentication, idempotency, errors | [Requests](integration-reference.md#requests) |
| <a id="57-endpoints"></a>5.7 Endpoints | [API reference](https://phala-network.github.io/phala-pay/) |
| <a id="59-versioning-and-deprecation"></a><a id="api"></a><a id="sdk"></a><a id="compatibility"></a>5.9 Versioning and deprecation | [Versioning](integration-reference.md#versioning), [compatibility](integration-reference.md#compatibility) |
| <a id="510-sdk-development"></a>5.10 SDK development | [CONTRIBUTING.md](../CONTRIBUTING.md#sdks) |
| 5.11 Webhook endpoints and events | [Register your webhook endpoint](#register-your-webhook-endpoint), [Webhook endpoints](integration-reference.md#webhook-endpoints) |
| 5.12 After a service restore | [After a service restore](#after-a-service-restore) |
