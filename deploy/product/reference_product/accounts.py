"""The product's account API, and the workspaces and quotes it creates."""

from __future__ import annotations

import json
import logging
import re
import threading
from collections.abc import Mapping
from http import HTTPStatus
from itertools import islice
from typing import Any
from urllib.parse import parse_qs, urlsplit

import httpx
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

from phala_pay import ApiError, PhalaPay, SignatureError, verify_request
from phala_pay.errors import ResponseValidationError, TransportError
from phala_pay.ids import DEPOSIT, QUOTE, object_id, parse_id
from phala_pay.models import Quote

from .config import DRIVER_KEYID, EVM_ADDRESS, MissingProductKeyError, ProductConfig
from .fulfillment import Answer, parse_decimal
from .ledger import ProductLedger
from .restore_records import export_restore_records
from .transport import DeadlineTransport

LOG = logging.getLogger(__name__)

# Workspace ids and lock references in the account API: URL path segments without escaping.
ACCOUNT_REF = re.compile(r"[A-Za-z0-9._-]{1,64}")
TRANSACTION_HASH = re.compile(r"0x[0-9a-fA-F]{64}")
# The account API's path of the restore records, reserved among workspace ids.
RESTORE_RECORDS = "restore-records"


class AccountApi:
    """The product's account API; the deposit driver uses it as a signed-in user would.

    - `POST /accounts` `{"account_id"}` registers a workspace (`register_team`);
    - `POST /accounts/{id}/quotes` `{"amount_minor", "chain_id"?, "asset"?}` creates a quote
      (`create_quote`) on a configured chain (the first by default) in an asset (that chain's
      first test token by default) and returns the service's quote;
    - `POST /accounts/{id}/quotes/{quote_id}/transactions` `{"transaction_hash"}` submits a
      detection hint for one of the workspace's quotes (`submit_quote_transaction`);
    - `POST /accounts/{id}/deposits/{deposit_id}/refunds` `{"destination_address",
      "amount_atomic"}` requests a refund of one of the workspace's deposits (`create_refund`);
    - `GET /accounts/{id}` returns the workspace's deposits (from the service), its credits
      (from the ledger), and the verified webhook events for those deposits and its quotes;
    - `GET /accounts/restore-records?since=` returns the records a service restore asks the
      merchant for (reference_product.restore_records), client secrets included, for the
      operator's `fetch-restore-records`; `restore-records` is not a workspace id.

    The product calls the service with its own key on the user's behalf, as Phala Cloud's
    backend does. Requests must carry an RFC 9421 signature by the pinned driver key
    (`driver_public_key`, key id `driver/v1`), which stands in for user sessions and cannot sign
    service requests. A signature is fresh for five minutes, so a captured request can be replayed
    within them: every `POST` must carry an `Idempotency-Key` the signature covers, and quote and
    refund creation pass it to the service, whose replay of the first response makes a replayed
    request create nothing new. Registration and reads are idempotent in themselves.
    """

    def __init__(
        self,
        config: ProductConfig,
        ledger: ProductLedger,
        driver_key: Ed25519PublicKey,
        *,
        client: PhalaPay | None = None,
    ) -> None:
        """Borrow an injected client; otherwise lazily create and own the service client."""
        self.config = config
        self.ledger = ledger
        self.driver_key = driver_key
        self.accounts_path = urlsplit(config.public_url).path.rstrip("/") + "/accounts"
        self._client: PhalaPay | None = client
        self._owns_client = client is None
        self._transport: DeadlineTransport | None = None
        self._client_lock = threading.Lock()

    def handles(self, target: str) -> bool:
        path = urlsplit(target).path
        return path == self.accounts_path or path.startswith(self.accounts_path + "/")

    def handle(self, method: str, target: str, headers: Mapping[str, str], body: bytes) -> Answer:
        public = urlsplit(self.config.public_url)
        try:
            verified = verify_request(
                method=method,
                target_uri=f"{public.scheme}://{public.netloc}{target}",
                headers=headers,
                body=body,
                public_key=self.driver_key,
                keyid=DRIVER_KEYID,
                require_idempotency_key=method == "POST",
            )
        except SignatureError:
            return Answer(HTTPStatus.UNAUTHORIZED)
        parts = urlsplit(target).path.removeprefix(self.accounts_path).split("/")[1:]
        try:
            if method == "POST" and not parts:
                team = _account_ref(_json_object(body).get("account_id"))
                if team == RESTORE_RECORDS:
                    raise ValueError(f"{RESTORE_RECORDS} is not a workspace id")
                register_team(self.ledger, team)
                return Answer(HTTPStatus.OK, {"account_id": team})
            if len(parts) == 2 and parts[1] == "quotes" and method == "POST":
                team = _account_ref(parts[0])
                request = _json_object(body)
                amount_minor = request.get("amount_minor")
                if type(amount_minor) is not int or amount_minor <= 0:
                    raise ValueError("amount_minor must be a positive integer")
                chain_id, asset = request.get("chain_id"), request.get("asset")
                if chain_id is not None and type(chain_id) is not int:
                    raise ValueError("chain_id must be an integer")
                if asset is not None and not isinstance(asset, str):
                    raise ValueError("asset must be a string")
                chain = self.config.chain(chain_id)
                if self.ledger.team_suspended(team) is None:
                    return Answer(HTTPStatus.NOT_FOUND)
                quote = create_quote(
                    self.config,
                    self._service(),
                    self.ledger,
                    team,
                    amount_minor=amount_minor,
                    chain_id=chain.chain_id,
                    asset=asset or chain.test_token.symbol.lower(),
                    idempotency_key=verified.idempotency_key,
                )
                return Answer(HTTPStatus.OK, quote.to_dict())
            if (
                len(parts) == 4
                and parts[1] == "quotes"
                and parts[3] == "transactions"
                and method == "POST"
            ):
                team = _account_ref(parts[0])
                quote_id = object_id(QUOTE, parse_id(QUOTE, parts[2]))
                tx_hash = _json_object(body).get("transaction_hash")
                if not isinstance(tx_hash, str) or not TRANSACTION_HASH.fullmatch(tx_hash):
                    raise ValueError("transaction_hash must be a 0x-prefixed 32-byte hash")
                if self.ledger.team_suspended(team) is None:
                    return Answer(HTTPStatus.NOT_FOUND)
                try:
                    quote = self._service().quotes.retrieve(quote_id)
                except ApiError as error:
                    if error.status_code == HTTPStatus.NOT_FOUND:
                        return Answer(HTTPStatus.NOT_FOUND)
                    raise
                if quote.client_reference_id != team:
                    return Answer(HTTPStatus.NOT_FOUND)
                submission = self._service().quotes.submit_transaction(
                    quote_id, transaction_hash=tx_hash
                )
                return Answer(HTTPStatus.OK, submission.to_dict())
            if (
                len(parts) == 4
                and parts[1] == "deposits"
                and parts[3] == "refunds"
                and method == "POST"
            ):
                team = _account_ref(parts[0])
                deposit = object_id(DEPOSIT, parse_id(DEPOSIT, parts[2]))
                request = _json_object(body)
                destination = request.get("destination_address")
                amount = parse_decimal(request.get("amount_atomic"))
                if not isinstance(destination, str) or not EVM_ADDRESS.fullmatch(destination):
                    raise ValueError("destination_address must be a 0x-prefixed 20-byte address")
                if amount is None or amount <= 0:
                    raise ValueError("amount_atomic must be a positive decimal string")
                if self.ledger.team_suspended(team) is None or not any(
                    item.id == deposit
                    for item in self._service().deposits.list(client_reference_id=team)
                ):
                    return Answer(HTTPStatus.NOT_FOUND)
                refund = self._service().refunds.create(
                    deposit=deposit,
                    destination_address=destination,
                    amount_atomic=amount,
                    idempotency_key=verified.idempotency_key,
                )
                return Answer(HTTPStatus.OK, refund.to_dict())
            if parts == [RESTORE_RECORDS] and method == "GET":
                since = _since(urlsplit(target).query)
                # The records hold client secrets: logged as exported, never their content.
                LOG.warning("restore records exported through the account API (since %s)", since)
                records = export_restore_records(self.config.account, self.ledger, since=since)
                return Answer(HTTPStatus.OK, records)
            if len(parts) == 1 and method == "GET":
                team = _account_ref(parts[0])
                if self.ledger.team_suspended(team) is None:
                    return Answer(HTTPStatus.NOT_FOUND)
                return Answer(HTTPStatus.OK, self._account_view(team))
        except ValueError:
            return Answer(HTTPStatus.BAD_REQUEST)
        except MissingProductKeyError:
            LOG.warning("account API unavailable: the product key is not configured")
            return Answer(HTTPStatus.SERVICE_UNAVAILABLE)
        except ApiError as error:
            # The service's documented error code is public; nothing else is passed on.
            LOG.warning("service answered %s %s", error.status_code, error.code)
            return Answer(
                HTTPStatus.BAD_GATEWAY,
                {"service_status": error.status_code, "service_code": error.code},
            )
        except TransportError:
            LOG.warning("service transport unavailable for the account API")
            return Answer(HTTPStatus.SERVICE_UNAVAILABLE, {"code": "unavailable"})
        except ResponseValidationError:
            LOG.warning("service response validation failed for the account API")
            return Answer(HTTPStatus.BAD_GATEWAY, {"code": "bad_gateway"})
        except httpx.HTTPError:
            LOG.warning("service unavailable for the account API")
            return Answer(HTTPStatus.SERVICE_UNAVAILABLE)
        except RuntimeError:
            LOG.exception("account API request failed")
            return Answer(HTTPStatus.INTERNAL_SERVER_ERROR)
        return Answer(HTTPStatus.NOT_FOUND)

    def _account_view(self, team: str) -> dict[str, Any]:
        deposits = list(
            islice(
                self._service().deposits.list(client_reference_id=team, limit=100),
                100,
            )
        )
        ids = {deposit.id for deposit in deposits}
        return {
            "account_id": team,
            "deposits": [deposit.to_dict() for deposit in deposits],
            "credits": [
                {"provider_order_id": key, "amount_minor": amount}
                for key, amount in self.ledger.credits_for(team)
            ],
            "orders": self.ledger.orders_for(team),
            "balance_minor": self.ledger.balance_for(team),
            "adjustments": [
                {"provider_order_id": key, "amount_minor": amount, "reason": reason}
                for key, amount, reason in self.ledger.adjustments_for(team)
            ],
            "bonuses": [
                {"provider_order_id": key, "amount_minor": amount, "reason": reason}
                for key, amount, reason in self.ledger.bonuses_for(team)
            ],
            "events": [
                event
                for event in self.ledger.events_for(ids | {team})
                if (event["data"].get("object") or {}).get("id") in ids
                or (event["data"].get("object") or {}).get("client_reference_id") == team
            ],
        }

    def _service(self) -> PhalaPay:
        with self._client_lock:
            if self._client is None:
                transport = DeadlineTransport()
                try:
                    self._client = self.config.client(transport=transport)
                except BaseException:
                    transport.close()
                    raise
                self._transport = transport
            return self._client

    def close(self) -> None:
        with self._client_lock:
            try:
                if self._owns_client and self._client is not None:
                    self._client.close()
            finally:
                if self._transport is not None:
                    self._transport.close()


