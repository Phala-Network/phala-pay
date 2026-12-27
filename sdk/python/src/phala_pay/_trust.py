"""What a response must prove before the caller sees it: that it is of the pinned account and
mode, and that every address to pay is the one the pins derive."""

from __future__ import annotations

from ._generated.models import AccountObject, Deposit, DepositAddress, Quote
from ._pins import AddressPins
from .addresses import deposit_address, same_address
from .errors import AddressMismatchError, ResponseValidationError


class Trust:
    def __init__(self, pins: AddressPins) -> None:
        self.pins = pins

    def verify_identity(self, value: object) -> None:
        """Raises unless `value`, and each item of a list, is of the pinned account and mode."""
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
        if hasattr(value, "data") and isinstance(value.data, list):
            for item in value.data:
                self.verify_identity(item)
        if (
            isinstance(value, Quote | Deposit)
            and type(value.amount) is not int
            and value.amount is not None
        ):
            raise ResponseValidationError("invalid response amount")

    def verify_addresses(self, value: object) -> None:
        """Raises `AddressMismatchError` unless each address of an open quote or an active deposit
        address is derived from the pinned forwarder and account over the pinned treasury of its
        chain. No other quote or address is to be paid; a retired address may pay a treasury since
        replaced."""
        if isinstance(value, Quote) and value.status == "open":
            self._verify_quote(value)
        elif isinstance(value, DepositAddress) and value.status == "active":
            self._verify_deposit_address(value)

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
        pinned = self.pins.treasuries.get(chain_id)
        if pinned is None or not same_address(pinned, treasury):
            raise AddressMismatchError(f"{where} pays a treasury that is not the pinned one")
        return pinned
