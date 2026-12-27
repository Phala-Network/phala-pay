"""The Phala Pay demo's API: a cloud console's "Billing → Add credits" page, on staging.

The website, deploy/product/web, is served elsewhere (pay.phala.com, on Cloudflare) and calls this
JSON API at `{public_url}/api/` from its origin, `web_origin`, the only origin the API allows
(CORS, with the visitor's cookie). The demo shows both ways to collect a payment, as the product's
backend runs them with its API key:

- `GET api/account`: the visitor's demo account (a random id in a cookie; no other data is kept),
  its balance from this product's ledger, the ledger lines behind it (credits, claw-backs, and the
  product's own bonus lines), and its payments;
- `GET api/assets`: the networks a customer can pay on, each with its explorer, gas faucet, and
  treasury, and its tokens (the service's `GET /v1/config` `assets` on the chains the product has
  pins for, so a chain appears once the service serves it there), each with its faucet or
  whether its test token mints, and the product's bonus rate for it;
- `POST api/quotes` `{"amount", "chain_id", "asset"}` (cents, and a network and token of
  `api/assets`): creates a locked-price quote with the SDK, with an order id in its `metadata`,
  and returns its `client_secret`, the `expected_address` the SDK recomputed from the pins, for
  `<Checkout>`, and its locked `exchange_rate` and `expires_at`;
- `POST api/deposit_address`: the visitor's single deposit address, for every token on every
  network (`POST /v1/deposit_addresses`), recomputed by the SDK from the pins, with a fresh
  `client_secret` for `<DepositAddress>`; `GET api/deposit_address` reads it and its payments;
- `GET api/quotes/{id}`, `GET api/deposits/{id}`: a payment's timeline, built only from real
  data: the service's quote, deposit, refunds, and sweeps (read with the product's API key), the
  chain's block times, and this product's verified webhook events and ledger rows; with the
  service requests behind it;
- `POST api/refunds` `{"deposit", "amount_atomic", "destination_address"}`,
  `POST api/refunds/{id}/mark_paid` `{"transaction_hash", "receipt_log_index"?}`, and
  `POST api/refunds/{id}/cancel`: the refund flow, for the visitor's own deposits; the visitor
  plays the merchant's finance team, which pays refunds from the treasury;
- `GET api/sweeps`: per network and token, the account's unswept balance, the `factory.flush`
  call and Safe Transaction Builder batch the SDK builds for the merchant to sign, and the
  finalized sweeps;
- `GET api/trust`: the service's attestation, with the report-data binding checked by the SDK, and
  the app id and compose hash of its TLS evidence.

The browser never holds a key: the product sends every service request itself, and the developer
view shows those requests with the API key redacted to its prefix. Balances move only through the
`deposit.*` webhooks (reference_product.fulfillment), exactly as for any other account. The
product holds no wallet key: it never sweeps or pays a refund.
"""

from __future__ import annotations

import json
import logging
import re
import secrets
import threading
import time
import uuid
from collections import OrderedDict
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from http import HTTPStatus
from http.cookies import CookieError, SimpleCookie
from itertools import islice
from typing import Any
from urllib.parse import urlsplit

import httpx
from cachetools import TLRUCache

from phala_pay import (
    ApiError,
    AttestationError,
    PhalaPay,
    flush_transactions,
    forwarder_address,
    safe_batch,
)
from phala_pay.addresses import same_address
from phala_pay.errors import ResponseValidationError, TransportError
from phala_pay.models import DepositAddress, Payment

from .cache import CachedFailureError, SingleFlightTTL
from .config import EVM_ADDRESS, ProductConfig
from .demo_http import (
    MAPPED_FAILURES,
    ApiRecorder,
    RateLimiter,
    Response,
    _failure_response,
    _failure_value,
    _json,
    _json_body,
)
from .demo_timeline import _steps
from .demo_views import (
    _attestation_view,
    _deposit_address_view,
    _ledger,
    _ledger_lines,
    _ledger_view,
    _quote_view,
    _refund_view,
)
from .ledger import TERMINAL_QUOTE_STATUSES, ProductLedger
from .transport import OPERATION_TIMEOUT_SECONDS, DeadlineTransport, operation_deadline

LOG = logging.getLogger(__name__)

ACCOUNT_COOKIE = "demo_account"
ACCOUNT_ID = re.compile(r"demo-[0-9a-f]{24}")
QUOTE_ID = re.compile(r"qt_[0-9a-f]{32}")
DEPOSIT_ID = re.compile(r"dep_[0-9a-f]{32}")
REFUND_ID = re.compile(r"re_[0-9a-f]{32}")
TX_HASH = re.compile(r"0x[0-9a-fA-F]{64}")
ATOMIC = re.compile(r"[1-9][0-9]{0,77}")
PRESETS = [500, 2000, 5000]
MIN_AMOUNT = 100
MAX_AMOUNT = 100_000
# The forwarders one flush call may name (phala_pay.sweeps.MAX_SALTS_PER_FLUSH).
MAX_SWEEP_FORWARDERS = 200
SWEEPS_WAIT_SECONDS = 8
SWEEP_GROUP_MAX_STALE_SECONDS = 600
EXPLORERS = {
    1: "https://etherscan.io",
    8453: "https://basescan.org",
    11155111: "https://sepolia.etherscan.io",
    84532: "https://sepolia.basescan.org",
}
MAINNETS = {1, 8453}
# Where the visitor's wallet gets gas: ethereum.org's list of Sepolia faucets, and Base's page
# pointing to its Base Sepolia faucets.
GAS_FAUCETS = {
    11155111: "https://ethereum.org/en/developers/docs/networks/#sepolia",
    84532: "https://docs.base.org/get-started/get-funds#testnet-base-sepolia",
}
# Testnet tokens the visitor cannot mint, by asset: Circle's faucet serves its test USDC on every
# testnet it supports (the visitor picks the network there).
TOKEN_FAUCETS = {"usdc": "https://faucet.circle.com"}
VERIFY_DOCS = (
    "https://github.com/Phala-Network/phala-pay/blob/main/deploy/README.md"
    "#attestation-ingress-and-egress"
)


