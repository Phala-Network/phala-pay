"""`phala-pay listen` and `phala-pay trigger`: test-mode webhooks for a receiver on this machine,
signed with a local key only the test pins hold."""

from __future__ import annotations

import base64
import json
import os
import re
import sys
import time
import uuid
from collections.abc import Mapping, Sequence
from pathlib import Path
from typing import Any

import httpx
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from ._client import PhalaPay
from ._generated.models import Quote
from ._pins import LOCAL_KEY_VERSION, Pins
from ._secrets import printable
from ._transport import _transient
from .addresses import DEPOSIT_NAMESPACE, deposit_id, keccak256
from .errors import ApiError, ConfigurationError, ResponseValidationError, TransportError
from .fulfillment import event_id
from .ids import DEPOSIT, parse_id
from .webhooks import WEBHOOK_PUBLIC_KEY_PREFIX, sign_webhook

TRIGGERS = ("deposit.credited", "deposit.refunded", "deposit.reversed")
STATE_DIRECTORY = ".phala-pay"
SEED_FILE = "test.webhook-seed"

POLL_SECONDS = 2
# An event is listed by when its transaction began, so a slow one appears behind newer events.
OVERLAP_SECONDS = 120
RETRIES = 3


def read_env(path: Path) -> dict[str, str]:
    """The `NAME=value` lines of an env file; none when there is no file."""
    if not path.exists():
        return {}
    lines = (line.strip().removeprefix("export ") for line in path.read_text("utf-8").splitlines())
    pairs = (line.partition("=") for line in lines if "=" in line and not line.startswith("#"))
    return {name.strip(): value.strip().strip("\"'") for name, _, value in pairs}


def open_test_client(env_file: Path) -> tuple[PhalaPay, Ed25519PrivateKey]:
    """The client of the environment, else of `env_file`, and the local signing key beside that
    file. Refuses live mode, and a key the pins do not hold, before any request."""
    pay = PhalaPay.from_env({**read_env(env_file), **os.environ})
    if pay.livemode:
        raise ConfigurationError("listen and trigger work in test mode only; this is a live key")
    path = env_file.parent / STATE_DIRECTORY / SEED_FILE
    try:
        key = Ed25519PrivateKey.from_private_bytes(bytes.fromhex(path.read_text("ascii").strip()))
    except (OSError, ValueError):
        raise ConfigurationError(f"no local signing key in {path}; run `phala-pay setup`") from None
    pinned = pay.pins.webhook_keys if isinstance(pay.pins, Pins) else ()
    if (LOCAL_KEY_VERSION, local_public_key(key)) not in pinned:
        raise ConfigurationError(f"PHALA_PAY_PINS does not hold the key in {path}")
    return pay, key


def local_public_key(key: Ed25519PrivateKey) -> str:
    raw = key.public_key().public_bytes_raw()
    return WEBHOOK_PUBLIC_KEY_PREFIX + base64.b64encode(raw).decode()


def listen(
    pay: PhalaPay,
    key: Ed25519PrivateKey,
    url: str,
    types: Sequence[str] | None,
    *,
    http: httpx.Client,
) -> None:
    """Forwards every new event of the account to `url`, signed with `key`, until interrupted."""
    forwarded: set[str] = set()
    polled = time.time()
    while True:
        started = time.time()
        try:
            created_gte = int(polled) - OVERLAP_SECONDS
            events = list(pay.events.list(types=types, created_gte=created_gte))
        except (ApiError, TransportError) as error:
            if not _transient(error):
                raise
            print(f"cannot read events ({printable(error)}); trying again", file=sys.stderr)
        else:
            polled = started
            for event in reversed(events):
                if event.id not in forwarded:
                    forwarded.add(event.id)
                    envelope = event.to_dict()
                    del envelope["pending_webhooks"]  # not part of a delivery
                    _forward(http, url, key, envelope)
        time.sleep(POLL_SECONDS)


def _forward(
    http: httpx.Client,
    url: str,
    key: Ed25519PrivateKey,
    event: Mapping[str, Any],
) -> None:
    status = _deliver(http, url, key, event)
    for _ in range(RETRIES):
        if _accepted(status):
            break
        time.sleep(1)
        status = _deliver(http, url, key, event)
    _report(event, status)


