"""Retrying wrapper over the generated `topup_client` package, authenticated with an API key.

Every request sends `Authorization: Bearer ppay_sk_…` (a secret key) or `ppay_rk_…` (a restricted
key, which holds only the permissions it was created with); the key selects the account and the
mode. Run production servers with a restricted key and keep secret keys for administration.
Every operation exposed here is idempotent on the service side, so the wrapper retries transport
failures, transient statuses, and `409 idempotency_key_in_use`:

- `create_quote`: sends an `Idempotency-Key` (generated unless given) and reuses it on every
  retry, so a retry returns the quote the first attempt created.
- `cancel_quote`: canceling a canceled quote returns it unchanged.
- `create_refund`: sends an `Idempotency-Key` like `create_quote`.
- `create_deposit_address`: returns the customer's active address, so a repeat returns the same
  one; `rotate_deposit_address` sends an `Idempotency-Key` like `create_quote`.
- `mark_refund_paid`: attaching the same transaction again returns the refund.
- `cancel_refund`: canceling a canceled refund returns it unchanged.
- `update_quote`, `update_deposit`, `update_refund`: merging the same `metadata` again leaves the
  object as the first attempt did.
- Every other `POST` (keys, webhook endpoints, treasuries, the account) sends one
  `Idempotency-Key` for all its attempts, so a retry returns the first attempt's response.

`metadata` is Stripe's: up to 50 string pairs, keys of up to 40 characters without square
brackets, values of up to 500 characters. On an update a key set to `""` is unset and
`metadata=""` unsets every key. A quote's metadata is copied to the deposit that pays it. Do not
store sensitive information in it.

Every quote and deposit address is recomputed before it is returned from the pins the merchant
configures itself: `account` (its `acct_` id), `forwarder` (the `(factory, implementation)` pair of
the attested deployment), and `treasuries` (its own treasury per chain, as it proved them). An open
quote's address is derived from the pinned treasury of its chain, the account, mode, customer, and
deposit-address version; every network of an active deposit address uses the same salt inputs.
The response's `treasury` is never trusted: a compromised service could return another
treasury with its matching address. A mismatch, a response naming another treasury, or a chain
without a pinned treasury raises `AddressMismatchError` rather than return an address the merchant
did not derive.

In live mode the check is mandatory and fails closed: without `account`, `forwarder`, and
`treasuries`, every address check raises. In test mode, without `forwarder` nothing is checked,
and without `treasuries` the response's treasury is used with an `UnpinnedTreasuryWarning`.

`Quote.payment` reports a transfer as soon as it is seen on chain. It is display only, and a reorg
can remove it: credit comes from the `deposit.credited` webhook (or `list_deposits`). A deposit is
credited at its route's confirmations, before finality, while the account's credit that is not
final stays within its `max_unfinalized_credit` (past it, once final); a reorg before finality
reverses it (`deposit.reversed`).
"""

from __future__ import annotations

import warnings
from collections.abc import Callable, Iterator, Mapping, Sequence
from functools import partial
from typing import Any

from topup_client import AuthenticatedClient  # noqa: F401
from topup_client.api.account import (
    get_account,
    pause_account,
    resume_account,
    roll_webhook_key,
)
from topup_client.api.api_keys import (
    create_api_key,
    get_api_key,
    list_api_keys,
    revoke_api_key,
    roll_api_key,
)
from topup_client.api.attestation import get_attestation
from topup_client.api.balance import get_balance
from topup_client.api.config import get_config
from topup_client.api.deposit_addresses import (
    create_deposit_address,
    get_deposit_address,
    list_deposit_addresses,
    rotate_deposit_address,
    submit_deposit_address_transaction,
    update_deposit_address,
)
from topup_client.api.deposits import get_deposit, list_deposits, update_deposit
from topup_client.api.events import get_event, list_events, resend_event
from topup_client.api.forwarders import list_forwarders
from topup_client.api.payment_settings import get_payment_settings, update_payment_settings
from topup_client.api.quotes import (
    cancel_quote,
    check_quote,
    create_quote,
    get_quote,
    list_quotes,
    submit_quote_transaction,
    update_quote,
)
from topup_client.api.refunds import (
    cancel_refund,
    create_refund,
    get_refund,
    list_refunds,
    mark_refund_paid,
    update_refund,
)
from topup_client.api.sweeps import list_sweeps
from topup_client.api.treasuries import (
    cancel_treasury,
    create_treasury,
    create_treasury_challenge,
    get_treasury,
    list_treasuries,
    pause_treasury,
    resume_treasury,
)
from topup_client.api.webhook_endpoints import (
    create_webhook_endpoint,
    delete_webhook_endpoint,
    get_webhook_endpoint,
    list_webhook_endpoints,
    test_webhook_endpoint,
    update_webhook_endpoint,
)
from topup_client.models import (  # noqa: F401
    AccountObject,
    AccountSelfPauseRequest,
    ApiKeyList,
    ApiKeyObject,
    AttestationResponse,
    Balance,
    Config,
    CreateApiKeyRequest,
    CreateDepositAddressRequest,
    CreateQuoteRequest,
    CreateRefundRequest,
    CreateTreasuryChallengeRequest,
    CreateTreasuryRequest,
    CreateWebhookEndpointRequest,
    DeletedWebhookEndpoint,
    Deposit,
    DepositAddress,
    DepositAddressList,
    DepositList,
    EventList,
    EventObjectResponse,
    Forwarder,
    ForwarderList,
    MarkRefundPaidRequest,
    MetadataClear,
    MetadataParamType0,
    PaymentSettingsChain,
    PaymentSettingsObject,
    Quote,
    QuoteCheck,
    QuoteList,
    Refund,
    RefundList,
    ResendEventRequest,
    RollApiKeyRequest,
    RollWebhookKeyRequest,
    SubmitDepositAddressTransactionRequest,
    SubmitQuoteTransactionRequest,
    Sweep,
    SweepList,
    TransactionSubmission,
    Treasury,
    TreasuryChallenge,
    TreasuryList,
    UpdateMetadataRequest,
    UpdatePaymentSettingsRequest,
    UpdateWebhookEndpointRequest,
    WebhookEndpointList,
    WebhookEndpointObject,
)
from topup_client.types import UNSET, Response, Unset

