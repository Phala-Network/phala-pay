"""Phala Pay for Python, in the shape of Stripe's.

    import os

    from phala_pay import PhalaPay

    pay = PhalaPay.from_env()  # PHALA_PAY_API_KEY and PHALA_PAY_PINS
    quote = pay.quotes.create(
        client_reference_id="team-42", amount=2500, chain_id=11155111, asset="pha"
    )

    event = pay.webhooks.construct_event(raw_body, request.headers)
    if event.type == "deposit.credited":
        credit_once(event.deposit.id, event.deposit.client_reference_id, event.deposit.amount)

Beside the client are the pieces a merchant runs without it, each in the module named here and
importable from this one: `addresses`, `attestation`, `chains`, `fulfillment`, `receipts`,
`signing`, `sweeps`, `treasury`, and `webhooks`. `errors` holds the exceptions and `models` every
API object.
"""

from ._client import PhalaPay
from ._generated.models import (
    Balance,
    ClientQuote,
    Config,
    Deposit,
    DepositAddress,
    Forwarder,
    Quote,
    Refund,
    Sweep,
    TransactionSubmission,
    Treasury,
)
from ._generated.models.known_error_code import KnownErrorCode
from ._ledger import BalanceDelta, DepositSnapshot, balance_delta, deposit_net_amount
from ._pins import AddressPins, Pins, encode_pins, parse_pins
from ._types import (
    ApiKeyStatus,
    DepositAddressStatus,
    DepositStatus,
    EventType,
    PaymentSettingsStatus,
    PaymentStatus,
    QuoteStatus,
    RefundStatus,
    RejectionReason,
    TreasuryStatus,
    WebhookEndpointStatus,
)
from .addresses import deposit_address, deposit_address_salt, deposit_id, forwarder_address
from .attestation import attestation_report_data, verify_attestation_binding
from .chains import address_url, is_testnet, network_name, transaction_url
from .errors import (
    AddressMismatchError,
    ApiError,
    ApiErrorCode,
    AttestationError,
    ConfigurationError,
    LedgerSnapshotError,
    PhalaPayError,
    ResponseValidationError,
    SignatureError,
    TransportError,
)
from .events import Event, EventData, EventRequest, SignatureVerificationError, Webhook
from .fulfillment import CREDITED_EVENT, CreditedDeposit, FulfillmentError, credited_event_id
from .receipts import (
    StripeReceiptCreditNoteParams,
    StripeReceiptInvoiceItemParams,
    StripeReceiptInvoiceParams,
    stripe_receipt_credit_note,
    stripe_receipt_invoice,
    stripe_receipt_invoice_item,
)
from .signing import RequestSigner, SigningAuth, VerifiedRequest, load_public_key, verify_request
from .sweeps import (
    batch_checksum,
    flush_transaction,
    flush_transactions,
    safe_batch,
    write_safe_batch,
)
from .treasury import sign_treasury_challenge
from .webhooks import (
    WebhookEvent,
    load_webhook_public_key,
    sign_webhook,
    verify_webhook,
    verify_webhook_signature,
    webhook_public_key_bytes,
)

__all__ = [
    "CREDITED_EVENT",
    "AddressMismatchError",
    "AddressPins",
    "ApiError",
    "ApiErrorCode",
    "ApiKeyStatus",
    "AttestationError",
    "Balance",
    "BalanceDelta",
    "ClientQuote",
    "Config",
    "ConfigurationError",
    "CreditedDeposit",
    "Deposit",
    "DepositAddress",
    "DepositAddressStatus",
    "DepositSnapshot",
    "DepositStatus",
    "Event",
    "EventData",
    "EventRequest",
    "EventType",
    "Forwarder",
    "FulfillmentError",
    "KnownErrorCode",
    "LedgerSnapshotError",
    "PaymentSettingsStatus",
    "PaymentStatus",
    "PhalaPay",
    "PhalaPayError",
    "Pins",
    "Quote",
    "QuoteStatus",
    "Refund",
    "RefundStatus",
    "RejectionReason",
    "RequestSigner",
    "ResponseValidationError",
    "SignatureError",
    "SignatureVerificationError",
    "SigningAuth",
    "StripeReceiptCreditNoteParams",
    "StripeReceiptInvoiceItemParams",
    "StripeReceiptInvoiceParams",
    "Sweep",
    "TransactionSubmission",
    "TransportError",
    "Treasury",
    "TreasuryStatus",
    "VerifiedRequest",
    "Webhook",
    "WebhookEndpointStatus",
    "WebhookEvent",
    "address_url",
    "attestation_report_data",
    "balance_delta",
    "batch_checksum",
    "credited_event_id",
    "deposit_address",
    "deposit_address_salt",
    "deposit_id",
    "deposit_net_amount",
    "encode_pins",
    "flush_transaction",
    "flush_transactions",
    "forwarder_address",
    "is_testnet",
    "load_public_key",
    "load_webhook_public_key",
    "network_name",
    "parse_pins",
    "safe_batch",
    "sign_treasury_challenge",
    "sign_webhook",
    "stripe_receipt_credit_note",
    "stripe_receipt_invoice",
    "stripe_receipt_invoice_item",
    "transaction_url",
    "verify_attestation_binding",
    "verify_request",
    "verify_webhook",
    "verify_webhook_signature",
    "webhook_public_key_bytes",
    "write_safe_batch",
]