def _account_ref(value: object) -> str:
    if not isinstance(value, str) or not ACCOUNT_REF.fullmatch(value):
        raise ValueError("expected 1-64 letters, digits, '.', '_', or '-'")
    return value


def _since(query: str) -> int | None:
    """The restore records query's `since`, Unix seconds; `None` when absent."""
    values = parse_qs(query, keep_blank_values=True, strict_parsing=bool(query))
    if set(values) - {"since"}:
        raise ValueError("the only parameter is since")
    if "since" not in values:
        return None
    [since] = values["since"]
    if not (since.isascii() and since.isdigit()):
        raise ValueError("since must be Unix seconds")
    return int(since)


def _json_object(body: bytes) -> dict[str, Any]:
    value = json.loads(body)
    if not isinstance(value, dict):
        raise ValueError("expected a JSON object")
    return value


def register_team(ledger: ProductLedger, team: str, *, suspended: bool = False) -> None:
    """Registers a workspace; the service creates its account with the first quote."""
    ledger.add_team(team, suspended=suspended)


def create_quote(
    config: ProductConfig,
    client: PhalaPay,
    ledger: ProductLedger,
    team: str,
    *,
    amount_minor: int,
    chain_id: int | None = None,
    asset: str | None = None,
    idempotency_key: str | None = None,
) -> Quote:
    """Creates a quote for the workspace on a configured chain (the first by default), in `asset`
    (the chain's first test token by default), and records it as the service returned it, its
    `client_secret` included, for a service restore; a repeat with the same `idempotency_key`
    returns the first quote.

    The client recomputes the address from the pinned forwarder, the chain's treasury, and the
    customer's deposit-address version, and raises before returning an address it did not derive.
    """
    chain = config.chain(chain_id)
    quote = client.quotes.create(
        client_reference_id=team,
        amount=amount_minor,
        chain_id=chain.chain_id,
        asset=asset or chain.test_token.symbol.lower(),
        idempotency_key=idempotency_key,
    )
    ledger.record_quote(team, quote.to_dict())
    return quote