# Names this module offered before `_core` was split out of it stay importable from here, also with
# `import *`, so it has no `__all__`. The aliases export the public ones to type checkers.
from ._core import API_KEY_PREFIXES as API_KEY_PREFIXES  # noqa: PLC0414
from ._core import LIVE_KEY_PREFIXES as LIVE_KEY_PREFIXES  # noqa: PLC0414
from ._core import RETRYABLE_STATUSES as RETRYABLE_STATUSES  # noqa: PLC0414
from ._core import (  # noqa: F401
    ClientCore,
    T,
    _api_error,
    _check_limit,
    _ErrorResponseError,
    _idempotency_key,
    _metadata,
    _paginate,
    _raise_error_response,
    _seconds,
    _unexpected,
    _unset,
)
from ._core import Metadata as Metadata  # noqa: PLC0414
from ._origin import normalize_origin  # noqa: F401
from ._secrets import Secret, protect, redact  # noqa: F401
from ._transport import (  # noqa: F401
    REQUEST_STATE,
    BorrowedTransport,
    HTTPClient,
    RequestState,
)
from .addresses import deposit_address, same_address
from .attestation import verify_attestation_binding
from .errors import (  # noqa: F401
    AddressMismatchError,
    ApiError,
    ConfigurationError,
    ResponseValidationError,
    TransportError,
    UnpinnedTreasuryWarning,
)
from .signing import sf_string  # noqa: F401


