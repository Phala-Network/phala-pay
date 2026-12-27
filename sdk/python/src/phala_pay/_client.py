"""`PhalaPay`: the Phala Pay merchant API as Stripe-style resources."""

from __future__ import annotations

import os
from collections.abc import Mapping
from pathlib import Path

import httpx

from ._export import export_account
from ._generated.models import Quote
from ._origin import normalize_origin
from ._pins import AddressPins, Pins, key_livemode, parse_pins
from ._resources import (
    AccountResource,
    ApiKeys,
    Attestation,
    BalanceResource,
    ConfigResource,
    DepositAddresses,
    Deposits,
    Events,
    Forwarders,
    PaymentSettingsResource,
    Quotes,
    Refunds,
    Sweeps,
    Treasuries,
    WebhookEndpoints,
)
from ._transport import Transport
from ._trust import Trust
from .errors import ConfigurationError
from .events import BoundWebhook


class PhalaPay:
    """A client for one account and mode, authenticated with its API key.

        pay = PhalaPay.from_env()
        quote = pay.quotes.create(client_reference_id="team-42", amount=2500,
                                  chain_id=11155111, asset="pha")
        return {"checkout": pay.checkout_params(quote)}

    Set `PHALA_PAY_API_KEY` to a restricted key (`ppay_rk_…`, recommended for a production
    server) or a secret key (`ppay_sk_…`, for administration), and `PHALA_PAY_PINS` to the
    encoded pins from setup. The key selects the account and mode; pins bind the API origin,
    account, forwarder, treasuries, and webhook keys. You can also pass them explicitly with
    `PhalaPay(api_key, pins=pins)`.

    Every quote and deposit address is recomputed from your pins before it is returned. The
    service's treasury is never trusted, and an address you cannot derive raises
    `AddressMismatchError` (fail closed).

    Requests that fail with a transport error, `429` (after its `Retry-After`), or `5xx` are
    retried with backoff; `POST`s reuse one `Idempotency-Key` across retries, so a retry never
    creates a second object, and a response the service saved for the key (even a `500`) is
    returned as it was, not retried. A failed request raises `ApiError` with the service's
    `code`, `param`, `doc_url`, and `request_id`.
    """

    def __init__(
        self,
        api_key: str,
        *,
        pins: Pins | AddressPins | str,
        api_base: str | None = None,
        timeout: float = 15.0,
        max_attempts: int = 4,
        request_deadline: float | None = None,
        upgrade_tolerance: bool = False,
        transport: httpx.BaseTransport | None = None,
    ) -> None:
        self._pins = _parsed(pins)
        if self._pins.livemode != key_livemode(api_key):
            raise ConfigurationError("API key mode does not match pins")
        if (
            api_base is not None
            and normalize_origin(api_base, test=not self._pins.livemode) != self._pins.api_base
        ):
            raise ConfigurationError("api_base does not match pins")
        trust = Trust(self._pins)
        self._transport = Transport(
            self._pins.api_base,
            api_key,
            verify=trust.verify,
            timeout=timeout,
            max_attempts=max_attempts,
            request_deadline=request_deadline,
            upgrade_tolerance=upgrade_tolerance,
            transport=transport,
        )
        self.account = AccountResource(self._transport, trust)
        self.payment_settings = PaymentSettingsResource(self._transport, trust)
        self.config = ConfigResource(self._transport, trust)
        self.quotes = Quotes(self._transport, trust)
        self.deposits = Deposits(self._transport, trust)
        self.deposit_addresses = DepositAddresses(self._transport, trust)
        self.refunds = Refunds(self._transport, trust)
        self.balance = BalanceResource(self._transport, trust)
        self.sweeps = Sweeps(self._transport, trust)
        self.forwarders = Forwarders(self._transport, trust)
        self.treasuries = Treasuries(self._transport, trust)
        self.api_keys = ApiKeys(self._transport, trust)
        self.webhook_endpoints = WebhookEndpoints(self._transport, trust)
        self.events = Events(self._transport, trust)
        self.attestation = Attestation(self._transport, trust)
        self.webhooks = BoundWebhook(self._pins)

    @classmethod
    def from_env(
        cls, env: Mapping[str, str] | None = None, *, api_base: str | None = None
    ) -> PhalaPay:
        values = os.environ if env is None else env
        for name in ("PHALA_PAY_API_KEY", "PHALA_PAY_PINS"):
            if not values.get(name):
                raise ConfigurationError(f"missing {name}: run `phala-pay setup`")
        return cls(values["PHALA_PAY_API_KEY"], pins=values["PHALA_PAY_PINS"], api_base=api_base)

    @property
    def pins(self) -> Pins | AddressPins:
        return self._pins

    @property
    def livemode(self) -> bool:
        return self._pins.livemode

    def checkout_params(self, quote: Quote) -> dict[str, str]:
        """The `<Checkout>` parameters of a quote this client created and still holds."""
        return self.quotes._checkout_params(quote)

    def export_account(self, directory: str | Path) -> dict[str, int]:
        """Writes every object of the key's account and mode to `directory`, one JSON file per
        resource, and returns the counts (design §13). `forwarders.json` keeps funds sweepable
        without Phala Pay."""
        return export_account(self, directory)

    def close(self) -> None:
        self._transport.close()

    def __enter__(self) -> PhalaPay:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


def _parsed(pins: Pins | AddressPins | str) -> Pins | AddressPins:
    try:
        parsed = parse_pins(pins) if isinstance(pins, str) else pins
    except ValueError as error:
        raise ConfigurationError(f"invalid pins: {error}") from error
    if not isinstance(parsed, AddressPins):
        raise ConfigurationError("invalid pins")
    return parsed
