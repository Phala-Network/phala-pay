# Quickstart

From your operator's first key to a credited test payment, in Node or Python, without coins. You
need [uv](https://docs.astral.sh/uv/), Docker, `jq`, `curl`, `tar` and `sha256sum`.

**1. Set up.** Your operator sends a test key and the first line, with its [version](integration-reference.md#compatibility)
for `X.Y.Z`. You add your treasury, the only address your payments can go to, and what you accept:

```sh
uvx phala-pay@X.Y.Z setup --api-base https://… --app-id … --compose-hash … \
  --treasury 11155111:0x… --accept 11155111:usdc
```

Paste the key at the prompt, sign the message it saves with your treasury, and run the same command
again with `--signature 11155111:0x…` if you did not paste the signature at the prompt.
Keep both `.env` and `.phala-pay/` out of Git. They hold your server and administration keys.

**2. Run a server**, with its ledger in memory ([a durable one](integration.md#fulfill)). For Node, save the following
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

**3. Create a quote, then credit it without coins.** The server prints the quote's id, then
`team-42: 2500 cents, balance 2500` once: `--check` also sends a repeat and two forgeries.

```sh
curl http://localhost:3000/topups -H 'content-type: application/json' \
  -d '{"chain_id": 11155111, "asset": "usdc", "idempotency_key": "'$(date +%s)'"}'
uvx phala-pay@X.Y.Z trigger deposit.credited --quote qt_… --check \
  --forward-to http://localhost:3000/webhooks/phala-pay
```

**4. Show the checkout** on a page that reaches the server at its own origin
(`npm install @phala/pay@X.Y.Z @phala/pay-react@X.Y.Z viem react react-dom`). To credit a payment
of test tokens on your machine, run `uvx phala-pay@X.Y.Z listen` with the same `--forward-to`.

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

**Before you go live**: the [guide](integration.md) and its [checklist](integration.md#go-live-checklist).