@dataclass(frozen=True)
class _LastGoodSweepGroup:
    value: dict[str, Any]
    stored_at: float
    as_of: int


# How long the service keeps a request's idempotency record (it prunes keys after 24 hours): a
# quote's key repeated within it is a replay, answered from that record.
QUOTE_REPLAY_SECONDS = 86_400
# The most quote keys remembered as sent, oldest forgotten first.
QUOTE_ATTEMPTS_KEPT = 10_000


class DemoConsole:
    """Serves the demo's API to the website; see the module docstring."""

    def __init__(
        self,
        config: ProductConfig,
        ledger: ProductLedger,
        *,
        recorder: ApiRecorder | None = None,
        http: httpx.Client | None = None,
        clock: Callable[[], float] = time.time,
        monotonic: Callable[[], float] = time.monotonic,
    ) -> None:
        self.config = config
        self.ledger = ledger
        self.root = urlsplit(config.public_url).path.rstrip("/")
        self.api = self.root + "/api/"
        if config.web_origin is None:
            raise ValueError("the demo's API needs web_origin, the website's origin")
        self.web_origin = config.web_origin
        self.secure_cookie = urlsplit(config.public_url).scheme == "https"
        self.recorder = recorder or ApiRecorder()
        self._owns_recorder = recorder is None
        self._http = http or httpx.Client(
            timeout=5, follow_redirects=False, transport=DeadlineTransport()
        )
        self._clock = clock
        self._monotonic = monotonic
        self._clients: dict[str, PhalaPay] = {}
        self._lock = threading.Lock()
        self._new_accounts = RateLimiter(30, 60, clock)
        self._quotes_per_account = RateLimiter(3, 60, clock)
        self._quotes_per_day = RateLimiter(20, 86_400, clock)
        self._quotes = RateLimiter(30, 60, clock)
        # The scoped idempotency keys of quotes already sent to the service, with when each was
        # first sent, oldest first: a replay (the browser retrying a lost response) spends the
        # write budgets below rather than the quote budgets above, and the service answers it from
        # its idempotency record. Only while the service keeps that record (QUOTE_REPLAY_SECONDS);
        # later, and once forgotten here (bounded, as the limiters' own keys are), a key is a new
        # quote again.
        self._sent_quote_attempts: OrderedDict[uuid.UUID, float] = OrderedDict()
        self._sent_quote_attempts_lock = threading.Lock()
        self._writes_per_account = RateLimiter(10, 60, clock)
        self._writes = RateLimiter(60, 60, clock)
        self._reads = RateLimiter(120, 60, clock)
        self._refresh_workers = ThreadPoolExecutor(max_workers=1, thread_name_prefix="demo-refresh")
        self._last_good_sweep_groups: dict[tuple[int, str], _LastGoodSweepGroup] = {}
        self._trust_cache = SingleFlightTTL[dict[str, Any]](
            clock=clock,
            ttl=300,
            negative_ttl=30,
            failure=_failure_value,
            cache_errors=MAPPED_FAILURES,
            incomplete=lambda view: (
                not view["attestation"]["binding_verified"] or view["tls_evidence"] is None
            ),
        )
        self._networks_cache = SingleFlightTTL[list[dict[str, Any]]](
            clock=clock,
            ttl=300,
            negative_ttl=30,
            failure=_failure_value,
            cache_errors=MAPPED_FAILURES,
        )
        self._sweeps_cache = SingleFlightTTL[dict[str, Any]](
            clock=clock,
            ttl=10,
            negative_ttl=10,
            failure=_failure_value,
            executor=self._refresh_workers,
            cache_errors=MAPPED_FAILURES,
            inclusive=True,
        )
        self._block_times = TLRUCache[tuple[int, str], tuple[int, int] | None](
            maxsize=1024, ttu=_block_time_expiry, timer=clock
        )
        self._chain_ids = set(config.treasuries())

    # Routing ------------------------------------------------------------------------------------

    def handles(self, target: str) -> bool:
        return urlsplit(target).path.startswith(self.api)

    def handle(self, method: str, target: str, headers: dict[str, str], body: bytes) -> Response:
        path = urlsplit(target).path
        if not path.startswith(self.api):
            return Response(HTTPStatus.NOT_FOUND)
        lowered = {key.lower(): value for key, value in headers.items()}
        origin = lowered.get("origin")
        if method == "OPTIONS":
            response = Response(HTTPStatus.NO_CONTENT)
            if origin == self.web_origin:
                # The page's requests: GETs, and POSTs with a JSON body.
                response.headers["access-control-allow-methods"] = "GET, POST"
                response.headers["access-control-allow-headers"] = "content-type"
                response.headers["access-control-max-age"] = "600"
        else:
            response = self._handle_api(method, path.removeprefix(self.api), lowered, body)
        response.headers.update(self.cors(origin))
        return response

    def cors(self, origin: str | None) -> dict[str, str]:
        """The CORS headers of every API response, errors included: credentialed requests from
        the website's origin only; other origins get none."""
        if origin != self.web_origin:
            return {"vary": "Origin"}
        return {
            "access-control-allow-origin": self.web_origin,
            "access-control-allow-credentials": "true",
            "vary": "Origin",
        }

    def _handle_api(self, method: str, name: str, headers: dict[str, str], body: bytes) -> Response:
        try:
            return self._api(method, name, headers, body)
        except MAPPED_FAILURES as error:
            return _failure_response(_failure_value(error))

    def _api(self, method: str, name: str, headers: dict[str, str], body: bytes) -> Response:
        # The same for every visitor, cached, and read before a demo account exists.
        if name == "trust" and method == "GET":
            return _json(HTTPStatus.OK, self._trust_view())
        if name == "assets" and method == "GET":
            return _json(HTTPStatus.OK, {"networks": self._payable_networks()})
        account = _cookie_account(headers.get("cookie", ""))
        if name == "account" and method == "GET":
            cookie = None
            if account is None:
                if not self._new_accounts.allow("global"):
                    return _json(HTTPStatus.TOO_MANY_REQUESTS, {"code": "rate_limited"})
                account = f"demo-{secrets.token_hex(12)}"
                cookie = self._set_cookie(account)
            self._ensure_account(account)
            response = _json(HTTPStatus.OK, self._account(account))
            if cookie is not None:
                response.headers["set-cookie"] = cookie
            return response
        if account is None:
            return _json(HTTPStatus.UNAUTHORIZED, {"code": "no_demo_account"})
        self._ensure_account(account)
        if method == "POST":
            # A JSON body forces a CORS preflight, which this API allows only for the website.
            if not headers.get("content-type", "").startswith("application/json"):
                return _json(HTTPStatus.UNSUPPORTED_MEDIA_TYPE, {"code": "json_required"})
            request = _json_body(body)
            if request is None:
                return _json(HTTPStatus.BAD_REQUEST, {"code": "json_object_required"})
            if name == "quotes":
                return self._create_quote(account, request)
            if not (self._writes.allow("global") and self._writes_per_account.allow(account)):
                return _json(HTTPStatus.TOO_MANY_REQUESTS, {"code": "rate_limited"})
            if name == "deposit_address":
                return self._create_deposit_address(account)
            if name == "refunds":
                return self._create_refund(account, request)
            refund, _, action = name.removeprefix("refunds/").partition("/")
            if name.startswith("refunds/") and REFUND_ID.fullmatch(refund):
                if action == "mark_paid":
                    return self._mark_refund_paid(account, refund, request)
                if action == "cancel":
                    return self._cancel_refund(account, refund)
            return _json(HTTPStatus.NOT_FOUND, {"code": "not_found"})
        if method != "GET":
            return _json(HTTPStatus.METHOD_NOT_ALLOWED, {"code": "method_not_allowed"})
        if not self._reads.allow(account):
            return _json(HTTPStatus.TOO_MANY_REQUESTS, {"code": "rate_limited"})
        view: dict[str, Any] | None = None
        if name == "deposit_address":
            view = self._deposit_address(account)
        elif name == "sweeps":
            view = self._sweeps_view()
        elif name.startswith("quotes/") and QUOTE_ID.fullmatch(name.removeprefix("quotes/")):
            view = self._quote_timeline(account, name.removeprefix("quotes/"))
        elif name.startswith("deposits/") and DEPOSIT_ID.fullmatch(name.removeprefix("deposits/")):
            view = self._deposit_timeline(account, name.removeprefix("deposits/"))
        if view is None:
            return _json(HTTPStatus.NOT_FOUND, {"code": "not_found"})
        return _json(HTTPStatus.OK, view)

    # Accounts -----------------------------------------------------------------------------------

    def _set_cookie(self, account: str) -> str:
        # Host-only on the API's origin. The website is same-site with it (both under phala.com),
        # so a Lax cookie goes with the page's credentialed requests and with no other site's.
        cookie = (
            f"{ACCOUNT_COOKIE}={account}; Path={self.root}/; Max-Age={30 * 86_400}; "
            "HttpOnly; SameSite=Lax"
        )
        return cookie + ("; Secure" if self.secure_cookie else "")

    def _ensure_account(self, account: str) -> None:
        if self.ledger.team_suspended(account) is None:
            self.ledger.add_team(account)

    def _account(self, account: str) -> dict[str, Any]:
        deposits = [
            deposit.to_dict()
            for deposit in _take(
                self._service().deposits.list(client_reference_id=account, limit=50), 50
            )
        ]
        now = self._clock()
        with self.ledger.transaction() as db:
            quotes = db.execute(
                "SELECT q.id, q.amount, q.amount_atomic, q.exchange_rate, q.asset, q.chain_id, "
                "q.expires_at, q.created, s.status "
                "FROM demo_quotes AS q LEFT JOIN quote_statuses AS s ON s.quote_id = q.id "
                "WHERE q.account = ? ORDER BY q.created DESC LIMIT 20",
                (account,),
            ).fetchall()
            address = db.execute(
                "SELECT id FROM demo_deposit_addresses WHERE account = ?", (account,)
            ).fetchone()
            ledgers = {deposit["id"]: _ledger(db, deposit["id"]) for deposit in deposits}
            lines = _ledger_lines(db, account)
        paid_quotes = {d["quote"] for d in deposits if isinstance(d.get("quote"), str)}
        payments = [
            {
                "kind": "quote" if isinstance(deposit.get("quote"), str) else "address",
                "id": deposit["id"],
                "quote": deposit.get("quote") if isinstance(deposit.get("quote"), str) else None,
                "created": deposit["created"],
                "amount": deposit.get("amount"),
                "amount_atomic": deposit["amount_atomic"],
                "chain_id": deposit["chain_id"],
                "asset": deposit.get("asset"),
                "exchange_rate": deposit.get("exchange_rate"),
                "status": deposit["status"],
                "final": deposit["final"],
                "swept": deposit["swept"],
                "tx_hash": deposit["tx_hash"],
                "amount_refunded_atomic": deposit["amount_refunded_atomic"],
                "net": ledgers[deposit["id"]]["net"],
                "bonus": ledgers[deposit["id"]]["bonus"],
            }
            for deposit in deposits
        ]
        for (
            quote_id,
            amount,
            amount_atomic,
            rate,
            asset,
            chain_id,
            expires_at,
            created,
            quote_status,
        ) in quotes:
            if quote_id in paid_quotes:
                continue
            status = (
                quote_status
                if quote_status in TERMINAL_QUOTE_STATUSES
                else "expired"
                if now >= expires_at
                else "awaiting_payment"
            )
            payments.append(
                {
                    "kind": "quote",
                    "id": quote_id,
                    "quote": quote_id,
                    "created": created,
                    "amount": amount,
                    "amount_atomic": amount_atomic,
                    "chain_id": chain_id,
                    "asset": asset,
                    "exchange_rate": rate,
                    "status": status,
                    "final": False,
                    "swept": False,
                    "tx_hash": None,
                    "amount_refunded_atomic": "0",
                    "net": None,
                    "bonus": None,
                }
            )
        payments.sort(key=lambda payment: payment["created"], reverse=True)
        return {
            "account_id": account,
            "balance": self.ledger.balance_for(account),
            "ledger": lines,
            "presets": PRESETS,
            "min_amount": MIN_AMOUNT,
            "max_amount": MAX_AMOUNT,
            "api_base": self.config.service_url,
            "factory": self.config.factory,
            "deposit_address": None if address is None else address[0],
            "payments": payments,
        }

    # Quotes -------------------------------------------------------------------------------------

    def _create_quote(self, account: str, request: dict[str, Any]) -> Response:
        amount = request.get("amount")
        if type(amount) is not int or not MIN_AMOUNT <= amount <= MAX_AMOUNT:
            return _json(HTTPStatus.BAD_REQUEST, {"code": "amount_invalid"})
        attempt = _attempt(account, request)
        if attempt is None:
            return _json(HTTPStatus.BAD_REQUEST, {"code": "idempotency_key_invalid"})
        # A token on a network the product offers, as the service's quote request names both.
        chain_id, asset = request.get("chain_id"), request.get("asset")
        offered = {
            (network["chain_id"], each["asset"])
            for network in self._payable_networks()
            for each in network["assets"]
        }
        pair = (chain_id, asset)
        if type(chain_id) is not int or not isinstance(asset, str) or pair not in offered:
            return _json(HTTPStatus.BAD_REQUEST, {"code": "asset_invalid"})
        if not self._spend_quote_budget(account, attempt):
            return _json(HTTPStatus.TOO_MANY_REQUESTS, {"code": "rate_limited"})
        # The console's order id travels in `metadata`, to the deposit and its webhooks.
        order_id = f"order_{attempt.hex[:12]}"
        with self.recorder.capture() as calls:
            quote = self._quotes_service().quotes.create(
                client_reference_id=account,
                amount=amount,
                chain_id=chain_id,
                asset=asset,
                idempotency_key=str(attempt),
                metadata={"order_id": order_id, "workspace": account},
            )
        if not isinstance(quote.client_secret, str):
            return _json(HTTPStatus.BAD_GATEWAY, {"code": "unexpected_response"})
        self.ledger.record_quote(account, quote.to_dict())
        with self.ledger.transaction() as db:
            db.execute(
                "INSERT OR IGNORE INTO demo_quotes (id, account, amount, amount_atomic, "
                "exchange_rate, address, expires_at, created, api, asset, chain_id) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    quote.id,
                    account,
                    quote.amount,
                    quote.amount_atomic,
                    quote.exchange_rate,
                    quote.address,
                    quote.expires_at,
                    quote.created,
                    json.dumps(calls),
                    quote.asset,
                    quote.chain_id,
                ),
            )
        return _json(
            HTTPStatus.OK,
            {
                "quote": quote.id,
                "client_secret": quote.client_secret,
                # Recomputed from the pins by the SDK (it raises otherwise); `<Checkout>` shows
                # the quote only when the service's address is this one.
                "expected_address": quote.address,
                "order_id": order_id,
                "amount": quote.amount,
                # The price the quote locks until `expires_at`, in USD per token.
                "chain_id": quote.chain_id,
                "asset": quote.asset,
                "amount_atomic": quote.amount_atomic,
                "exchange_rate": quote.exchange_rate,
                "expires_at": quote.expires_at,
                "api": calls,
            },
        )

    def _spend_quote_budget(self, account: str, attempt: uuid.UUID) -> bool:
        """Whether a quote attempt may reach the service: a replay of one sent in the last
        QUOTE_REPLAY_SECONDS spends the global and per-account write budgets; any other attempt
        spends the global, per-account, and daily quote budgets."""
        now = self._clock()
        with self._sent_quote_attempts_lock:
            sent = self._sent_quote_attempts
            # Oldest first, and never reordered: what has outlived the service's record goes.
            while sent and next(iter(sent.values())) <= now - QUOTE_REPLAY_SECONDS:
                sent.popitem(last=False)
            if attempt in sent:
                return self._writes.allow("global") and self._writes_per_account.allow(account)
            if not (
                self._quotes.allow("global")
                and self._quotes_per_account.allow(account)
                and self._quotes_per_day.allow(account)
            ):
                return False
            sent[attempt] = now
            if len(sent) > QUOTE_ATTEMPTS_KEPT:
                sent.popitem(last=False)
            return True

    def _quote_timeline(self, account: str, quote_id: str) -> dict[str, Any] | None:
        with self.ledger.transaction() as db:
            row = db.execute(
                "SELECT api FROM demo_quotes WHERE id = ? AND account = ?", (quote_id, account)
            ).fetchone()
        if row is None:
            return None
        with self.recorder.capture() as calls:
            quote = self._service().quotes.retrieve(quote_id)
            self.ledger.record_quote_status(quote.to_dict())
            deposits = list(_take(self._service().deposits.list(quote=quote_id, limit=10), 10))
            payment = quote.payment.to_dict() if isinstance(quote.payment, Payment) else None
            view = self._payment_view(
                deposits[0].to_dict() if deposits else None, payment, quote.to_dict()
            )
        view["api"] = [*json.loads(row[0]), *calls]
        return view

    # Deposit addresses --------------------------------------------------------------------------

    def _create_deposit_address(self, account: str) -> Response:
        with self.recorder.capture() as calls:
            # Returns the customer's active address, issuing it once; the SDK recomputes every
            # network's address from the pins and raises on a mismatch.
            address = self._service().deposit_addresses.create(
                client_reference_id=account, metadata={"workspace": account}
            )
        if not isinstance(address.client_secret, str):
            return _json(HTTPStatus.BAD_GATEWAY, {"code": "unexpected_response"})
        with self.ledger.transaction() as db:
            db.execute(
                "INSERT INTO demo_deposit_addresses (account, id, created) VALUES (?, ?, ?) "
                "ON CONFLICT (account) DO UPDATE SET id = excluded.id",
                (account, address.id, address.created),
            )
        self.ledger.record_deposit_address(account, address.to_dict())
        return _json(
            HTTPStatus.OK,
            {
                "deposit_address": _deposit_address_view(address),
                "client_secret": address.client_secret,
                "verified": True,
                "api": calls,
            },
        )

    def _deposit_address(self, account: str) -> dict[str, Any] | None:
        with self.recorder.capture() as calls:
            address = self._account_address(account)
        if address is None:
            return None
        return {"deposit_address": _deposit_address_view(address), "verified": True, "api": calls}

    def _account_address(self, account: str) -> DepositAddress | None:
        """The visitor's deposit address, read with the SDK, which recomputes it from the pins."""
        with self.ledger.transaction() as db:
            row = db.execute(
                "SELECT id FROM demo_deposit_addresses WHERE account = ?", (account,)
            ).fetchone()
        return None if row is None else self._service().deposit_addresses.retrieve(row[0])

    def _deposit_timeline(self, account: str, deposit_id: str) -> dict[str, Any] | None:
        """A deposit's timeline; before the service records it, the payment its address saw."""
        with self.recorder.capture() as calls:
            try:
                deposit: dict[str, Any] | None = (
                    self._service().deposits.retrieve(deposit_id).to_dict()
                )
            except ApiError as error:
                if error.status_code != 404:
                    raise
                deposit = None
            payment = None
            if deposit is None:
                address = self._account_address(account)
                payments = [] if address is None else address.to_dict()["payments"]
                payment = next((p for p in payments if p.get("deposit") == deposit_id), None)
                if payment is None:
                    return None
            elif deposit["client_reference_id"] != account:
                return None
            quote = None
            if deposit is not None and isinstance(deposit.get("quote"), str):
                quote = self._service().quotes.retrieve(deposit["quote"]).to_dict()
                self.ledger.record_quote_status(quote)
            view = self._payment_view(deposit, payment, quote)
        view["api"] = calls
        return view

    # Payments -----------------------------------------------------------------------------------

    def _payment_view(
        self,
        deposit: dict[str, Any] | None,
        payment: dict[str, Any] | None,
        quote: dict[str, Any] | None,
    ) -> dict[str, Any]:
        """A payment's timeline, refunds, ledger, and events; every value comes from the service,
        the chain, or this product's ledger."""
        refunds: list[dict[str, Any]] = []
        sweep = None
        if deposit is not None:
            refunds = [
                refund.to_dict()
                for refund in _take(
                    self._service().refunds.list(deposit=deposit["id"], limit=20), 20
                )
            ]
            if deposit["swept"]:
                sweep = self._sweep_of(deposit)
        tx_hash = deposit["tx_hash"] if deposit else (payment["tx_hash"] if payment else None)
        source = deposit or payment or quote or {}
        chain_id = source.get("chain_id")
        sent = None
        if tx_hash is not None and isinstance(chain_id, int) and chain_id in self._chain_ids:
            sent = self._block_time(chain_id, tx_hash)
        keys = {deposit["id"]} if deposit else ({payment["deposit"]} if payment else set())
        keys |= {refund["id"] for refund in refunds}
        if quote is not None:
            keys.add(quote["id"])
        events = self._events(keys)
        with self.ledger.transaction() as db:
            ledger = None if deposit is None else _ledger(db, deposit["id"])
        return {
            "kind": "quote" if quote is not None else "address",
            "quote": None if quote is None else _quote_view(quote),
            "deposit": deposit,
            "payment": payment,
            "sent": sent,
            "steps": _steps(
                quote,
                deposit=deposit,
                payment=payment,
                events=events,
                ledger=ledger,
                sent=sent,
                sweep=sweep,
                now=self._clock(),
            ),
            "refunds": [_refund_view(refund, deposit) for refund in refunds],
            "ledger": None if deposit is None else _ledger_view(deposit, ledger),
            "events": events,
        }

    def _events(self, keys: set[str]) -> list[dict[str, Any]]:
        """This product's verified webhook events about the quote, the deposit, or its refunds."""
        with self.ledger.transaction() as db:
            rows = ProductLedger.event_rows(db, keys)
        events = []
        for event_id, event_type, data, received_at in rows:
            payload = json.loads(data)
            events.append(
                {
                    "id": event_id,
                    "type": event_type,
                    "received_at": received_at,
                    # Only events whose signature verified against the pinned key are stored.
                    "verified": True,
                    "data": payload,
                }
            )
        return events

    def _block_time(self, chain_id: int, tx_hash: str) -> dict[str, Any] | None:
        """The block and time of the transaction's block, from the product's RPC of its chain."""
        key = (chain_id, tx_hash)
        with self._lock:
            try:
                cached = self._block_times[key]
            except KeyError:
                pass
            else:
                return self._block_time_view(tx_hash, cached)
        value = None
        try:
            receipt = self._rpc(chain_id, "eth_getTransactionReceipt", tx_hash)
            if isinstance(receipt, dict):
                block = self._rpc(chain_id, "eth_getBlockByNumber", receipt["blockNumber"], False)
                value = (int(receipt["blockNumber"], 16), int(block["timestamp"], 16))
        except (httpx.HTTPError, ValueError, KeyError, TypeError):
            LOG.warning("demo: block time lookup failed", exc_info=True)
        with self._lock:
            self._block_times[key] = value
        return self._block_time_view(tx_hash, value)

    @staticmethod
    def _block_time_view(tx_hash: str, value: tuple[int, int] | None) -> dict[str, Any] | None:
        return (
            None
            if value is None
            else {"tx_hash": tx_hash, "block_number": value[0], "at": value[1]}
        )

    def _rpc(self, chain_id: int, method: str, *params: Any) -> Any:
        body = self._http.post(
            self.config.chain(chain_id).rpc_url,
            json={"jsonrpc": "2.0", "id": 1, "method": method, "params": list(params)},
            timeout=2,
        ).json()
        return body["result"]

    def _sweep_of(self, deposit: dict[str, Any]) -> dict[str, Any] | None:
        """The finalized sweep (`GET /v1/sweeps`) that moved the deposit: the first of its
        forwarder after it on the chain. `None` when one page does not hold every sweep: they are
        listed by when the service indexed them, so an earlier one may be on a later page."""
        service = self._service()
        deposit_address = deposit.get("deposit_address")
        quote = deposit.get("quote")
        if isinstance(quote, dict):
            quote = quote.get("id")
        forwarder = None
        if isinstance(deposit_address, str) or isinstance(quote, str):
            forwarders = service.forwarders.list(
                chain_id=deposit["chain_id"],
                deposit_address=deposit_address if isinstance(deposit_address, str) else None,
                quote=quote
                if not isinstance(deposit_address, str) and isinstance(quote, str)
                else None,
                limit=100,
            )
            matches = [
                item.id
                for item in _take(forwarders, 100)
                if same_address(item.address, deposit["address"])
            ]
            if len(matches) == 1:
                forwarder = matches[0]
        page = service.sweeps.list_page(
            chain_id=deposit["chain_id"],
            forwarder=forwarder,
            token=deposit["asset_contract"],
            limit=100,
        )
        if page["has_more"]:
            return None
        position = (deposit["block_number"], deposit["log_index"])
        after = [
            sweep
            for sweep in page["data"]
            if same_address(sweep.address, deposit["address"])
            and (sweep.block_number, sweep.log_index) > position
        ]
        if not after:
            return None
        first: dict[str, Any] = min(
            after, key=lambda sweep: (sweep.block_number, sweep.log_index)
        ).to_dict()
        return first

    # Refunds ------------------------------------------------------------------------------------

    def _create_refund(self, account: str, request: dict[str, Any]) -> Response:
        deposit_id = request.get("deposit")
        destination = request.get("destination_address")
        amount = request.get("amount_atomic")
        if not isinstance(deposit_id, str) or not DEPOSIT_ID.fullmatch(deposit_id):
            return _json(HTTPStatus.BAD_REQUEST, {"code": "deposit_invalid"})
        if not isinstance(destination, str) or not EVM_ADDRESS.fullmatch(destination):
            return _json(HTTPStatus.BAD_REQUEST, {"code": "destination_address_invalid"})
        if not isinstance(amount, str) or not ATOMIC.fullmatch(amount):
            return _json(HTTPStatus.BAD_REQUEST, {"code": "amount_atomic_invalid"})
        attempt = _attempt(account, request)
        if attempt is None:
            return _json(HTTPStatus.BAD_REQUEST, {"code": "idempotency_key_invalid"})
        with self.recorder.capture() as calls:
            deposit = self._service().deposits.retrieve(deposit_id)
            if deposit.client_reference_id != account:
                return _json(HTTPStatus.NOT_FOUND, {"code": "not_found"})
            refund = self._service().refunds.create(
                deposit=deposit_id,
                destination_address=destination,
                amount_atomic=int(amount),
                idempotency_key=str(attempt),
                metadata={"workspace": account},
            )
        body = _refund_view(refund.to_dict(), deposit.to_dict())
        return _json(HTTPStatus.OK, {"refund": body, "api": calls})

    def _mark_refund_paid(self, account: str, refund_id: str, request: dict[str, Any]) -> Response:
        tx_hash = request.get("transaction_hash")
        index = request.get("receipt_log_index")
        if not isinstance(tx_hash, str) or not TX_HASH.fullmatch(tx_hash):
            return _json(HTTPStatus.BAD_REQUEST, {"code": "transaction_hash_invalid"})
        if index is not None and (type(index) is not int or not 0 <= index < 10_000):
            return _json(HTTPStatus.BAD_REQUEST, {"code": "receipt_log_index_invalid"})
        if not self._owns_refund(account, refund_id):
            return _json(HTTPStatus.NOT_FOUND, {"code": "not_found"})
        with self.recorder.capture() as calls:
            refund = self._service().refunds.mark_paid(
                refund_id, transaction_hash=tx_hash.lower(), receipt_log_index=index
            )
        return _json(HTTPStatus.OK, {"refund": _refund_view(refund.to_dict()), "api": calls})

    def _cancel_refund(self, account: str, refund_id: str) -> Response:
        if not self._owns_refund(account, refund_id):
            return _json(HTTPStatus.NOT_FOUND, {"code": "not_found"})
        with self.recorder.capture() as calls:
            refund = self._service().refunds.cancel(refund_id)
        return _json(HTTPStatus.OK, {"refund": _refund_view(refund.to_dict()), "api": calls})

    def _owns_refund(self, account: str, refund_id: str) -> bool:
        """Whether the refund names the workspace: `_create_refund` sets it, on the workspace's own
        deposits only."""
        try:
            refund = self._service().refunds.retrieve(refund_id)
        except ApiError as error:
            if error.status_code != 404:
                raise
            return False
        return refund.metadata.to_dict().get("workspace") == account

    # Sweeps -------------------------------------------------------------------------------------

    def _sweeps_view(self) -> dict[str, Any]:
        """Per network and token the product offers: the account's unswept balance, the flush
        the merchant signs, and the finalized sweeps; cached views return immediately while
        one background build refreshes them. Cold readers wait at most eight seconds."""
        return self._sweeps_cache.get(
            self._refresh_sweeps,
            timeout=SWEEPS_WAIT_SECONDS,
            stale=lambda view, age: {**view, "stale": True} if age > 60 else view,
        )

    def _refresh_sweeps(self) -> dict[str, Any]:
        token = operation_deadline.set(time.monotonic() + OPERATION_TIMEOUT_SECONDS)
        try:
            return self._build_sweeps_view(self._clock())
        except MAPPED_FAILURES as error:
            source_type = (
                error.failure.source_type if isinstance(error, CachedFailureError) else None
            )
            LOG.warning("sweeps refresh failed: %s", source_type or type(error).__name__)
            raise
        finally:
            operation_deadline.reset(token)

    def _build_sweeps_view(self, now: float) -> dict[str, Any]:
        service = self._sweeps_service()
        networks = self._payable_networks(service)
        with self.recorder.capture() as calls:
            unswept = service.balance.retrieve().unswept
            groups = [
                self._sweep_group(network, asset, unswept, now, service)
                for network in networks
                for asset in network["assets"]
            ]
        view = {"factory": self.config.factory, "groups": groups, "api": calls}
        return view

    def _sweep_group(
        self,
        network: dict[str, Any],
        asset: dict[str, Any],
        unswept: list[Any],
        now: float,
        service: PhalaPay,
    ) -> dict[str, Any]:
        """One token's sweep on one network."""
        chain_id, token, treasury = network["chain_id"], asset["contract"], network["treasury"]
        static = {
            "chain_id": chain_id,
            "network": network["name"],
            "asset": asset["asset"],
            "symbol": asset["symbol"],
            "decimals": asset["decimals"],
            "token": token,
            "treasury": treasury,
        }
        try:
            value = {**self._sweep_group_data(static, service, unswept, now), "stale": False}
            key = (chain_id, token.lower())
            with self._lock:
                self._last_good_sweep_groups[key] = _LastGoodSweepGroup(
                    value=value,
                    stored_at=self._monotonic(),
                    as_of=int(now),
                )
            return value
        except (ApiError, TransportError, ResponseValidationError) as error:
            status_code = getattr(error, "status_code", None)
            error_code = getattr(error, "code", None)
            request_id = getattr(error, "request_id", None)
            LOG.warning(
                "sweep group failed: chain_id=%s token=%s error_class=%s http_status=%s "
                "error_code=%s request_id=%s",
                chain_id,
                static["symbol"],
                type(error).__name__,
                status_code,
                error_code,
                request_id,
            )
            key = (chain_id, token.lower())
            with self._lock:
                last_good = self._last_good_sweep_groups.get(key)
            if (
                last_good is not None
                and self._monotonic() - last_good.stored_at <= SWEEP_GROUP_MAX_STALE_SECONDS
            ):
                return {
                    **last_good.value,
                    "unavailable": False,
                    "stale": True,
                    "as_of": last_good.as_of,
                    "flush": [],
                    "safe_batch": None,
                }
            return {
                **static,
                "unavailable": True,
                "stale": False,
                "unswept_atomic": "0",
                "final_unswept_atomic": "0",
                "sweepable_forwarders": 0,
                "refused_forwarders": 0,
                "flush": [],
                "safe_batch": None,
                "sweeps": [],
            }

    def _sweep_group_data(
        self, static: dict[str, Any], service: PhalaPay, unswept: list[Any], now: float
    ) -> dict[str, Any]:
        chain_id, token, treasury = static["chain_id"], static["token"], static["treasury"]
        amounts = next(
            (
                amount.to_dict()
                for amount in unswept
                if amount.chain_id == chain_id and same_address(amount.token, token)
            ),
            {"amount_atomic": "0", "final_amount_atomic": "0"},
        )
        # Only a final unswept balance has forwarders to flush.
        forwarders = []
        if amounts["final_amount_atomic"] != "0":
            forwarders = list(
                _take(
                    service.forwarders.list(
                        chain_id=chain_id, sweepable=token, limit=min(MAX_SWEEP_FORWARDERS, 100)
                    ),
                    MAX_SWEEP_FORWARDERS,
                )
            )
        sweeps = [
            sweep.to_dict()
            for sweep in _take(service.sweeps.list(chain_id=chain_id, token=token, limit=10), 10)
        ]
        # Flush only forwarders the pins derive: the service's word decides nothing here.
        derived = [
            forwarder
            for forwarder in forwarders
            if same_address(forwarder.factory, self.config.factory)
            and same_address(forwarder.treasury, treasury)
            and same_address(
                forwarder_address(
                    self.config.factory,
                    self.config.implementation,
                    treasury,
                    bytes.fromhex(forwarder.salt.removeprefix("0x")),
                ),
                forwarder.address,
            )
        ]
        calls_to_sign = flush_transactions(derived, token) if derived else []
        return {
            **static,
            "unavailable": False,
            "unswept_atomic": amounts["amount_atomic"],
            "final_unswept_atomic": amounts["final_amount_atomic"],
            "sweepable_forwarders": len(derived),
            "refused_forwarders": len(forwarders) - len(derived),
            "flush": calls_to_sign,
            "safe_batch": None
            if not calls_to_sign
            else safe_batch(
                chain_id,
                treasury,
                calls_to_sign,
                name="Phala Pay sweep",
                description=f"Sweep {static['symbol']} to the treasury",
                created_at_ms=int(now * 1000),
            ),
            "sweeps": sweeps,
        }

    # Networks -----------------------------------------------------------------------------------

    def _payable_networks(self, service: PhalaPay | None = None) -> list[dict[str, Any]]:
        """The networks a customer can pay on, each with its tokens: the service's payable assets
        (`GET /v1/config`) on the configured chains (a quote on any other chain has no treasury to
        recompute its address from), in the config's order, then the service's. A configured
        chain the service does not serve yet is left out."""
        return self._networks_cache.get(lambda: self._fetch_payable_networks(service))

    def _fetch_payable_networks(self, service: PhalaPay | None) -> list[dict[str, Any]]:
        offered = (service or self._service()).config.retrieve().assets
        networks = []
        for chain in self.config.chains:
            testnet = chain.chain_id not in MAINNETS
            # Each mintable test token, with the faucet contract that mints it, if not its own.
            minters = {token.address.lower(): token.minter for token in chain.test_tokens}
            assets = [
                {
                    "asset": asset.asset,
                    "symbol": asset.asset.upper(),
                    "contract": asset.contract,
                    "decimals": asset.decimals,
                    "pricing": asset.pricing,
                    "min_amount": asset.min_amount,
                    "quote_ttl_seconds": asset.quote_ttl_seconds,
                    # The typical time from paying to the credit at the account's confirmation on
                    # the chain, for the page's timeline.
                    "typical_credit_seconds": asset.typical_credit_seconds,
                    # The page's faucet helper: the visitor's wallet mints a mintable test token;
                    # another testnet token may have its issuer's faucet.
                    "mintable": asset.contract.lower() in minters,
                    "minter": minters.get(asset.contract.lower()),
                    "faucet": TOKEN_FAUCETS.get(asset.asset) if testnet else None,
                    # The product's own promotion (reference_product.fulfillment).
                    "bonus_bps": self.config.bonus_bps.get(asset.asset.lower(), 0),
                }
                for asset in offered
                if asset.chain_id == chain.chain_id
            ]
            if not assets:
                continue
            networks.append(
                {
                    "chain_id": chain.chain_id,
                    "name": f"{chain.name} testnet" if testnet else chain.name,
                    "testnet": testnet,
                    "explorer": EXPLORERS.get(chain.chain_id),
                    "faucet": GAS_FAUCETS.get(chain.chain_id) if testnet else None,
                    "treasury": chain.treasury,
                    "assets": assets,
                }
            )
        return networks

    # Trust --------------------------------------------------------------------------------------

    def _trust_view(self) -> dict[str, Any]:
        return self._trust_cache.get(self._fetch_trust_view)

    def _fetch_trust_view(self) -> dict[str, Any]:
        attestation: dict[str, Any]
        try:
            evidence = self._service().attestation.retrieve(secrets.token_bytes(32))
            attestation = _attestation_view(evidence)
        except AttestationError:
            attestation = {"binding_verified": False}
        view = {
            "attestation": attestation,
            "tls_evidence": self._tls_evidence(),
            "verify_docs": VERIFY_DOCS,
            "dstack_verifier": "https://github.com/Dstack-TEE/dstack/tree/master/verifier",
        }
        return view

    def _tls_evidence(self) -> dict[str, str] | None:
        """App id, compose hash, and OS image of the dstack-ingress certificate evidence quote
        (RTMR3 events), as deploy/verify-ingress-evidence.sh reads them."""
        url = self.config.service_url.rstrip("/") + "/evidences/quote.json"
        try:
            body = self._http.get(url).raise_for_status().json()
            log = body["event_log"]
            entries = json.loads(log) if isinstance(log, str) else log
        except (httpx.HTTPError, ValueError, KeyError, TypeError):
            return None
        names = {
            "app-id": "app_id",
            "compose-hash": "compose_hash",
            "os-image-hash": "os_image_hash",
        }
        found = {
            names[entry["event"]]: str(entry.get("event_payload", ""))
            for entry in entries
            if isinstance(entry, dict) and entry.get("imr") == 3 and entry.get("event") in names
        }
        return {**found, "url": url} if "app_id" in found else None

    # Service ------------------------------------------------------------------------------------

    def _open(self, name: str, **options: Any) -> PhalaPay:
        with self._lock:
            if name not in self._clients:
                self._clients[name] = self.config.client(transport=self.recorder, **options)
            return self._clients[name]

    def _service(self) -> PhalaPay:
        return self._open("service")

    def _quotes_service(self) -> PhalaPay:
        # Creating a quote waits for its price, up to 15 seconds in the service. An attempt
        # abandoned while it runs holds its idempotency key for a minute, so one attempt may take
        # the whole deadline; retries follow only a quick failure. With an uncached network list
        # (5 s) this fits OPERATION_TIMEOUT_SECONDS, and the page waits longer than that
        # (web/src/api.ts, `createQuote`).
        return self._open("quotes", timeout=20, max_attempts=4, request_deadline=20)

    def _sweeps_service(self) -> PhalaPay:
        return self._open("sweeps", timeout=20)

    def drain(self) -> None:
        """Wait for the currently submitted sweeps refresh to finish."""
        self._sweeps_cache.drain()

    def close(self) -> None:
        self._refresh_workers.shutdown(wait=True)
        with self._lock:
            try:
                for client in self._clients.values():
                    client.close()
            finally:
                try:
                    if self._owns_recorder:
                        self.recorder.close()
                finally:
                    self._http.close()


def _take[T](items: Iterator[T], limit: int) -> Iterator[T]:
    return islice(items, limit)


def _block_time_expiry(key: tuple[int, str], value: tuple[int, int] | None, now: float) -> float:
    return float("inf") if value is not None else now + 30


def _attempt(account: str, request: dict[str, Any]) -> uuid.UUID | None:
    """The service's idempotency key for the browser's: `None` for an invalid one. The service
    shares one merchant key across visitors, so the browser's UUID is scoped to its workspace, and
    the service checks the body on replay. Older clients omit the key and get a fresh attempt for
    each request."""
    if "idempotency_key" not in request:
        return uuid.uuid4()
    key = request["idempotency_key"]
    if not isinstance(key, str) or not re.fullmatch(
        r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}", key, re.I
    ):
        return None
    return uuid.uuid5(uuid.UUID(key), account)


def _cookie_account(header: str) -> str | None:
    try:
        cookie = SimpleCookie(header)
    except CookieError:
        return None
    morsel = cookie.get(ACCOUNT_COOKIE)
    if morsel is None or not ACCOUNT_ID.fullmatch(morsel.value):
        return None
    return morsel.value
