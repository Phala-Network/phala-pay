"""What a response must prove before the caller sees it: that it is of the pinned account and
mode, and that every address to pay is the one the pins derive."""

from __future__ import annotations

from collections.abc import Mapping
from typing import Any

from ._generated.models import AccountObject, Deposit, DepositAddress, Quote
from ._generated.types import Unset
from ._pins import AddressPins
from .addresses import deposit_address, same_address
from .errors import AddressMismatchError, ResponseValidationError

# The fields that hold API objects, as in the JS server SDK. Any other, such as metadata, is data.
RESOURCE_FIELDS = ("data", "deposit", "quote", "deposit_address", "object_")


class Trust:
    def __init__(self, pins: AddressPins) -> None:
        self.pins = pins

    def verify(self, value: object) -> None:
        """Raises unless `value`, and each list item, expanded object, and event snapshot in it, is
        of the pinned account and mode, and each address of an open quote or an active deposit
        address is derived from the pinned forwarder and account over the pinned treasury of its
        chain (`AddressMismatchError`). No other quote or address is to be paid; a retired address
        may pay a treasury since replaced."""
        if value is None or isinstance(value, str):  # no object, or only its id
            return
        if isinstance(value, dict):  # an expanded object its model could not parse
            raise ResponseValidationError("malformed response resource")
        self._verify_identity(value)
        self._verify_undeclared(getattr(value, "additional_properties", {}))
        for name in RESOURCE_FIELDS:
            nested = getattr(value, name, None)
            for item in nested if isinstance(nested, list) else (nested,):
                self.verify(item)
        try:
            if isinstance(value, Quote) and value.status == "open":
                self._verify_quote(value)
            elif isinstance(value, DepositAddress) and value.status == "active":
                self._verify_deposit_address(value)
        except (AttributeError, TypeError, ValueError):  # a field of another type or form
            raise ResponseValidationError("malformed response resource") from None

    def _verify_identity(self, value: object) -> None:
        if isinstance(value, Quote | Deposit | DepositAddress):
            for name in ("id", "status", "client_reference_id"):
                if not isinstance(getattr(value, name), str):
                    raise ResponseValidationError("malformed response resource")
        if hasattr(value, "livemode") and (
            type(value.livemode) is not bool or value.livemode != self.pins.livemode
        ):
            raise ResponseValidationError("response mode does not match client")
        if isinstance(value, AccountObject) and value.id != self.pins.account:
            raise ResponseValidationError("response account does not match pins")
        if hasattr(value, "account") and value.account != self.pins.account:
            raise ResponseValidationError("response account does not match pins")
        if (
            isinstance(value, Quote | Deposit)
            and type(value.amount) is not int
            and value.amount is not None
        ):
            raise ResponseValidationError("invalid response amount")

    def _verify_undeclared(self, fields: Mapping[str, Any]) -> None:
        """Checks the fields no model declares: all of an event's snapshot, which an older release
        may have rendered without fields required since. Only one to pay is parsed."""
        if fields.get("livemode", self.pins.livemode) is not self.pins.livemode:
            raise ResponseValidationError("response mode does not match client")
        kind, status = fields.get("object"), fields.get("status")
        account = fields.get("id" if kind == "account" else "account")
        if account is not None and account != self.pins.account:
            raise ResponseValidationError("response account does not match pins")
        payable: type[Quote | DepositAddress]
        if kind == "quote" and status == "open":
            payable = Quote
        elif kind == "deposit_address" and status == "active":
            payable = DepositAddress
        else:
            return
        try:
            snapshot = payable.from_dict(fields)
        except (AttributeError, KeyError, TypeError, ValueError):
            raise ResponseValidationError("malformed response resource") from None
        self.verify(snapshot)

    def _verify_quote(self, quote: Quote) -> None:
        where = f"quote {quote.id}"
        treasury = self._treasury(quote.chain_id, quote.treasury, where)
        if quote.deposit_address_version is None or quote.deposit_address_version < 1:
            raise AddressMismatchError(f"{where} has no valid deposit-address version")
        derived = self._derive(treasury, quote.client_reference_id, quote.deposit_address_version)
        if not same_address(derived, quote.address):
            raise AddressMismatchError(f"{where} has an address the account cannot derive")

    def _verify_deposit_address(self, address: DepositAddress) -> None:
        if not address.networks:
            raise AddressMismatchError("active deposit address has no networks")
        if not isinstance(address.address, str | Unset | None):
            raise TypeError("address")
        chains: set[int] = set()
        for network in address.networks:
            if network.chain_id in chains:
                raise ResponseValidationError("duplicate address network")
            chains.add(network.chain_id)
            where = f"deposit address {address.id} on chain {network.chain_id}"
            treasury = self._treasury(network.chain_id, network.treasury, where)
            derived = self._derive(treasury, address.client_reference_id, address.version)
            if not same_address(derived, network.address) or (
                isinstance(address.address, str) and not same_address(derived, address.address)
            ):
                raise AddressMismatchError(f"{where} is not one the account can derive")

    def _derive(self, treasury: str, client_reference_id: str, version: int) -> str:
        if type(version) is not int:
            raise TypeError("version")
        return deposit_address(
            self.pins.factory,
            self.pins.implementation,
            treasury,
            account=self.pins.account,
            livemode=self.pins.livemode,
            client_reference_id=client_reference_id,
            version=version,
        )

    def _treasury(self, chain_id: int, treasury: str, where: str) -> str:
        """The pinned treasury of `chain_id`, never the response's, which must name it: a
        compromised service could return another treasury with its matching address."""
        if type(chain_id) is not int:
            raise TypeError("chain_id")
        pinned = self.pins.treasuries.get(chain_id)
        if pinned is None:
            raise AddressMismatchError(f"{where}: no treasury pinned for chain {chain_id}")
        if not same_address(pinned, treasury):
            raise AddressMismatchError(f"{where} pays a treasury that is not the pinned one")
        return pinned
