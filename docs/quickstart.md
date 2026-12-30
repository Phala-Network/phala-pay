# Quickstart

Phala Pay is self-hosted crypto payments software: you run your own instance, and your app takes USDC,
USDT and other ERC-20 tokens through it. Five steps lead from nothing to live payments, on Node or
Python:

1. [Deploy your instance](#1-deploy-your-instance) on your own Phala Cloud workspace.
2. [Set up your account and treasury](#2-set-up-your-account-and-treasury).
3. [Add checkout and the webhook](#3-add-checkout-and-the-webhook) to your app.
4. [Credit a test payment](#4-credit-a-test-payment), without coins.
5. [Go live](#5-go-live).

To try steps 3 and 4 on your own machine first, without an account or coins, use the
[local sandbox](../deploy/sandbox/README.md#integrate-an-app-against-it).

## What you need

- a [Phala Cloud](https://cloud.phala.com) workspace, and an S3-compatible bucket with a read-write token
  for the encrypted backups;
- an API key each from Ankr and Infura, the two RPC providers of the settings the deploy writes;
- a wallet or a Safe to be your treasury, and a domain for the API;
- on your machine: bash 4.4, `curl`, `tar`, `jq`, `sha256sum`, Docker, Node.js 22, npm and
  [uv](https://docs.astral.sh/uv/).

**What waits on someone else:** your DNS records, in step 1; whoever holds the treasury, who signs a
message in step 2 (a wallet within 10 minutes, a Safe's owners within 24 hours); and in step 5, your own
sign-off of the limits.

## 1. Deploy your instance

This deploys the latest [release](https://github.com/Phala-Network/phala-pay/releases) to
your Phala Cloud workspace:

```sh
curl -fsSL https://pay.phala.com/deploy.sh | bash
```

It asks for a name, your domain, the backup location and the RPC keys, and makes your admin key. Give it
your domain for an instance you will keep. Without one it is the **quick start**: an instance to try, at
Phala Cloud's own address, with test routes only and no upgrades.

**Result:** `Phala Pay v… is provisioned.`, with the CVM id, the app id, the URL, and the DNS records to create.
On your own domain, create the records, commit the settings it wrote to your environment repository, and run
its first [Deploy `upgrade`](self-hosting.md#4-release-and-provision). The instance is ready once
`https://<your domain>/healthz` answers and you have
[verified its attestation](self-hosting.md#5-verify-the-attestation). The
[self-hosting guide](self-hosting.md) has every option, and how to check the script before you run it.

## 2. Set up your account and treasury

With the admin key, [create your first account](self-hosting.md#6-onboard-your-first-account).
**Result:** the account's id, `acct_…`, and its first test key, shown only once.

Then prove your treasury, the only address your payments can go to, and choose what you accept.
Where a command here says `X.Y.Z`, use your instance's [version](integration-reference.md#compatibility):

```sh
uvx phala-pay@X.Y.Z setup --api-base https://… --app-id … --compose-hash … \
  --treasury 11155111:0x… --accept 11155111:usdc
```

Paste the key at the prompt, sign the message it saves with your treasury, and run the same command
again with `--signature 11155111:0x…` if you did not paste the signature at the prompt.
**Result:** `.env` holds your server's own key and pins, `PHALA_PAY_API_KEY` and `PHALA_PAY_PINS`. Keep
`.env` and `.phala-pay/`, which holds your administration key, out of Git.

More than one product, brand, team or merchant? Give each an account of its own:
[Serve multiple merchants](self-hosting.md#serve-multiple-merchants).

## 3. Add checkout and the webhook

**The server**, with its ledger in memory ([a durable one](integration.md#fulfill)). For Node, save the following
as `server.mjs` and run it with Node 20.6 or later (`--env-file`):
`npm install express @phala/pay-server@X.Y.Z`, then `node --env-file=.env server.mjs`.

```js
// The quickstart's server (docs/quickstart.md). Its ledger is in memory: use your database.
import express from "express";
import { PhalaPay, SignatureVerificationError } from "@phala/pay-server";
import { balanceDelta } from "@phala/pay-server/helpers";

const pay = PhalaPay.fromEnv(); // PHALA_PAY_API_KEY and PHALA_PAY_PINS
const deposits = new Map(); // deposit id: the snapshot last applied
const balances = new Map(); // customer id: US cents
const app = express();

app.get("/payment-options", async (_req, res) => res.json((await pay.config.retrieve()).assets));

app.post("/topups", express.json(), async (req, res) => {
  const { chain_id, asset, idempotency_key: idempotencyKey } = req.body;
  const customer = "team-42"; // the signed-in customer's id, from your session
  const quote = await pay.quotes.create(
    { client_reference_id: customer, amount: 2500, currency: "usd", chain_id, asset },
    { idempotencyKey },
  );
  console.log(`created ${quote.id}`);
  res.json(pay.checkoutParams(quote));
});

app.post("/webhooks/phala-pay", express.raw({ type: "*/*" }), async (req, res) => {
  const { deposit } = await pay.webhooks.constructEvent(req.body, req.headers);
  if (deposit) {
    const customer = deposit.client_reference_id;
    const { snapshot, delta } = balanceDelta(deposits.get(deposit.id) ?? null, deposit);
    deposits.set(deposit.id, snapshot); // with the balance, in one transaction
    balances.set(customer, (balances.get(customer) ?? 0) + delta);
    console.log(`${customer}: ${delta} cents, balance ${balances.get(customer)}`);
  }
  res.sendStatus(200);
});

app.use((error, _req, res, _next) => {
  console.error(error.message);
  res.sendStatus(error instanceof SignatureVerificationError ? 400 : 500);
});

export const server = app.listen(process.env.PORT ?? 3000);
```

For Python, save the following as `server.py`. Run `uv init --bare --python 3.12`,
`uv add fastapi uvicorn phala-pay==X.Y.Z`, then
`uv run --env-file .env uvicorn server:app --port 3000`.

```python
"""The quickstart's server (docs/quickstart.md). Its ledger is in memory: use your database."""

from typing import Any

from fastapi import FastAPI, HTTPException, Request
from pydantic import BaseModel

from phala_pay import Deposit, DepositSnapshot, PhalaPay, SignatureVerificationError, balance_delta

pay = PhalaPay.from_env()  # PHALA_PAY_API_KEY and PHALA_PAY_PINS
deposits: dict[str, DepositSnapshot] = {}  # deposit id: the snapshot last applied
balances: dict[str, int] = {}  # customer id: US cents
app = FastAPI()


class TopUp(BaseModel):
    chain_id: int
    asset: str
    idempotency_key: str


@app.get("/payment-options")
def payment_options() -> Any:
    return pay.config.retrieve().to_dict()["assets"]


@app.post("/topups")
def create_topup(body: TopUp) -> dict[str, str]:
    customer = "team-42"  # the signed-in customer's id, from your session
    quote = pay.quotes.create(client_reference_id=customer, amount=2500, **body.model_dump())
    print(f"created {quote.id}")
    return pay.checkout_params(quote)


@app.post("/webhooks/phala-pay")
async def webhook(request: Request) -> None:
    try:
        event = pay.webhooks.construct_event(await request.body(), request.headers)
    except SignatureVerificationError as error:
        raise HTTPException(400) from error
    if isinstance(deposit := event.data.object, Deposit):  # acknowledge any other event
        customer = deposit.client_reference_id
        change = balance_delta(deposits.get(deposit.id), deposit)
        deposits[deposit.id] = change.snapshot  # with the balance, in one transaction
        balances[customer] = balances.get(customer, 0) + change.delta
        print(f"{customer}: {change.delta} cents, balance {balances[customer]}")
```

**The checkout**, on a page that reaches the server at its own origin
(`npm install @phala/pay@X.Y.Z @phala/pay-react@X.Y.Z viem react react-dom`):

```tsx
import type { CheckoutParams, PaymentOption } from "@phala/pay";
import { PaymentElement } from "@phala/pay-react";
import "@phala/pay-react/styles.css";

async function createQuote(option: PaymentOption, { idempotencyKey }: { idempotencyKey: string }) {
  const response = await fetch("/topups", {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ chain_id: option.chain_id, asset: option.asset, idempotency_key: idempotencyKey }),
  });
  if (!response.ok) throw new Error(`top-up refused: ${response.status}`);
  return (await response.json()) as CheckoutParams;
}

// `options` is the JSON of GET /payment-options.
export const TopUp = ({ options, onPaid }: { options: PaymentOption[]; onPaid: () => void }) => (
  <PaymentElement options={options} amount={2500} createQuote={createQuote} onSuccess={onPaid} />
);
```

**Result:** your page offers the tokens you accept, then shows the amount, the address and a QR code.

## 4. Credit a test payment

Create a quote, then credit it without coins; `--check` also sends a repeat and two forgeries.

```sh
curl http://localhost:3000/topups -H 'content-type: application/json' \
  -d '{"chain_id": 11155111, "asset": "usdc", "idempotency_key": "'$(date +%s)'"}'
uvx phala-pay@X.Y.Z trigger deposit.credited --quote qt_… --check \
  --forward-to http://localhost:3000/webhooks/phala-pay
```

**Result:** your server prints the quote's id, then `team-42: 2500 cents, balance 2500` once.

To credit a real payment of test tokens on your machine, run `uvx phala-pay@X.Y.Z listen` with the same
`--forward-to`, and pay from the checkout.

## 5. Go live

1. Add your live routes and their RPC providers to your instance:
   [Going live](self-hosting.md#9-going-live). A quick start has no upgrades, so this takes an instance on
   your own domain.
2. Enable live mode for the account, and run `setup` again with the live key, your live treasury and the
   live assets.
3. Work through the [go-live checklist](integration.md#go-live-checklist); the
   [integration guide](integration.md) covers fulfillment, sweeps and refunds in full.

**Result:** your first live payment is credited from a signed webhook, and only your treasury can receive it.
