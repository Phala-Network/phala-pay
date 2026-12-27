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