class TopupClient(ClientCore):
    """Merchant API client authenticated with an API key: a secret key (`ppay_sk_test_…`,
    `ppay_sk_live_…`) or a restricted key (`ppay_rk_test_…`, `ppay_rk_live_…`).

    `account` (`acct_…`), `forwarder` (the `(factory, implementation)` pair pinned from the attested
    deployment, as the webhook keys are), and `treasuries` (`{chain_id: treasury}`, your own
    treasury per chain) are the pins every quote and deposit address is recomputed from before it
    is returned. A live key requires all three: an address check without them raises
    `AddressMismatchError`. In test mode `account` is read once from `GET /v1/account` when not
    given, and an unpinned treasury falls back to the response's with a warning.
    """

    def get_account(
        self,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> AccountObject:
        """Returns the key's account, in the key's mode."""
        return self._call(
            lambda: get_account.sync_detailed(client=self._client),
            AccountObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def roll_webhook_key(
        self,
        *,
        expires_in: int = 172_800,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> AccountObject:
        """Rolls this mode's webhook signing key: the next version signs from now on, and the
        current one keeps signing beside it for `expires_in` seconds: 48 hours (the default) to 7
        days in live mode, so a leaked key cannot cut off the key you pinned; test mode also
        accepts `0`, which stops it at once. The roll's `account.updated` notice is signed by the
        retiring key too. Pin the new public key from `attestation` before the old one expires.
        Retries reuse one `Idempotency-Key`, so they never roll twice."""
        body = RollWebhookKeyRequest(expires_in=expires_in)
        return self._call(
            lambda: roll_webhook_key.sync_detailed(client=self._client, body=body),
            AccountObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def get_payment_settings(
        self,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> PaymentSettingsObject:
        """The account's payment settings in the key's mode: the chains and assets it accepts and
        its terms on each, with the operator's catalog and bounds in `available`. A new account
        accepts nothing until it is configured."""
        return self._call(
            lambda: get_payment_settings.sync_detailed(client=self._client),
            PaymentSettingsObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def update_payment_settings(
        self,
        *,
        chains: Sequence[Mapping[str, Any]] | Unset = UNSET,
        quote_creations_per_customer_per_minute: int | Unset | None = UNSET,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> PaymentSettingsObject:
        """Updates the account's payment settings in the key's mode; a parameter not given is
        unchanged. `chains`, when given, replaces the whole list: each
        `{"chain_id", "confirmations"?, "assets": [{"asset", <terms>?}]}`, where a term not given
        takes the operator's default, and `[]` accepts nothing.
        `quote_creations_per_customer_per_minute=None` restores its default. Writes are
        last-write-wins; after a service restore, send the complete configuration to reconfirm
        it. Retries reuse one `Idempotency-Key`."""
        body = UpdatePaymentSettingsRequest(
            chains=UNSET
            if isinstance(chains, Unset)
            else [PaymentSettingsChain.from_dict(dict(chain)) for chain in chains],
            quote_creations_per_customer_per_minute=quote_creations_per_customer_per_minute,
        )
        return self._call(
            lambda: update_payment_settings.sync_detailed(client=self._client, body=body),
            PaymentSettingsObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def pause_quotes(
        self,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> AccountObject:
        """Pauses the account's `quotes` in both modes: no quote, deposit address, or network is
        issued until `resume_quotes`, for an emergency such as a leaked key during a treasury
        time-lock. Payments to existing addresses keep being credited."""
        body = AccountSelfPauseRequest(scopes=["quotes"])
        return self._call(
            lambda: pause_account.sync_detailed(client=self._client, body=body),
            AccountObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def resume_quotes(
        self,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> AccountObject:
        """Lifts your own `quotes` pause; an operator's pause stays in `paused_scopes`."""
        body = AccountSelfPauseRequest(scopes=["quotes"])
        return self._call(
            lambda: resume_account.sync_detailed(client=self._client, body=body),
            AccountObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def account_id(self) -> str:
        """The key's account id, `acct_…`, read once."""
        if self._account is None:
            self._account = self.get_account().id
        return self._account

    def get_config(
        self,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> Config:
        """Returns the payable assets, limits, and quote terms the product's UI shows."""
        return self._call(
            lambda: get_config.sync_detailed(client=self._client),
            Config,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def create_quote(
        self,
        client_reference_id: str,
        amount: int,
        *,
        chain_id: int,
        asset: str,
        currency: str = "usd",
        idempotency_key: str | None = None,
        metadata: Mapping[str, str] | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> Quote:
        """Quotes `amount` minor units (cents) for the customer `client_reference_id`, payable in
        `asset` on `chain_id`.

        Retries reuse one `Idempotency-Key`, so they return the quote the first attempt created;
        pass your own key to make a retry after a crash safe too. The deposit that pays the quote
        starts with a copy of its `metadata`.
        """
        body = CreateQuoteRequest(
            client_reference_id=client_reference_id,
            amount=amount,
            currency=currency,
            chain_id=chain_id,
            asset=asset,
            metadata=_metadata(metadata),
        )
        quote = self._call(
            lambda: create_quote.sync_detailed(client=self._client, body=body),
            Quote,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )
        return self._checked(quote)

    def get_quote(
        self,
        quote_id: str,
        *,
        expand: list[str] | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> Quote:
        """Returns a quote, for example to resume a checkout page."""
        quote = self._call(
            lambda: get_quote.sync_detailed(quote_id, client=self._client, expand=_unset(expand)),
            Quote,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )
        return self._checked(quote)

    def check_quote(
        self,
        quote_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> QuoteCheck:
        """Requests immediate discovery; receipt is not a payment result."""
        return self._call(
            lambda: check_quote.sync_detailed(quote_id, client=self._client),
            QuoteCheck,
            expected_status=202,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def submit_quote_transaction(
        self,
        quote_id: str,
        transaction_hash: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> TransactionSubmission:
        """Forwards a detection hint; `received` never signals a payment result."""
        body = SubmitQuoteTransactionRequest(transaction_hash=transaction_hash)
        return self._call(
            lambda: submit_quote_transaction.sync_detailed(
                quote_id, client=self._client, body=body
            ),
            TransactionSubmission,
            expected_status=202,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_quotes(
        self,
        *,
        client_reference_id: str | None = None,
        status: str | None = None,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> Iterator[Quote]:
        """Yields the account's quotes, newest first, following every page. They are not
        recomputed when open; historical quote addresses are not payable."""
        return _paginate(
            lambda cursor: self.list_quotes_page(
                client_reference_id=client_reference_id,
                status=status,
                request_deadline=request_deadline,
                upgrade_tolerance=upgrade_tolerance,
                limit=page_size,
                starting_after=cursor,
            ),
            starting_after,
        )

    def update_quote(
        self,
        quote_id: str,
        *,
        metadata: Metadata | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Quote:
        """Merges `metadata` into the quote's, in any status."""
        body = UpdateMetadataRequest(metadata=_metadata(metadata))
        quote = self._call(
            lambda: update_quote.sync_detailed(quote_id, client=self._client, body=body),
            Quote,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )
        return self._checked(quote)

    def cancel_quote(
        self,
        quote_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Quote:
        """Cancels an open, unpaid quote; later payments to its address are credited at spot."""
        quote = self._call(
            lambda: cancel_quote.sync_detailed(quote_id, client=self._client),
            Quote,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )
        return self._checked(quote)

    def list_deposits(
        self,
        *,
        client_reference_id: str | None = None,
        quote: str | None = None,
        deposit_address: str | None = None,
        status: str | None = None,
        tx_hash: str | None = None,
        created_gt: int | None = None,
        created_gte: int | None = None,
        created_lt: int | None = None,
        created_lte: int | None = None,
        expand: list[str] | None = None,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> Iterator[Deposit]:
        """Yields the account's deposits matching the filters, newest first, following every page
        (Stripe's auto-pagination). `created_*` are Unix seconds; `expand` may name `data.quote`.
        A deposit is `final` once it can no longer be reversed."""
        return _paginate(
            lambda cursor: self.list_deposits_page(
                client_reference_id=client_reference_id,
                quote=quote,
                deposit_address=deposit_address,
                status=status,
                tx_hash=tx_hash,
                created_gt=created_gt,
                created_gte=created_gte,
                created_lt=created_lt,
                created_lte=created_lte,
                expand=expand,
                request_deadline=request_deadline,
                upgrade_tolerance=upgrade_tolerance,
                limit=page_size,
                starting_after=cursor,
            ),
            starting_after,
        )

    def get_deposit(
        self,
        deposit_id: str,
        *,
        expand: list[str] | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> Deposit:
        """Returns one of the product's deposits; `expand` may name `quote`."""
        return self._call(
            lambda: get_deposit.sync_detailed(
                deposit_id, client=self._client, expand=_unset(expand)
            ),
            Deposit,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def update_deposit(
        self,
        deposit_id: str,
        *,
        metadata: Metadata | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Deposit:
        """Merges `metadata` into the deposit's; the quote's is left unchanged."""
        body = UpdateMetadataRequest(metadata=_metadata(metadata))
        return self._call(
            lambda: update_deposit.sync_detailed(deposit_id, client=self._client, body=body),
            Deposit,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def create_deposit_address(
        self,
        client_reference_id: str,
        *,
        metadata: Metadata | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> DepositAddress:
        """Returns the customer's active deposit address, one address for every supported token on
        every supported network (`networks`), issuing it the first time. Any amount of a supported
        token sent to it is credited at spot when it arrives. `metadata` is merged into the
        address's, and each deposit to it starts with a copy."""
        body = CreateDepositAddressRequest(
            client_reference_id=client_reference_id,
            metadata=_metadata(metadata),
        )
        address = self._call(
            lambda: create_deposit_address.sync_detailed(client=self._client, body=body),
            DepositAddress,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )
        return self._checked_deposit_address(address)

    def get_deposit_address(
        self,
        deposit_address_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> DepositAddress:
        """Returns one deposit address, active or retired."""
        address = self._call(
            lambda: get_deposit_address.sync_detailed(deposit_address_id, client=self._client),
            DepositAddress,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )
        return self._checked_deposit_address(address)

    def submit_deposit_address_transaction(
        self,
        deposit_address_id: str,
        transaction_hash: str,
        *,
        chain_id: int,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> TransactionSubmission:
        """Forwards a hint on one of the deposit address's issued networks."""
        body = SubmitDepositAddressTransactionRequest(
            transaction_hash=transaction_hash, chain_id=chain_id
        )
        return self._call(
            lambda: submit_deposit_address_transaction.sync_detailed(
                deposit_address_id, client=self._client, body=body
            ),
            TransactionSubmission,
            expected_status=202,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_deposit_addresses(
        self,
        *,
        client_reference_id: str | None = None,
        status: str | None = None,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> Iterator[DepositAddress]:
        """Yields the matching deposit addresses, newest first, following every page."""
        return _paginate(
            lambda cursor: self.list_deposit_addresses_page(
                client_reference_id=client_reference_id,
                status=status,
                request_deadline=request_deadline,
                upgrade_tolerance=upgrade_tolerance,
                limit=page_size,
                starting_after=cursor,
            ),
            starting_after,
        )

    def update_deposit_address(
        self,
        deposit_address_id: str,
        *,
        metadata: Metadata | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> DepositAddress:
        """Merges `metadata` into the deposit address's, active or retired; deposits already
        recorded keep their own copy."""
        body = UpdateMetadataRequest(metadata=_metadata(metadata))
        address = self._call(
            lambda: update_deposit_address.sync_detailed(
                deposit_address_id, client=self._client, body=body
            ),
            DepositAddress,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )
        return self._checked_deposit_address(address)

    def rotate_deposit_address(
        self,
        deposit_address_id: str,
        *,
        idempotency_key: str | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> DepositAddress:
        """Retires an active deposit address and returns the customer's new one. Payments to the
        retired address are still credited; stop showing it.

        Retries reuse one `Idempotency-Key`, so a retry never rotates twice.
        """
        address = self._call(
            lambda: rotate_deposit_address.sync_detailed(deposit_address_id, client=self._client),
            DepositAddress,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )
        return self._checked_deposit_address(address)

    def create_refund(
        self,
        deposit: str,
        destination_address: str,
        amount_atomic: int | None = None,
        *,
        idempotency_key: str | None = None,
        metadata: Mapping[str, str] | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> Refund:
        """Creates a pending refund of `deposit` (the unrefunded remainder unless `amount_atomic`
        is given) to an address the customer controls. Pay it from the refund's `treasury`, then
        attach the transaction with `mark_refund_paid`.

        Retries reuse one `Idempotency-Key`, as `create_quote` does.
        """
        body = CreateRefundRequest(
            deposit=deposit,
            destination_address=destination_address,
            amount_atomic=UNSET if amount_atomic is None else str(amount_atomic),
            metadata=_metadata(metadata),
        )
        return self._call(
            lambda: create_refund.sync_detailed(client=self._client, body=body),
            Refund,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def mark_refund_paid(
        self,
        refund_id: str,
        transaction_hash: str,
        *,
        receipt_log_index: int | None = None,
        replacement_transaction_hash: str | None = None,
        original_signed_transaction: str | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Refund:
        """Attaches the transaction that pays a pending refund; the service verifies it at
        finality. `receipt_log_index`, the paying `Transfer` log's position among the receipt's
        logs, names it when one transaction pays several refunds. A refund marked paid can no
        longer be canceled."""
        body = MarkRefundPaidRequest(
            transaction_hash=transaction_hash,
            original_signed_transaction=UNSET
            if original_signed_transaction is None
            else original_signed_transaction,
            replacement_transaction_hash=UNSET
            if replacement_transaction_hash is None
            else replacement_transaction_hash,
            receipt_log_index=UNSET if receipt_log_index is None else receipt_log_index,
        )
        return self._call(
            lambda: mark_refund_paid.sync_detailed(refund_id, client=self._client, body=body),
            Refund,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def cancel_refund(
        self,
        refund_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Refund:
        """Cancels a pending refund not yet marked paid and releases its reservation of the
        deposit."""
        return self._call(
            lambda: cancel_refund.sync_detailed(refund_id, client=self._client),
            Refund,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def list_refunds(
        self,
        *,
        deposit: str | None = None,
        status: str | None = None,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> Iterator[Refund]:
        """Yields the account's refunds, newest first, following every page."""
        return _paginate(
            lambda cursor: self.list_refunds_page(
                deposit=deposit,
                status=status,
                request_deadline=request_deadline,
                upgrade_tolerance=upgrade_tolerance,
                limit=page_size,
                starting_after=cursor,
            ),
            starting_after,
        )

    def get_refund(
        self,
        refund_id: str,
        *,
        expand: list[str] | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> Refund:
        """Returns one refund; `expand` may name `deposit`."""
        return self._call(
            lambda: get_refund.sync_detailed(refund_id, client=self._client, expand=_unset(expand)),
            Refund,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def update_refund(
        self,
        refund_id: str,
        *,
        metadata: Metadata | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Refund:
        """Merges `metadata` into the refund's."""
        body = UpdateMetadataRequest(metadata=_metadata(metadata))
        return self._call(
            lambda: update_refund.sync_detailed(refund_id, client=self._client, body=body),
            Refund,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def attestation(
        self,
        nonce: bytes,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> AttestationResponse:
        """Fetches attestation evidence binding `nonce` to the webhook keys of this key's account
        and mode.

        Raises `AttestationError` unless `report_data` binds `nonce`, the account, the mode, and
        every listed key. Verify the quote with the dstack verifier (`deploy/dstack-verifier.sh`),
        including that its report data is `report_data` zero-padded to 64 bytes, before pinning
        the keys.
        """
        response = self._call(
            lambda: get_attestation.sync_detailed(client=self._client, nonce=nonce.hex()),
            AttestationResponse,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )
        verify_attestation_binding(response, nonce)
        return response

    def list_api_keys(
        self,
        *,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> list[ApiKeyObject]:
        """The API keys of this key's account and mode, newest first, without their secrets,
        from every page."""
        return list(
            _paginate(
                lambda cursor: self.list_api_keys_page(
                    request_deadline=request_deadline,
                    upgrade_tolerance=upgrade_tolerance,
                    limit=page_size,
                    starting_after=cursor,
                ),
                starting_after,
            )
        )

    def create_api_key(
        self,
        *,
        name: str = "",
        permissions: Sequence[str] | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> ApiKeyObject:
        """Creates a key of this mode; its `secret` is in this response only. Without
        `permissions` it is a secret key; with them a restricted key (`ppay_rk_…`) holding only
        those permissions, such as `quotes.write` or `deposits.read`, where a `write` includes
        its `read`. A restricted key never manages keys, treasuries, webhook endpoints, webhook
        keys, or account settings: run production servers with one and keep secret keys
        offline. Needs a secret key."""
        body = (
            CreateApiKeyRequest(name=name)
            if permissions is None
            else CreateApiKeyRequest(name=name, type_="restricted", permissions=list(permissions))
        )
        return self._call(
            lambda: create_api_key.sync_detailed(client=self._client, body=body),
            ApiKeyObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def get_api_key(
        self,
        api_key_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> ApiKeyObject:
        """One API key of this mode, without its secret."""
        return self._call(
            lambda: get_api_key.sync_detailed(api_key_id, client=self._client),
            ApiKeyObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def roll_api_key(
        self,
        api_key_id: str,
        *,
        expires_in: int = 0,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> ApiKeyObject:
        """Replaces a key with a new one of the same kind and permissions, returned with its
        `secret`; the old key keeps working for `expires_in` seconds (at most 7 days; `0`
        revokes it at once)."""
        body = RollApiKeyRequest(expires_in=expires_in)
        return self._call(
            lambda: roll_api_key.sync_detailed(api_key_id, client=self._client, body=body),
            ApiKeyObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def revoke_api_key(
        self,
        api_key_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> ApiKeyObject:
        """Revokes a key at once."""
        return self._call(
            lambda: revoke_api_key.sync_detailed(api_key_id, client=self._client),
            ApiKeyObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def list_webhook_endpoints(
        self,
        *,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> Iterator[WebhookEndpointObject]:
        """Yields the webhook endpoints of this mode, newest first."""
        return _paginate(
            lambda cursor: self.list_webhook_endpoints_page(
                request_deadline=request_deadline,
                upgrade_tolerance=upgrade_tolerance,
                limit=page_size,
                starting_after=cursor,
            ),
            starting_after,
        )

    def create_webhook_endpoint(
        self,
        url: str,
        enabled_events: list[str],
        *,
        description: str | None = None,
        metadata: Mapping[str, str] | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> WebhookEndpointObject:
        """Registers `url` for `enabled_events` (`["*"]` for all). Account events (`account.*`,
        `api_key.*`, `webhook_endpoint.*`) reach every enabled endpoint whatever it lists."""
        body = CreateWebhookEndpointRequest(
            url=url,
            enabled_events=enabled_events,
            description=_unset(description),
            metadata=_metadata(metadata),
        )
        return self._call(
            lambda: create_webhook_endpoint.sync_detailed(client=self._client, body=body),
            WebhookEndpointObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def get_webhook_endpoint(
        self,
        endpoint_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> WebhookEndpointObject:
        """One webhook endpoint."""
        return self._call(
            lambda: get_webhook_endpoint.sync_detailed(endpoint_id, client=self._client),
            WebhookEndpointObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def update_webhook_endpoint(
        self,
        endpoint_id: str,
        *,
        url: str | None = None,
        enabled_events: list[str] | None = None,
        description: str | None = None,
        disabled: bool | None = None,
        metadata: Metadata | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> WebhookEndpointObject:
        """Updates the parameters given; `disabled=True` stops its deliveries. The endpoint is
        notified of its own change first."""
        body = UpdateWebhookEndpointRequest(
            url=_unset(url),
            enabled_events=_unset(enabled_events),
            description=_unset(description),
            disabled=_unset(disabled),
            metadata=_metadata(metadata),
        )
        return self._call(
            lambda: update_webhook_endpoint.sync_detailed(
                endpoint_id, client=self._client, body=body
            ),
            WebhookEndpointObject,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def delete_webhook_endpoint(
        self,
        endpoint_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> DeletedWebhookEndpoint:
        """Deletes an endpoint; it receives the notice of its own deletion."""
        return self._call(
            lambda: delete_webhook_endpoint.sync_detailed(endpoint_id, client=self._client),
            DeletedWebhookEndpoint,
            retryable=False,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def test_webhook_endpoint(
        self,
        endpoint_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> EventObjectResponse:
        """Sends a test event to one endpoint and returns it."""
        return self._call(
            lambda: test_webhook_endpoint.sync_detailed(endpoint_id, client=self._client),
            EventObjectResponse,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def list_events(
        self,
        *,
        type: str | None = None,
        types: Sequence[str] | None = None,
        delivery_success: bool | None = None,
        created_gt: int | None = None,
        created_gte: int | None = None,
        created_lt: int | None = None,
        created_lte: int | None = None,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> Iterator[EventObjectResponse]:
        """Yields the events of this mode, newest first: the account's audit log and every
        webhook ever sent. `type` filters by one event type, such as `deposit.credited`, or a
        group, `deposit.*`; `types` by up to 20. `delivery_success=False` yields the events a
        webhook endpoint has not received yet: resend them once it is fixed."""
        return _paginate(
            lambda cursor: self.list_events_page(
                type=type,
                types=types,
                delivery_success=delivery_success,
                created_gt=created_gt,
                created_gte=created_gte,
                created_lt=created_lt,
                created_lte=created_lte,
                request_deadline=request_deadline,
                upgrade_tolerance=upgrade_tolerance,
                limit=page_size,
                starting_after=cursor,
            ),
            starting_after,
        )

    def get_event(
        self,
        event_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> EventObjectResponse:
        """One event."""
        return self._call(
            lambda: get_event.sync_detailed(event_id, client=self._client),
            EventObjectResponse,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def resend_event(
        self,
        event_id: str,
        *,
        webhook_endpoint: str,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> EventObjectResponse:
        """Delivers an event again to one enabled endpoint, as `stripe events resend` does."""
        body = ResendEventRequest(webhook_endpoint=webhook_endpoint)
        return self._call(
            lambda: resend_event.sync_detailed(event_id, client=self._client, body=body),
            EventObjectResponse,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def create_treasury_challenge(
        self,
        chain_id: int,
        address: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> TreasuryChallenge:
        """Returns the EIP-4361 message that proves `address` as the treasury of `chain_id`: an
        EOA signs it with `topup_sdk.sign_treasury_challenge` (or any wallet's `personal_sign`),
        a Safe's owners sign it as a Safe message (docs/integration.md)."""
        body = CreateTreasuryChallengeRequest(chain_id=chain_id, address=address)
        return self._call(
            lambda: create_treasury_challenge.sync_detailed(client=self._client, body=body),
            TreasuryChallenge,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def create_treasury(
        self,
        chain_id: int,
        message: str,
        signature: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Treasury:
        """Submits a signed challenge, announced as `treasury.created`. The chain's first treasury
        applies at once; a later live change is `pending` for 48 hours, then applies
        (`treasury.updated`) unless canceled (`treasury.canceled`)."""
        body = CreateTreasuryRequest(chain_id=chain_id, message=message, signature=signature)
        return self._call(
            lambda: create_treasury.sync_detailed(client=self._client, body=body),
            Treasury,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def list_treasuries(
        self,
        *,
        chain_id: int | None = None,
        status: str | None = None,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> list[Treasury]:
        """The treasuries of this mode, newest first, from every page."""
        return list(
            _paginate(
                lambda cursor: self.list_treasuries_page(
                    chain_id=chain_id,
                    status=status,
                    request_deadline=request_deadline,
                    upgrade_tolerance=upgrade_tolerance,
                    limit=page_size,
                    starting_after=cursor,
                ),
                starting_after,
            )
        )

    def get_treasury(
        self,
        treasury_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> Treasury:
        """One treasury."""
        return self._call(
            lambda: get_treasury.sync_detailed(treasury_id, client=self._client),
            Treasury,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def cancel_treasury(
        self,
        treasury_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Treasury:
        """Cancels a pending treasury change before it applies."""
        return self._call(
            lambda: cancel_treasury.sync_detailed(treasury_id, client=self._client),
            Treasury,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def pause_treasury(
        self,
        treasury_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Treasury:
        """Pauses crediting of deposits to every forwarder over the treasury, for an incident such
        as a compromised former treasury: they stay `pending`, and no `deposit.credited` is sent,
        until `resume_treasury`. Announced as `treasury.updated`. Needs a secret key."""
        return self._call(
            lambda: pause_treasury.sync_detailed(treasury_id, client=self._client),
            Treasury,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def resume_treasury(
        self,
        treasury_id: str,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        idempotency_key: str | None = None,
    ) -> Treasury:
        """Lifts your crediting pause of the treasury; the deposits it held are credited. An
        operator's pause stays in `crediting_paused_by`."""
        return self._call(
            lambda: resume_treasury.sync_detailed(treasury_id, client=self._client),
            Treasury,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            idempotency_key=idempotency_key,
        )

    def get_balance(
        self,
        *,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> Balance:
        """What the account's forwarders hold, per chain and token."""
        return self._call(
            lambda: get_balance.sync_detailed(client=self._client),
            Balance,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_sweeps(
        self,
        *,
        chain_id: int | None = None,
        forwarder: str | None = None,
        token: str | None = None,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> Iterator[Sweep]:
        """Yields the sweeps, finalized `Flushed` events of the account's forwarders, newest
        first."""
        return _paginate(
            lambda cursor: self.list_sweeps_page(
                chain_id=chain_id,
                forwarder=forwarder,
                token=token,
                request_deadline=request_deadline,
                upgrade_tolerance=upgrade_tolerance,
                limit=page_size,
                starting_after=cursor,
            ),
            starting_after,
        )

    def list_forwarders(
        self,
        *,
        chain_id: int | None = None,
        quote: str | None = None,
        deposit_address: str | None = None,
        sweepable: str | None = None,
        page_size: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> Iterator[Forwarder]:
        """Yields the account's forwarders with the `(factory, salt, treasury)` each address
        derives from: all of them, or those of one `quote` (`qt_…`) or one `deposit_address`
        (`da_…`, one per chain and treasury it has had). With `sweepable` (a token contract),
        only those with a final unswept balance of it that may be swept: pass them to
        `topup_sdk.flush_transaction`."""
        return _paginate(
            lambda cursor: self.list_forwarders_page(
                chain_id=chain_id,
                quote=quote,
                deposit_address=deposit_address,
                sweepable=sweepable,
                request_deadline=request_deadline,
                upgrade_tolerance=upgrade_tolerance,
                limit=page_size,
                starting_after=cursor,
            ),
            starting_after,
        )

    def list_quotes_page(
        self,
        *,
        client_reference_id: str | None = None,
        status: str | None = None,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_quotes.sync_detailed,
                client=self._client,
                client_reference_id=_unset(client_reference_id),
                status=_unset(status),
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            QuoteList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_deposits_page(
        self,
        *,
        client_reference_id: str | None = None,
        quote: str | None = None,
        deposit_address: str | None = None,
        status: str | None = None,
        tx_hash: str | None = None,
        created_gt: int | None = None,
        created_gte: int | None = None,
        created_lt: int | None = None,
        created_lte: int | None = None,
        expand: list[str] | None = None,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_deposits.sync_detailed,
                client=self._client,
                client_reference_id=_unset(client_reference_id),
                quote=_unset(quote),
                deposit_address=_unset(deposit_address),
                status=_unset(status),
                tx_hash=_unset(tx_hash),
                createdgt=_unset(created_gt),
                createdgte=_unset(created_gte),
                createdlt=_unset(created_lt),
                createdlte=_unset(created_lte),
                limit=limit,
                starting_after=_unset(starting_after),
                expand=_unset(expand),
            ),
            DepositList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_deposit_addresses_page(
        self,
        *,
        client_reference_id: str | None = None,
        status: str | None = None,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_deposit_addresses.sync_detailed,
                client=self._client,
                client_reference_id=_unset(client_reference_id),
                status=_unset(status),
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            DepositAddressList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_refunds_page(
        self,
        *,
        deposit: str | None = None,
        status: str | None = None,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_refunds.sync_detailed,
                client=self._client,
                deposit=_unset(deposit),
                status=_unset(status),
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            RefundList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_api_keys_page(
        self,
        *,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_api_keys.sync_detailed,
                client=self._client,
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            ApiKeyList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_webhook_endpoints_page(
        self,
        *,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_webhook_endpoints.sync_detailed,
                client=self._client,
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            WebhookEndpointList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_events_page(
        self,
        *,
        type: str | None = None,
        types: Sequence[str] | None = None,
        delivery_success: bool | None = None,
        created_gt: int | None = None,
        created_gte: int | None = None,
        created_lt: int | None = None,
        created_lte: int | None = None,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_events.sync_detailed,
                client=self._client,
                type_=_unset(type),
                types=UNSET if types is None else list(types),
                delivery_success=_unset(delivery_success),
                createdgt=_unset(created_gt),
                createdgte=_unset(created_gte),
                createdlt=_unset(created_lt),
                createdlte=_unset(created_lte),
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            EventList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_treasuries_page(
        self,
        *,
        chain_id: int | None = None,
        status: str | None = None,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_treasuries.sync_detailed,
                client=self._client,
                chain_id=_unset(chain_id),
                status=_unset(status),
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            TreasuryList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_sweeps_page(
        self,
        *,
        chain_id: int | None = None,
        forwarder: str | None = None,
        token: str | None = None,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_sweeps.sync_detailed,
                client=self._client,
                chain_id=_unset(chain_id),
                forwarder=_unset(forwarder),
                token=_unset(token),
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            SweepList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def list_forwarders_page(
        self,
        *,
        chain_id: int | None = None,
        quote: str | None = None,
        deposit_address: str | None = None,
        sweepable: str | None = None,
        limit: int = 100,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
        starting_after: str | None = None,
    ) -> dict[str, Any]:
        _check_limit(limit)
        return self._page(
            partial(
                list_forwarders.sync_detailed,
                client=self._client,
                chain_id=_unset(chain_id),
                quote=_unset(quote),
                deposit_address=_unset(deposit_address),
                sweepable=_unset(sweepable),
                limit=limit,
                starting_after=_unset(starting_after),
            ),
            ForwarderList,
            starting_after=starting_after,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
        )

    def _page(
        self,
        operation: Callable[[], Response[Any]],
        kind: type[Any],
        *,
        starting_after: str | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> dict[str, Any]:
        listed = self._call(
            operation, kind, request_deadline=request_deadline, upgrade_tolerance=upgrade_tolerance
        )
        if type(listed.has_more) is not bool or not isinstance(listed.data, list):
            raise ResponseValidationError("malformed list page")
        if listed.has_more and not listed.data:
            raise ResponseValidationError("empty continuing page")
        ids = [item.id for item in listed.data]
        if any(not isinstance(cursor, str) or not cursor for cursor in ids):
            raise ResponseValidationError("invalid page cursor")
        if len(set(ids)) != len(ids) or starting_after in ids:
            raise ResponseValidationError("repeated page cursor")
        data = []
        for item in listed.data:
            if isinstance(item, Quote):
                self._checked(item)
            elif isinstance(item, DepositAddress):
                self._checked_deposit_address(item)
            data.append(item)
        return {"data": data, "has_more": listed.has_more}

    def _checked(self, quote: Quote) -> Quote:
        """Raises unless an open quote's address is the one derived from the pinned forwarder
        and account over the pinned treasury of its chain, and the quote names that treasury."""
        if quote.status != "open":
            return quote
        where = f"quote {quote.id}"
        pins = self._pins(where)
        if pins is None:
            return quote
        factory, implementation, account = pins
        treasury = self._treasury(quote.chain_id, quote.treasury, where)
        if quote.deposit_address_version is None or quote.deposit_address_version < 1:
            raise AddressMismatchError(f"{where} has no valid deposit-address version")
        derived = deposit_address(
            factory,
            implementation,
            treasury,
            account=account,
            client_reference_id=quote.client_reference_id,
            livemode=quote.livemode,
            version=quote.deposit_address_version,
        )
        if not same_address(derived, quote.address):
            raise AddressMismatchError(f"quote {quote.id} has an address the account cannot derive")
        return quote

    def _checked_deposit_address(self, address: DepositAddress) -> DepositAddress:
        """Raises unless every network of an active deposit address is the address derived from
        the pinned forwarder and account over the pinned treasury of its chain, and the network
        names that treasury. A retired address may pay a treasury since replaced, so it is not
        checked."""
        if address.status != "active":
            return address
        pins = self._pins(f"deposit address {address.id}")
        if pins is None:
            return address
        factory, implementation, account = pins
        if not address.networks:
            raise AddressMismatchError("active deposit address has no networks")
        chains: set[int] = set()
        for network in address.networks:
            if network.chain_id in chains:
                raise ResponseValidationError("duplicate address network")
            chains.add(network.chain_id)
            where = f"deposit address {address.id} on chain {network.chain_id}"
            treasury = self._treasury(network.chain_id, network.treasury, where)
            derived = deposit_address(
                factory,
                implementation,
                treasury,
                account=account,
                livemode=address.livemode,
                client_reference_id=address.client_reference_id,
                version=address.version,
            )
            if not same_address(derived, network.address) or (
                isinstance(address.address, str) and not same_address(derived, address.address)
            ):
                raise AddressMismatchError(f"{where} is not one the account can derive")
        return address

    def _pins(self, where: str) -> tuple[str, str, str] | None:
        """The pinned `(factory, implementation, account)` an address is derived from; `None`
        to skip the check, only in test mode without a pinned forwarder. A live key fails
        closed without its pins: the account must be pinned too, not read from the service."""
        if self.livemode and (
            self.forwarder is None or self.treasuries is None or not self._account_pinned
        ):
            raise AddressMismatchError(
                f"{where}: live mode requires the pinned account, forwarder, and treasuries"
            )
        if self.forwarder is None:
            return None
        factory, implementation = self.forwarder
        return factory, implementation, self.account_id()

    def _treasury(self, chain_id: int, treasury: str, where: str) -> str:
        """The treasury an address of `chain_id` is derived from: the pinned one, never the
        response's, which must name it. Only in test mode without pinned treasuries is the
        response's used, with a warning."""
        if self.treasuries is None:
            warnings.warn(
                f"{where}: no pinned treasuries; the service's treasury {treasury} is trusted "
                "(test mode only)",
                UnpinnedTreasuryWarning,
                stacklevel=4,
            )
            return treasury
        pinned = self.treasuries.get(chain_id)
        if pinned is None or not same_address(pinned, treasury):
            raise AddressMismatchError(f"{where} pays a treasury that is not the pinned one")
        return pinned
