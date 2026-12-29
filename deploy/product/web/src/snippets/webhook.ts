import { PhalaPay } from "@phala/pay-server";
import {
  balanceDelta,
} from "@phala/pay-server/helpers";
import { lockDeposit } from "./your-db.js";

const pay = PhalaPay.fromEnv();

export async function webhook(req: Request) {
  const body = await req.text();
  const event = await pay.webhooks
    .constructEvent(body, req.headers)
    .catch(() => null); // verification failed
  if (!event)
    return new Response("", { status: 400 });
  const { deposit } = event;
  // One transaction, with both rows locked:
  if (deposit)
    await lockDeposit({
      id: deposit.id,
      customer: deposit.client_reference_id,
    }, (row) => {
      const next = balanceDelta(row.snapshot,
        { amount: null, ...deposit });
      row.snapshot = next.snapshot;
      row.balance += next.delta; // US cents
    });
  return new Response(); // after the commit
}
