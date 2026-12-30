# Receipts with Stripe

If you bill with Stripe, you can record each crypto payment that Phala Pay credits as a Stripe invoice
paid outside Stripe, and each refund or reversal as a credit note. This is optional; a Phala Pay deposit
has no receipt page of its own.

The SDKs build the parameters; you make the calls with the official `stripe` library.

| Python (`phala_pay`) | Node (`@phala/pay-server/helpers`) | Stripe call |
|---|---|---|
| `stripe_receipt_invoice` | `stripeReceiptInvoice` | `Invoice.create` |
| `stripe_receipt_invoice_item` | `stripeReceiptInvoiceItem` | `InvoiceItem.create` |
| `stripe_receipt_credit_note` | `stripeReceiptCreditNote` | `CreditNote.create`; `None` or `null` when nothing grew |

Amounts are in the deposit's currency. The invoice shows the network, token and transaction, with the
explorer link in its footer (the transaction hash on an unknown network), and its metadata names the deposit, the quote it completed if any, and the
mode. The builders require a positive amount and a `credited` or `reversed` deposit.

## Issue the invoice

Run this from a queue **after the credit commits**, never in the webhook's `2xx` path. Hold a lock per
deposit, and store the invoice id as soon as it exists, so that a retry resumes the same invoice. Use a
Stripe account and customer of the deposit's `livemode`. `receipt` and `save_invoice_id` stand for your
database:

```python
import os

import stripe
from phala_pay import stripe_receipt_invoice, stripe_receipt_invoice_item

stripe.api_key = os.environ["STRIPE_SECRET_KEY"]
# Inside a worker holding the per-deposit lock. customer is your Stripe Customer id.
invoice_id = receipt.invoice_id
if invoice_id is None:
    invoice = stripe.Invoice.create(
        **stripe_receipt_invoice(deposit, customer=customer),
        idempotency_key=f"{deposit.id}:receipt:create",
    )
    invoice_id = invoice.id
    save_invoice_id(deposit.id, invoice_id)  # durable commit before proceeding
invoice = stripe.Invoice.retrieve(invoice_id)
if invoice.status == "draft":
    if not invoice.lines.data:
        stripe.InvoiceItem.create(
            **stripe_receipt_invoice_item(deposit, invoice=invoice_id, customer=customer),
            idempotency_key=f"{deposit.id}:receipt:item",
        )
    invoice = stripe.Invoice.retrieve(invoice_id)
    if (invoice.lines.has_more or len(invoice.lines.data) != 1
            or invoice.lines.data[0].metadata.get("phala_pay_deposit") != deposit.id):
        raise ValueError("Receipt invoice has unexpected lines; reconcile before retrying")
    invoice = stripe.Invoice.finalize_invoice(invoice_id, auto_advance=False)
if (invoice.currency != deposit.currency or invoice.total != deposit.amount
        or invoice.amount_due != deposit.amount):
    raise ValueError("Receipt total/amount due differs from credit; reconcile before retrying")
if invoice.status == "open":
    if invoice.amount_remaining != deposit.amount:
        raise ValueError("Customer balance changed amount due; reconcile before retrying")
    invoice = stripe.Invoice.pay(
        invoice_id, paid_out_of_band=True, idempotency_key=f"{deposit.id}:receipt:pay"
    )
if invoice.status != "paid":
    raise ValueError("Receipt invoice needs reconciliation")
# Persist invoice.invoice_pdf / invoice.hosted_invoice_url for billing history.
```

