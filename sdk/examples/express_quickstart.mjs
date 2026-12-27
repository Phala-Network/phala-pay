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
