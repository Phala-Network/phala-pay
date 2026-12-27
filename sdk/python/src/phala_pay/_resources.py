"""The API's resources: each method is one operation of `crates/topup/openapi.json`."""

from __future__ import annotations

from collections.abc import Iterator, Mapping, Sequence
from typing import Any, Unpack
from weakref import ReferenceType, ref

from ._generated.models import (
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
from ._generated.types import UNSET, Unset
from ._resource import Resource, _iterate, _segment
from ._transport import RequestOptions, Transport
from ._trust import Trust
from ._types import (
    DepositAddressStatus,
    DepositStatus,
    EventType,
    Metadata,
    QuoteStatus,
    RefundStatus,
    TreasuryStatus,
)
from .attestation import verify_attestation_binding
from .errors import ResponseValidationError
from .treasury import sign_treasury_challenge


class AccountResource(Resource):
    def retrieve(
        self,
        **options: Unpack[RequestOptions],
    ) -> AccountObject:
        """The key's account, in the key's mode."""
        return self._request("GET", "/v1/account", AccountObject, options)

    def pause_quotes(
        self,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> AccountObject:
        """Stops issuing quotes, deposit addresses, and networks in both modes, for an
        emergency; existing addresses keep being credited."""
        return self._request(
            "POST",
            "/v1/account/pause",
            AccountObject,
            options,
            body=AccountSelfPauseRequest(scopes=["quotes"]),
            idempotency_key=idempotency_key,
        )

    def resume_quotes(
        self,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> AccountObject:
        """Lifts your own `quotes` pause; an operator's pause stays."""
        return self._request(
            "POST",
            "/v1/account/resume",
            AccountObject,
            options,
            body=AccountSelfPauseRequest(scopes=["quotes"]),
            idempotency_key=idempotency_key,
        )

    def roll_webhook_key(
        self,
        *,
        expires_in: int = 172_800,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> AccountObject:
        """Rolls this mode's webhook signing key; the old one signs beside it for `expires_in`
        seconds: 48 hours (the default) to 7 days live, `0` to 7 days in test mode. Pin the new
        public key from `attestation.retrieve` before the old one expires."""
        return self._request(
            "POST",
            "/v1/account/webhook_keys/roll",
            AccountObject,
            options,
            body=RollWebhookKeyRequest(expires_in=expires_in),
            idempotency_key=idempotency_key,
        )


class PaymentSettingsResource(Resource):
    def retrieve(
        self,
        **options: Unpack[RequestOptions],
    ) -> PaymentSettingsObject:
        """What the account accepts in the key's mode and on what terms, with the operator's
        catalog and bounds in `available`; a new account accepts nothing."""
        return self._request("GET", "/v1/payment_settings", PaymentSettingsObject, options)

    def update(
        self,
        *,
        chains: Sequence[Mapping[str, Any]] | Unset = UNSET,
        quote_creations_per_customer_per_minute: int | Unset | None = UNSET,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> PaymentSettingsObject:
        """Sets the chains and assets the account accepts, replacing the list when given, with a
        per-chain `confirmations` and per-asset terms within the operator's bounds; a parameter not
        given is unchanged. Send the complete configuration after a service restore."""
        body = UpdatePaymentSettingsRequest(
            chains=UNSET
            if isinstance(chains, Unset)
            else [PaymentSettingsChain.from_dict(dict(chain)) for chain in chains],
            quote_creations_per_customer_per_minute=quote_creations_per_customer_per_minute,
        )
        return self._request(
            "POST",
            "/v1/payment_settings",
            PaymentSettingsObject,
            options,
            body=body,
            idempotency_key=idempotency_key,
        )


class ConfigResource(Resource):
    def retrieve(
        self,
        **options: Unpack[RequestOptions],
    ) -> Config:
        """The payable assets, limits, quote terms, and confirmations, for the product's UI."""
        return self._request("GET", "/v1/config", Config, options)


class Quotes(Resource):
    def __init__(self, transport: Transport, trust: Trust) -> None:
        super().__init__(transport, trust)
        self._issued: dict[int, tuple[ReferenceType[Quote], str]] = {}

    def create(
        self,
        *,
        client_reference_id: str,
        amount: int,
        chain_id: int,
        asset: str,
        currency: str = "usd",
        idempotency_key: str | None = None,
        metadata: Mapping[str, str] | None = None,
        **options: Unpack[RequestOptions],
    ) -> Quote:
        """Quotes `amount` cents for the customer `client_reference_id`, payable in `asset` on
        `chain_id`.

        Only this response carries `client_secret`, the value the payer's browser needs, beside
        the recomputed `address` to pass as `<Checkout expectedAddress>`. Pass an
        `idempotency_key` of your own (for example your order id) to resume a checkout: for 24
        hours a repeat of the same request replays the first response, the same quote and the
        same `client_secret` included.

        `metadata` is Stripe's: up to 50 string pairs for your own use, such as your order id,
        copied to the deposit that pays the quote. Do not store sensitive information in it.
        """
        body = CreateQuoteRequest(
            client_reference_id=client_reference_id,
            amount=amount,
            currency=currency,
            chain_id=chain_id,
            asset=asset,
            metadata=_metadata(metadata),
        )
        quote = self._request(
            "POST", "/v1/quotes", Quote, options, body=body, idempotency_key=idempotency_key
        )
        if isinstance(quote.client_secret, str):
            issued, key = self._issued, id(quote)
            issued[key] = (ref(quote, lambda _: issued.pop(key, None)), quote.client_secret)
        return quote

    def _checkout_params(self, quote: Quote) -> dict[str, str]:
        """The browser's parameters of an open quote, only as `create` returned it: the object
        itself, its secret unchanged, and its account, mode, and address checked again."""
        issued, secret = self._issued.get(id(quote), (None, ""))
        if (
            issued is None
            or issued() is not quote
            or quote.status != "open"
            or not secret
            or quote.client_secret != secret
        ):
            raise ResponseValidationError(
                "quote must be an open quote created by this client with a client secret"
            )
        self._trust.verify_identity(quote)
        self._trust.verify_addresses(quote)
        return {
            "clientSecret": secret,
            "expectedAddress": quote.address,
            "apiBase": self._trust.pins.api_base,
        }

    def retrieve(
        self,
        quote_id: str,
        *,
        expand: Sequence[str] | None = None,
        **options: Unpack[RequestOptions],
    ) -> Quote:
        return self._request(
            "GET",
            f"/v1/quotes/{_segment(quote_id)}",
            Quote,
            options,
            query={"expand[]": None if expand is None else list(expand)},
        )

    def list(
        self,
        *,
        client_reference_id: str | None = None,
        status: QuoteStatus | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Iterator[Quote]:
        """Yields every matching quote, newest first, fetching pages as it goes."""
        return _iterate(
            self.list_page,
            starting_after,
            options,
            client_reference_id=client_reference_id,
            status=status,
            limit=limit,
        )

    def list_page(
        self,
        *,
        client_reference_id: str | None = None,
        status: QuoteStatus | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/quotes",
            QuoteList,
            options,
            {
                "client_reference_id": client_reference_id,
                "status": status,
                "limit": limit,
                "starting_after": starting_after,
            },
        )

    def update(
        self,
        quote_id: str,
        *,
        metadata: Metadata | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Quote:
        """Merges `metadata` into the quote's: a key set to `""` is unset, and `metadata=""`
        unsets every key."""
        return self._request(
            "POST",
            f"/v1/quotes/{_segment(quote_id)}",
            Quote,
            options,
            body=UpdateMetadataRequest(metadata=_metadata(metadata)),
            idempotency_key=idempotency_key,
        )

    def cancel(
        self,
        quote_id: str,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Quote:
        """Cancels an open quote no payment has reached; repeating it returns the canceled quote."""
        return self._request(
            "POST",
            f"/v1/quotes/{_segment(quote_id)}/cancel",
            Quote,
            options,
            idempotency_key=idempotency_key,
        )

    def check(self, quote_id: str, **options: Unpack[RequestOptions]) -> QuoteCheck:
        """Requests immediate address discovery; continue polling the quote."""
        return self._request(
            "POST", f"/v1/quotes/{_segment(quote_id)}/check", QuoteCheck, options, status=202
        )

    def submit_transaction(
        self,
        quote_id: str,
        *,
        transaction_hash: str,
        **options: Unpack[RequestOptions],
    ) -> TransactionSubmission:
        """Forwards a quote hint; poll the quote to determine payment status."""
        return self._request(
            "POST",
            f"/v1/quotes/{_segment(quote_id)}/transactions",
            TransactionSubmission,
            options,
            body=SubmitQuoteTransactionRequest(transaction_hash=transaction_hash),
            status=202,
        )


class Deposits(Resource):
    # Before `list`, whose name would shadow the builtin in later annotations.
    def retrieve(
        self,
        deposit_id: str,
        *,
        expand: Sequence[str] | None = None,
        **options: Unpack[RequestOptions],
    ) -> Deposit:
        return self._request(
            "GET",
            f"/v1/deposits/{_segment(deposit_id)}",
            Deposit,
            options,
            query={"expand[]": None if expand is None else list(expand)},
        )

    def update(
        self,
        deposit_id: str,
        *,
        metadata: Metadata | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Deposit:
        """Merges `metadata` into the deposit's, which started as a copy of its quote's or its
        deposit address's; theirs are left unchanged."""
        return self._request(
            "POST",
            f"/v1/deposits/{_segment(deposit_id)}",
            Deposit,
            options,
            body=UpdateMetadataRequest(metadata=_metadata(metadata)),
            idempotency_key=idempotency_key,
        )

    def list(
        self,
        *,
        client_reference_id: str | None = None,
        quote: str | None = None,
        deposit_address: str | None = None,
        status: DepositStatus | None = None,
        tx_hash: str | None = None,
        created_gt: int | None = None,
        created_gte: int | None = None,
        created_lt: int | None = None,
        created_lte: int | None = None,
        expand: Sequence[str] | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Iterator[Deposit]:
        """Yields every matching deposit, newest first, fetching pages as it goes. `created_*`
        are Unix seconds (Stripe's `created[gt|gte|lt|lte]`)."""
        return _iterate(
            self.list_page,
            starting_after,
            options,
            client_reference_id=client_reference_id,
            quote=quote,
            deposit_address=deposit_address,
            status=status,
            tx_hash=tx_hash,
            created_gt=created_gt,
            created_gte=created_gte,
            created_lt=created_lt,
            created_lte=created_lte,
            expand=None if expand is None else list(expand),
            limit=limit,
        )

    def list_page(
        self,
        *,
        client_reference_id: str | None = None,
        quote: str | None = None,
        deposit_address: str | None = None,
        status: DepositStatus | None = None,
        tx_hash: str | None = None,
        created_gt: int | None = None,
        created_gte: int | None = None,
        created_lt: int | None = None,
        created_lte: int | None = None,
        expand: Sequence[str] | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/deposits",
            DepositList,
            options,
            {
                "client_reference_id": client_reference_id,
                "quote": quote,
                "deposit_address": deposit_address,
                "status": status,
                "tx_hash": tx_hash,
                "created[gt]": created_gt,
                "created[gte]": created_gte,
                "created[lt]": created_lt,
                "created[lte]": created_lte,
                "limit": limit,
                "starting_after": starting_after,
                "expand[]": None if expand is None else list(expand),
            },
        )


class DepositAddresses(Resource):
    """A customer's persistent deposit address: one address for every supported token on every
    supported network. Show it like a bank account number; any amount of a supported token sent
    to it is credited at the market rate when it arrives. `networks` lists each chain's address
    (the same wherever the treasury is the same; `address` is it when all agree) and tokens, and
    `payments` the transfers seen and recorded in the last 24 hours.

    `phala_pay.deposit_address(...)` recomputes any version offline from its salt inputs and a
    network's treasury.
    """

    def create(
        self,
        *,
        client_reference_id: str,
        metadata: Metadata | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> DepositAddress:
        """Returns the customer's active address, recomputed; the same call keeps returning it
        until it is rotated, and adds a network supported since. Each response carries a new
        `client_secret` for the customer's page (`<DepositAddress clientSecret>`) to follow
        payments. `metadata` is merged into the address's; each deposit to it starts with a
        copy, and a rotation carries it to the next address."""
        return self._request(
            "POST",
            "/v1/deposit_addresses",
            DepositAddress,
            options,
            body=CreateDepositAddressRequest(
                client_reference_id=client_reference_id, metadata=_metadata(metadata)
            ),
            idempotency_key=idempotency_key,
        )

    def update(
        self,
        deposit_address_id: str,
        *,
        metadata: Metadata | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> DepositAddress:
        """Merges `metadata` into the address's (a key set to `""` is unset, `""` unsets all)."""
        return self._request(
            "POST",
            f"/v1/deposit_addresses/{_segment(deposit_address_id)}",
            DepositAddress,
            options,
            body=UpdateMetadataRequest(metadata=_metadata(metadata)),
            idempotency_key=idempotency_key,
        )

    def retrieve(
        self,
        deposit_address_id: str,
        **options: Unpack[RequestOptions],
    ) -> DepositAddress:
        return self._request(
            "GET", f"/v1/deposit_addresses/{_segment(deposit_address_id)}", DepositAddress, options
        )

    def list(
        self,
        *,
        client_reference_id: str | None = None,
        status: DepositAddressStatus | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Iterator[DepositAddress]:
        """Yields every matching deposit address, newest first, fetching pages as it goes."""
        return _iterate(
            self.list_page,
            starting_after,
            options,
            client_reference_id=client_reference_id,
            status=status,
            limit=limit,
        )

    def list_page(
        self,
        *,
        client_reference_id: str | None = None,
        status: DepositAddressStatus | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/deposit_addresses",
            DepositAddressList,
            options,
            {
                "client_reference_id": client_reference_id,
                "status": status,
                "limit": limit,
                "starting_after": starting_after,
            },
        )

    def rotate(
        self,
        deposit_address_id: str,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> DepositAddress:
        """Retires the address and returns the customer's new one, a new address on every
        network; the retired address is still credited, so stop showing it rather than telling
        the customer it is invalid."""
        return self._request(
            "POST",
            f"/v1/deposit_addresses/{_segment(deposit_address_id)}/rotate",
            DepositAddress,
            options,
            idempotency_key=idempotency_key,
        )

    def submit_transaction(
        self,
        deposit_address_id: str,
        *,
        transaction_hash: str,
        chain_id: int,
        **options: Unpack[RequestOptions],
    ) -> TransactionSubmission:
        """Forwards a hint on an issued network without exposing a payment result."""
        return self._request(
            "POST",
            f"/v1/deposit_addresses/{_segment(deposit_address_id)}/transactions",
            TransactionSubmission,
            options,
            body=SubmitDepositAddressTransactionRequest(
                transaction_hash=transaction_hash, chain_id=chain_id
            ),
            status=202,
        )


class Refunds(Resource):
    def create(
        self,
        *,
        deposit: str,
        destination_address: str,
        amount_atomic: int | None = None,
        idempotency_key: str | None = None,
        metadata: Mapping[str, str] | None = None,
        **options: Unpack[RequestOptions],
    ) -> Refund:
        """Creates a pending refund of a final `deposit` (its unrefunded remainder unless
        `amount_atomic` is given) to an address the customer controls; pay it from its
        `treasury`, then call `mark_paid`."""
        return self._request(
            "POST",
            "/v1/refunds",
            Refund,
            options,
            body=CreateRefundRequest(
                deposit=deposit,
                destination_address=destination_address,
                amount_atomic=UNSET if amount_atomic is None else str(amount_atomic),
                metadata=_metadata(metadata),
            ),
            idempotency_key=idempotency_key,
        )

    def mark_paid(
        self,
        refund_id: str,
        *,
        transaction_hash: str,
        receipt_log_index: int | None = None,
        replacement_transaction_hash: str | None = None,
        original_signed_transaction: str | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Refund:
        """Attaches the transaction that pays the refund; it is verified at finality. From then
        on the refund cannot be canceled: it stays pending until it succeeds, or fails when the
        transaction does not pay it or is proven dropped."""
        return self._request(
            "POST",
            f"/v1/refunds/{_segment(refund_id)}/mark_paid",
            Refund,
            options,
            body=MarkRefundPaidRequest(
                transaction_hash=transaction_hash,
                original_signed_transaction=_unset(original_signed_transaction),
                replacement_transaction_hash=_unset(replacement_transaction_hash),
                receipt_log_index=_unset(receipt_log_index),
            ),
            idempotency_key=idempotency_key,
        )

    def cancel(
        self,
        refund_id: str,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Refund:
        """Cancels a pending refund."""
        return self._request(
            "POST",
            f"/v1/refunds/{_segment(refund_id)}/cancel",
            Refund,
            options,
            idempotency_key=idempotency_key,
        )

    def retrieve(
        self,
        refund_id: str,
        *,
        expand: Sequence[str] | None = None,
        **options: Unpack[RequestOptions],
    ) -> Refund:
        return self._request(
            "GET",
            f"/v1/refunds/{_segment(refund_id)}",
            Refund,
            options,
            query={"expand[]": None if expand is None else list(expand)},
        )

    def update(
        self,
        refund_id: str,
        *,
        metadata: Metadata | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Refund:
        """Merges `metadata` into the refund's."""
        return self._request(
            "POST",
            f"/v1/refunds/{_segment(refund_id)}",
            Refund,
            options,
            body=UpdateMetadataRequest(metadata=_metadata(metadata)),
            idempotency_key=idempotency_key,
        )

    def list(
        self,
        *,
        deposit: str | None = None,
        status: RefundStatus | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Iterator[Refund]:
        """Yields every matching refund, newest first, fetching pages as it goes."""
        return _iterate(
            self.list_page,
            starting_after,
            options,
            deposit=deposit,
            status=status,
            limit=limit,
        )

    def list_page(
        self,
        *,
        deposit: str | None = None,
        status: RefundStatus | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/refunds",
            RefundList,
            options,
            {
                "deposit": deposit,
                "status": status,
                "limit": limit,
                "starting_after": starting_after,
            },
        )


class BalanceResource(Resource):
    def retrieve(
        self,
        **options: Unpack[RequestOptions],
    ) -> Balance:
        """What the account's forwarders hold, per chain and token, and the final part of it."""
        return self._request("GET", "/v1/balance", Balance, options)


class Sweeps(Resource):
    """Sweeps: finalized `Flushed` events that moved a forwarder's balance to its treasury.
    Build the `flush` calls offline with `phala_pay.flush_transactions` from
    `forwarders.list(sweepable=token)`, and for a Safe treasury write them with
    `phala_pay.safe_batch`."""

    def list(
        self,
        *,
        chain_id: int | None = None,
        forwarder: str | None = None,
        token: str | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Iterator[Sweep]:
        """Yields the sweeps, newest first, fetching pages as it goes."""
        return _iterate(
            self.list_page,
            starting_after,
            options,
            chain_id=chain_id,
            forwarder=forwarder,
            token=token,
            limit=limit,
        )

    def list_page(
        self,
        *,
        chain_id: int | None = None,
        forwarder: str | None = None,
        token: str | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/sweeps",
            SweepList,
            options,
            {
                "chain_id": chain_id,
                "forwarder": forwarder,
                "token": token,
                "limit": limit,
                "starting_after": starting_after,
            },
        )


class Forwarders(Resource):
    def list(
        self,
        *,
        chain_id: int | None = None,
        quote: str | None = None,
        deposit_address: str | None = None,
        sweepable: str | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Iterator[Forwarder]:
        """Yields the account's forwarders with their `(factory, salt, treasury)`: all of them, or
        those of one `quote` or `deposit_address`; with `sweepable` (a token contract), only those
        safe to sweep of it."""
        return _iterate(
            self.list_page,
            starting_after,
            options,
            chain_id=chain_id,
            quote=quote,
            deposit_address=deposit_address,
            sweepable=sweepable,
            limit=limit,
        )

    def list_page(
        self,
        *,
        chain_id: int | None = None,
        quote: str | None = None,
        deposit_address: str | None = None,
        sweepable: str | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/forwarders",
            ForwarderList,
            options,
            {
                "chain_id": chain_id,
                "quote": quote,
                "deposit_address": deposit_address,
                "sweepable": sweepable,
                "limit": limit,
                "starting_after": starting_after,
            },
        )


class Treasuries(Resource):
    """Treasuries, proven through the API (design D10): an EOA signs the challenge with
    `set_eoa`; a Safe's owners sign it as a Safe message and `create` submits it
    (docs/integration.md, "Set a Safe as treasury")."""

    def challenge(
        self,
        *,
        chain_id: int,
        address: str,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> TreasuryChallenge:
        """The EIP-4361 message that proves `address` as the treasury of `chain_id`."""
        return self._request(
            "POST",
            "/v1/treasuries/challenge",
            TreasuryChallenge,
            options,
            body=CreateTreasuryChallengeRequest(chain_id=chain_id, address=address),
            idempotency_key=idempotency_key,
        )

    def create(
        self,
        *,
        chain_id: int,
        message: str,
        signature: str,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Treasury:
        """Submits a signed challenge `message`. A chain's first treasury applies at once; a later
        live change is `pending` for 48 hours, then applies unless canceled."""
        return self._request(
            "POST",
            "/v1/treasuries",
            Treasury,
            options,
            body=CreateTreasuryRequest(chain_id=chain_id, message=message, signature=signature),
            idempotency_key=idempotency_key,
        )

    def set_eoa(self, *, chain_id: int, address: str, private_key: str | bytes) -> Treasury:
        """Proves the EOA `address` as the treasury of `chain_id`: requests a challenge, signs it
        with `private_key` (which must be `address`'s; needs `phala-pay[eoa]`), and submits it."""
        challenge = self.challenge(chain_id=chain_id, address=address)
        signature = sign_treasury_challenge(challenge.message, private_key, address=address)
        return self.create(chain_id=chain_id, message=challenge.message, signature=signature)

    def retrieve(
        self,
        treasury_id: str,
        **options: Unpack[RequestOptions],
    ) -> Treasury:
        return self._request("GET", f"/v1/treasuries/{_segment(treasury_id)}", Treasury, options)

    def list(
        self,
        *,
        chain_id: int | None = None,
        status: TreasuryStatus | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> list[Treasury]:
        """The treasuries of this mode, newest first."""
        return list(
            _iterate(
                self.list_page,
                starting_after,
                options,
                chain_id=chain_id,
                status=status,
                limit=limit,
            )
        )

    def list_page(
        self,
        *,
        chain_id: int | None = None,
        status: TreasuryStatus | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/treasuries",
            TreasuryList,
            options,
            {
                "chain_id": chain_id,
                "status": status,
                "limit": limit,
                "starting_after": starting_after,
            },
        )

    def cancel(
        self,
        treasury_id: str,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Treasury:
        """Cancels a pending treasury change before it applies."""
        return self._request(
            "POST",
            f"/v1/treasuries/{_segment(treasury_id)}/cancel",
            Treasury,
            options,
            idempotency_key=idempotency_key,
        )

    def pause(
        self,
        treasury_id: str,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Treasury:
        """Pauses crediting of deposits to every forwarder over the treasury, for an incident
        such as a compromised former treasury: they stay `pending` until `resume`."""
        return self._request(
            "POST",
            f"/v1/treasuries/{_segment(treasury_id)}/pause",
            Treasury,
            options,
            idempotency_key=idempotency_key,
        )

    def resume(
        self,
        treasury_id: str,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Treasury:
        """Lifts your crediting pause; an operator's pause stays."""
        return self._request(
            "POST",
            f"/v1/treasuries/{_segment(treasury_id)}/resume",
            Treasury,
            options,
            idempotency_key=idempotency_key,
        )


class ApiKeys(Resource):
    def create(
        self,
        *,
        name: str = "",
        permissions: Sequence[str] | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> ApiKeyObject:
        """A new key of this mode; its `secret` is in this response only. With `permissions`
        (such as `["quotes.write", "deposit_addresses.write", "deposits.read", "events.read",
        "refunds.read", "account.read"]`) it is a restricted key, `ppay_rk_…`, which never
        manages keys, treasuries, webhook endpoints, webhook keys, or account settings: run
        production with one and keep the secret key offline."""
        return self._request(
            "POST",
            "/v1/api_keys",
            ApiKeyObject,
            options,
            body=CreateApiKeyRequest(name=name)
            if permissions is None
            else CreateApiKeyRequest(name=name, type_="restricted", permissions=list(permissions)),
            idempotency_key=idempotency_key,
        )

    def retrieve(
        self,
        api_key_id: str,
        **options: Unpack[RequestOptions],
    ) -> ApiKeyObject:
        return self._request("GET", f"/v1/api_keys/{_segment(api_key_id)}", ApiKeyObject, options)

    def list(
        self,
        *,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> list[ApiKeyObject]:
        """This mode's keys, without their secrets."""
        return list(
            _iterate(
                self.list_page,
                starting_after,
                options,
                limit=limit,
            )
        )

    def list_page(
        self,
        *,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/api_keys",
            ApiKeyList,
            options,
            {
                "limit": limit,
                "starting_after": starting_after,
            },
        )

    def roll(
        self,
        api_key_id: str,
        *,
        expires_in: int = 0,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> ApiKeyObject:
        """A replacement key of the same kind and permissions with its `secret`; the old one
        works for `expires_in` seconds."""
        return self._request(
            "POST",
            f"/v1/api_keys/{_segment(api_key_id)}/roll",
            ApiKeyObject,
            options,
            body=RollApiKeyRequest(expires_in=expires_in),
            idempotency_key=idempotency_key,
        )

    def revoke(
        self,
        api_key_id: str,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> ApiKeyObject:
        return self._request(
            "DELETE",
            f"/v1/api_keys/{_segment(api_key_id)}",
            ApiKeyObject,
            options,
            idempotency_key=idempotency_key,
        )


class WebhookEndpoints(Resource):
    def create(
        self,
        *,
        url: str,
        enabled_events: list[str],
        description: str | None = None,
        metadata: Mapping[str, str] | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> WebhookEndpointObject:
        """Registers `url` for `enabled_events` (`["*"]` for all). Account events (`account.*`,
        `api_key.*`, `webhook_endpoint.*`) reach every enabled endpoint whatever it lists."""
        return self._request(
            "POST",
            "/v1/webhook_endpoints",
            WebhookEndpointObject,
            options,
            body=CreateWebhookEndpointRequest(
                url=url,
                enabled_events=enabled_events,
                description=_unset(description),
                metadata=_metadata(metadata),
            ),
            idempotency_key=idempotency_key,
        )

    def retrieve(
        self,
        endpoint_id: str,
        **options: Unpack[RequestOptions],
    ) -> WebhookEndpointObject:
        return self._request(
            "GET", f"/v1/webhook_endpoints/{_segment(endpoint_id)}", WebhookEndpointObject, options
        )

    def update(
        self,
        endpoint_id: str,
        *,
        url: str | None = None,
        enabled_events: list[str] | None = None,
        description: str | None = None,
        disabled: bool | None = None,
        metadata: Metadata | None = None,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> WebhookEndpointObject:
        return self._request(
            "POST",
            f"/v1/webhook_endpoints/{_segment(endpoint_id)}",
            WebhookEndpointObject,
            options,
            body=UpdateWebhookEndpointRequest(
                url=_unset(url),
                enabled_events=_unset(enabled_events),
                description=_unset(description),
                disabled=_unset(disabled),
                metadata=_metadata(metadata),
            ),
            idempotency_key=idempotency_key,
        )

    def delete(
        self,
        endpoint_id: str,
        **options: Unpack[RequestOptions],
    ) -> DeletedWebhookEndpoint:
        return self._request(
            "DELETE",
            f"/v1/webhook_endpoints/{_segment(endpoint_id)}",
            DeletedWebhookEndpoint,
            options,
        )

    def test(
        self,
        endpoint_id: str,
        *,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> EventObjectResponse:
        """Sends a test event to the endpoint."""
        return self._request(
            "POST",
            f"/v1/webhook_endpoints/{_segment(endpoint_id)}/test",
            EventObjectResponse,
            options,
            idempotency_key=idempotency_key,
        )

    def list(
        self,
        *,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Iterator[WebhookEndpointObject]:
        return _iterate(
            self.list_page,
            starting_after,
            options,
            limit=limit,
        )

    def list_page(
        self,
        *,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/webhook_endpoints",
            WebhookEndpointList,
            options,
            {
                "limit": limit,
                "starting_after": starting_after,
            },
        )


class Events(Resource):
    """Events of this mode: every webhook ever sent, and the account's audit log."""

    def retrieve(
        self,
        event_id: str,
        **options: Unpack[RequestOptions],
    ) -> EventObjectResponse:
        return self._request(
            "GET", f"/v1/events/{_segment(event_id)}", EventObjectResponse, options
        )

    def resend(
        self,
        event_id: str,
        *,
        webhook_endpoint: str,
        idempotency_key: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> EventObjectResponse:
        """Delivers the event again to one enabled endpoint."""
        return self._request(
            "POST",
            f"/v1/events/{_segment(event_id)}/resend",
            EventObjectResponse,
            options,
            body=ResendEventRequest(webhook_endpoint=webhook_endpoint),
            idempotency_key=idempotency_key,
        )

    def list(
        self,
        *,
        type: EventType | str | None = None,
        types: Sequence[EventType | str] | None = None,
        delivery_success: bool | None = None,
        created_gt: int | None = None,
        created_gte: int | None = None,
        created_lt: int | None = None,
        created_lte: int | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> Iterator[EventObjectResponse]:
        """Yields events, newest first. `type` filters by one type, such as `deposit.reversed`,
        or a group, `deposit.*`; `types` by up to 20. `delivery_success=False` yields the events
        a webhook endpoint has not received: its `pending_deliveries`, `oldest_pending_at`, and
        `last_attempt` say whether it is keeping up; resend the missed events once it is fixed.
        `data.object` is the object as it was when the event happened; `*.updated` events carry
        `data.previous_attributes`, and events caused by your requests their `request`."""
        return _iterate(
            self.list_page,
            starting_after,
            options,
            type=type,
            types=types,
            delivery_success=delivery_success,
            created_gt=created_gt,
            created_gte=created_gte,
            created_lt=created_lt,
            created_lte=created_lte,
            limit=limit,
        )

    def list_page(
        self,
        *,
        type: EventType | str | None = None,
        types: Sequence[EventType | str] | None = None,
        delivery_success: bool | None = None,
        created_gt: int | None = None,
        created_gte: int | None = None,
        created_lt: int | None = None,
        created_lte: int | None = None,
        limit: int = 100,
        starting_after: str | None = None,
        **options: Unpack[RequestOptions],
    ) -> dict[str, Any]:
        return self._page(
            "/v1/events",
            EventList,
            options,
            {
                "type": type,
                "types[]": None if types is None else list(types),
                "delivery_success": delivery_success,
                "created[gt]": created_gt,
                "created[gte]": created_gte,
                "created[lt]": created_lt,
                "created[lte]": created_lte,
                "limit": limit,
                "starting_after": starting_after,
            },
        )


class Attestation(Resource):
    def retrieve(self, nonce: bytes, **options: Unpack[RequestOptions]) -> AttestationResponse:
        """Attestation evidence binding `nonce` to the webhook keys of this account and mode.

        Raises `AttestationError` unless `report_data` binds `nonce`, the account, the mode, and
        every listed key. Verify the quote with the dstack verifier (`deploy/dstack-verifier.sh`),
        including that its report data is `report_data` zero-padded to 64 bytes, before pinning
        the keys.
        """
        response = self._request(
            "GET", "/v1/attestation", AttestationResponse, options, query={"nonce": nonce.hex()}
        )
        verify_attestation_binding(response, nonce)
        return response


def _unset[V](value: V | None) -> V | Unset:
    return UNSET if value is None else value


def _metadata(metadata: Metadata | None) -> MetadataParamType0 | MetadataClear | Unset:
    if metadata is None:
        return UNSET
    if isinstance(metadata, str):
        if metadata:
            raise ValueError('metadata is a mapping of strings, or "" to unset every key')
        return ""
    return MetadataParamType0.from_dict(dict(metadata))