```ts
import Stripe from "stripe";
import { stripeReceiptInvoice, stripeReceiptInvoiceItem } from "@phala/pay-server/helpers";

const stripeKey = process.env.STRIPE_SECRET_KEY;
if (!stripeKey) throw new Error("STRIPE_SECRET_KEY is required");
const stripe = new Stripe(stripeKey);
let invoiceId = receipt.invoiceId;
if (!invoiceId) {
  const created = await stripe.invoices.create(
    stripeReceiptInvoice(deposit, { customer }),
    { idempotencyKey: `${deposit.id}:receipt:create` },
  );
  invoiceId = created.id;
  await saveInvoiceId(deposit.id, invoiceId); // durable commit before proceeding
}
let invoice = await stripe.invoices.retrieve(invoiceId);
if (invoice.status === "draft") {
  if (invoice.lines.data.length === 0) {
    await stripe.invoiceItems.create(
      stripeReceiptInvoiceItem(deposit, { invoice: invoiceId, customer }),
      { idempotencyKey: `${deposit.id}:receipt:item` },
    );
  }
  invoice = await stripe.invoices.retrieve(invoiceId);
  if (invoice.lines.has_more || invoice.lines.data.length !== 1 ||
      invoice.lines.data[0]?.metadata.phala_pay_deposit !== deposit.id) {
    throw new Error("Receipt invoice has unexpected lines; reconcile before retrying");
  }
  invoice = await stripe.invoices.finalizeInvoice(invoiceId, { auto_advance: false });
}
if (invoice.currency !== deposit.currency || invoice.total !== deposit.amount ||
    invoice.amount_due !== deposit.amount) {
  throw new Error("Receipt total/amount due differs from credit; reconcile before retrying");
}
if (invoice.status === "open") {
  if (invoice.amount_remaining !== deposit.amount) {
    throw new Error("Customer balance changed amount due; reconcile before retrying");
  }
  invoice = await stripe.invoices.pay(invoiceId, { paid_out_of_band: true },
    { idempotencyKey: `${deposit.id}:receipt:pay` });
}
if (invoice.status !== "paid") throw new Error("Receipt invoice needs reconciliation");
// Persist invoice.invoice_pdf / invoice.hosted_invoice_url for billing history.
```

- The code stops when the invoice's total or amount due differs from the credit: a customer balance, an
  extra line or a tax on top changed it. Reconcile it by hand; do not mark it paid.
- The line's tax behavior is inclusive, which neither enables Stripe Tax nor picks a rate: apply your own
  tax policy.
- Automatic advancement stays off, so Stripe sends no invoice email and tries no card. Show `invoice_pdf`
  or `hosted_invoice_url` in your billing history, and try the whole flow once in Stripe's test mode.
- Stripe keeps idempotency keys for
  [at least 24 hours](https://docs.stripe.com/api/idempotent_requests). When a create response was lost
  longer ago, look the invoice up by its `phala_pay_deposit` metadata before you create another.

## Record a refund or reversal

When `amount_refunded` or `amount_reversed` grows, first finish the invoice, then issue a
[credit note](https://docs.stripe.com/api/credit_notes/create) for the growth. It moves no money. Pass the
totals already recorded in Stripe, at first zero:

```python
from phala_pay import stripe_receipt_credit_note

params = stripe_receipt_credit_note(
    deposit, invoice=receipt.invoice_id,
    previous_refunded=receipt.amount_refunded, previous_reversed=receipt.amount_reversed,
)
if params is not None:
    stripe.CreditNote.create(
        **params, email_type="none", idempotency_key=receipt.adjustment_key
    )
    # Commit the new componentwise maximum totals and the credit note id together.
```

```ts
import { stripeReceiptCreditNote } from "@phala/pay-server/helpers";

const params = stripeReceiptCreditNote(deposit, {
  invoice: receipt.invoiceId, previousRefunded: receipt.amountRefunded,
  previousReversed: receipt.amountReversed,
});
if (params) {
  await stripe.creditNotes.create({ ...params, email_type: "none" },
    { idempotencyKey: receipt.adjustmentKey });
  // Commit the new componentwise maximum totals and the credit note id together.
}
```

Choose the adjustment key and its target totals before the request, and reuse both on a retry, even if a
newer snapshot arrived. Never lower the stored totals. Without `email_type: "none"`, Stripe emails the
customer.