def trigger(
    pay: PhalaPay,
    key: Ed25519PrivateKey,
    url: str,
    event_type: str,
    quote_id: str,
    *,
    http: httpx.Client,
    check: bool = False,
) -> bool:
    """Sends one signed `event_type` of a deposit that would pay the quote; returns whether the
    receiver accepted it. With `check`, sends it again and in two forged forms, and returns
    whether the receiver answered 2xx to the first two and 400 to the forged."""
    pay.account.retrieve()  # raises unless the key is of the pinned account, which signs below
    event = deposit_event(pay.pins.account, pay.quotes.retrieve(quote_id), event_type)
    cases = [(key, event, True, "")]
    if check:
        cases = [
            (key, event, True, "first"),
            (key, event, True, "duplicate"),
            (Ed25519PrivateKey.generate(), event, False, "foreign signature"),
            (key, {**event, "account": "acct_" + "0" * 32}, False, "other account"),
        ]
    passed = True
    for signing_key, sent, genuine, case in cases:
        status = _deliver(http, url, signing_key, sent)
        ok = _accepted(status) if genuine else status == 400
        passed = passed and ok
        note = f"{case}: {'ok' if ok else 'expected 2xx' if genuine else 'expected 400'}"
        _report(sent, status, note if case else "")
    return passed


def deposit_event(account: str, quote: Quote, event_type: str) -> dict[str, Any]:
    """The event of a deposit that would pay `quote` exactly. Everything in it derives from the
    quote, so the types describe one deposit and a repeat is the same event."""
    amount_atomic = quote.amount_atomic
    if (
        type(quote.amount) is not int
        or not isinstance(amount_atomic, str)
        or not re.fullmatch(r"[1-9][0-9]{0,77}", amount_atomic)  # at most a uint256's digits
    ):
        raise ResponseValidationError("the quote has a malformed amount")
    tx_hash = "0x" + keccak256(f"phala-pay trigger:{quote.id}".encode()).hex()
    deposit = deposit_id(quote.chain_id, tx_hash, 0)
    subject = parse_id(DEPOSIT, deposit)
    refunded, reversed_ = event_type == "deposit.refunded", event_type == "deposit.reversed"
    refunded_atomic = int(amount_atomic) // 2 if refunded else 0
    # The service's formula: the refunded share of the credit, rounded down.
    refunded_amount = quote.amount * refunded_atomic // int(amount_atomic)
    if refunded:
        if not refunded_amount:
            raise ConfigurationError("half of this quote is less than one cent: use a larger one")
        subject = uuid.uuid5(DEPOSIT_NAMESPACE, f"phala-pay trigger refund:{subject}")
    snapshot = {
        "id": deposit,
        "object": "deposit",
        "livemode": quote.livemode,
        "client_reference_id": quote.client_reference_id,
        "quote": quote.id,
        "deposit_address": quote.deposit_address,
        "status": "reversed" if reversed_ else "credited",
        "final": refunded,  # only a final deposit is refunded, and it is never reversed
        "final_at": quote.created if refunded else None,
        "swept": False,
        "rejection_reason": None,
        "chain_id": quote.chain_id,
        "asset": quote.asset,
        # The quote names its token only in `ethereum:<token>@<chain>/transfer?…`.
        "asset_contract": quote.payment_uri.removeprefix("ethereum:").partition("@")[0],
        "amount_atomic": amount_atomic,
        "amount": quote.amount,
        "currency": quote.currency,
        "exchange_rate": quote.exchange_rate,
        "price_source": "quote",
        "valued_at": quote.created,
        "address": quote.address,
        "from_address": "0x" + "00" * 20,
        "tx_hash": tx_hash,
        "receipt_log_index": 0,
        "revision": 0,
        "log_index": 0,
        "block_number": 1,
        "block_hash": "0x" + "00" * 32,
        "block_time": quote.created,
        "amount_refunded_atomic": str(refunded_atomic),
        "refunded": False,
        "amount_refunded": refunded_amount,
        "amount_reversed": quote.amount if reversed_ else 0,
        "replaces": None,
        "replaced_by": None,
        "created": quote.created,
        "metadata": quote.metadata.to_dict(),
    }
    return {
        "id": event_id(event_type, subject),
        "object": "event",
        "account": account,
        "livemode": quote.livemode,
        "type": event_type,
        "created": quote.created,
        "actor": "system",
        "request": None,
        "data": {"object": snapshot},
    }


def _deliver(
    http: httpx.Client, url: str, key: Ed25519PrivateKey, event: Mapping[str, Any]
) -> int | None:
    """Posts the event signed as the service signs a delivery; the answer's status, if any."""
    body = json.dumps(event, separators=(",", ":")).encode()
    headers = sign_webhook(key, event["id"], int(time.time()), body)
    try:
        headers["content-type"] = "application/json"
        with http.stream("POST", url, content=body, headers=headers) as response:
            return response.status_code  # never the body, which may not end
    except httpx.HTTPError:
        return None


def _accepted(status: int | None) -> bool:
    return status is not None and 200 <= status < 300


def _report(event: Mapping[str, Any], status: int | None, note: str = "") -> None:
    now = time.strftime("%Y-%m-%d %H:%M:%S")
    line = f"{now}  --> {event['type']} {event['id']}   <-- {status or 'no answer'}  {note}"
    print(printable(line.rstrip()), flush=True)
