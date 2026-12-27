"""The FastAPI example: quote creation for the checkout and idempotent webhook fulfillment."""

from __future__ import annotations

import contextlib
import json
import sqlite3
import sys
import threading
import time
from pathlib import Path
from typing import Annotated, Any

import httpx
import pytest
from fastapi import Header
from fastapi.testclient import TestClient

from phala_pay import PhalaPay, balance_delta, sign_webhook

from ._support import (
    ACCOUNT,
    EVENT_ID,
    KEY,
    QUOTE_ID,
    SERVICE_KEY,
    _deposit,
    pins,
)
from ._support import _quote as quote_object

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "examples"))

import fastapi_app
from fastapi_app import create_app


def signed_in(x_team: Annotated[str, Header()]) -> str:
    """The tests' authentication."""
    return x_team


SECRET = f"{QUOTE_ID}_secret_{'ab' * 24}"


@pytest.fixture
def app(tmp_path: Path) -> tuple[TestClient, list[httpx.Request], Path]:
    requests: list[httpx.Request] = []

    def service(request: httpx.Request) -> httpx.Response:
        requests.append(request)
        body = json.loads(request.content)
        if body["amount"] == 5000:
            raise httpx.ConnectError("down")
        if body["amount"] < 100:
            return httpx.Response(
                400,
                json={
                    "error": {
                        "type": "invalid_request_error",
                        "code": "amount_too_small",
                        "message": "internal detail",
                        "param": "amount",
                        "doc_url": "https://phala-network.github.io/phala-pay/#section/Errors/amount_too_small",
                    }
                },
            )
        return httpx.Response(200, json=quote_object(client_secret=SECRET))

    client = PhalaPay(KEY, pins=pins(), transport=httpx.MockTransport(service), max_attempts=1)
    database = tmp_path / "product.sqlite3"
    api = create_app(
        client,
        str(database),
        signed_in,
        chain_id=11155111,
        asset="pha",
    )
    return TestClient(api), requests, database


def test_topup_returns_the_client_secret_and_keys_the_quote_by_order(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, requests, _ = app
    response = _topup(http, 2500)
    assert response.status_code == 200
    assert response.json()["client_secret"] == SECRET
    assert response.json()["expected_address"] == quote_object()["address"]
    sent = requests[0]
    assert json.loads(sent.content)["client_reference_id"] == "team-42"
    assert json.loads(sent.content)["metadata"] == {"order_id": response.json()["order_id"]}
    assert sent.headers["idempotency-key"] == f'"{response.json()["order_id"]}"'


def test_a_retried_attempt_reuses_its_order_and_only_its_teams(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, requests, _ = app
    first, retry = _topup(http, 2500), _topup(http, 2500)
    assert first.json() == retry.json()
    assert requests[0].headers["idempotency-key"] == requests[1].headers["idempotency-key"]
    others = [_topup(http, 2500, key="second"), _topup(http, 2500, team="team-43")]
    assert len({first.json()["order_id"], *(other.json()["order_id"] for other in others)}) == 3
    assert _topup(http, 2600).json() == {"detail": {"code": "idempotency_key_reused"}}


def test_a_retry_after_the_service_forgot_the_key_keeps_the_orders_quote(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, _, database = app
    assert _topup(http, 2500).status_code == 200
    # The retry's quote then differs from the one the order has.
    first = "qt_" + "0f" * 16
    with sqlite3.connect(database) as db:
        db.execute("UPDATE orders SET quote = ?", (first,))
    late = _topup(http, 2500)
    assert (late.status_code, late.json()) == (409, {"detail": {"code": "attempt_expired"}})
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT quote FROM orders").fetchall() == [(first,)]


def test_an_unreachable_service_is_worth_a_retry(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    response = _topup(app[0], 5000)
    assert response.status_code == 503
    assert response.json() == {"detail": {"code": "unavailable"}}


def test_topup_passes_on_only_the_error_code(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, _, _ = app
    response = _topup(http, 99)
    assert response.status_code == 400
    assert response.json() == {"detail": {"code": "amount_too_small"}}
    assert _topup(http, 0).status_code == 422
    assert http.post("/topups", json={"amount": 100, "idempotency_key": "k"}).status_code == 422


def _topup(http: TestClient, amount: int, key: str = "first", team: str = "team-42") -> Any:
    body = {"amount": amount, "idempotency_key": key}
    return http.post("/topups", json=body, headers={"x-team": team})


def _delivery(
    event_type: str, event_id: str = EVENT_ID, account: str = ACCOUNT, **deposit: object
) -> tuple[bytes, dict[str, str]]:
    body = json.dumps(
        {
            "id": event_id,
            "object": "event",
            "account": account,
            "livemode": False,
            "type": event_type,
            "created": 1_790_000_321,
            "actor": "system",
            "request": None,
            "data": {"object": _deposit() | deposit},
        }
    ).encode()
    return body, sign_webhook(SERVICE_KEY, event_id, int(time.time()), body)


def _credited(body_amount: int = 2500, account: str = ACCOUNT) -> tuple[bytes, dict[str, str]]:
    return _delivery("deposit.credited", account=account, amount=body_amount)


def _deliver(http: TestClient, delivery: tuple[bytes, dict[str, str]]) -> None:
    body, headers = delivery
    response = http.post("/webhooks/phala-pay", content=body, headers=headers)
    assert response.status_code == 200


def _balance(database: Path) -> int:
    with sqlite3.connect(database) as db:
        row = db.execute("SELECT amount FROM balances WHERE team = 'team-42'").fetchone()
    return 0 if row is None else int(row[0])


def _event_id(number: int) -> str:
    return f"evt_{number:032x}"


def test_webhook_credits_each_deposit_once(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, _, database = app
    for _ in range(2):
        _deliver(http, _credited())
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT team, amount FROM balances").fetchall() == [("team-42", 2500)]
        assert db.execute("SELECT count(*) FROM deposits").fetchone() == (1,)


def test_partial_refunds_take_back_their_share_in_any_order(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, _, database = app
    credited = _credited()
    third = _delivery(
        "deposit.refunded", _event_id(1), amount_refunded_atomic="33", amount_refunded=825
    )
    whole = _delivery(
        "deposit.refunded",
        _event_id(2),
        amount_refunded_atomic="100",
        amount_refunded=2500,
        refunded=True,
    )
    # The first refund's snapshot arrives before the credit it takes back from.
    _deliver(http, third)
    assert _balance(database) == 2500 - 825
    _deliver(http, credited)
    assert _balance(database) == 2500 - 825
    _deliver(http, whole)
    assert _balance(database) == 0
    # A late or repeated older snapshot never gives the refunded credit back.
    for delivery in (third, credited, third):
        _deliver(http, delivery)
    assert _balance(database) == 0


def test_a_reversal_delivered_before_the_credit_nets_to_zero(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, _, database = app
    reversed_ = _delivery("deposit.reversed", _event_id(3), status="reversed", amount_reversed=2500)
    _deliver(http, reversed_)
    assert _balance(database) == 0
    _deliver(http, _credited())
    assert _balance(database) == 0
    with sqlite3.connect(database) as db:
        (stored,) = db.execute("SELECT snapshot FROM deposits").fetchone()
    assert json.loads(stored)["status"] == "reversed"


def test_a_reversal_after_the_credit_takes_it_back(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, _, database = app
    _deliver(http, _credited())
    assert _balance(database) == 2500
    _deliver(
        http,
        _delivery("deposit.reversed", _event_id(4), status="reversed", amount_reversed=2500),
    )
    assert _balance(database) == 0


def test_another_amount_keeps_the_first_credit_and_is_reported(
    app: tuple[TestClient, list[httpx.Request], Path], caplog: pytest.LogCaptureFixture
) -> None:
    http, _, database = app
    _deliver(http, _credited())
    _deliver(http, _credited(2600))
    assert _balance(database) == 2500
    assert "not applied: valuation changed" in caplog.text


def test_simultaneous_deliveries_credit_once(
    app: tuple[TestClient, list[httpx.Request], Path], monkeypatch: pytest.MonkeyPatch
) -> None:
    http, _, database = app
    both_have_read = threading.Barrier(2)

    def meet(previous: Any, deposit: Any) -> Any:
        # Without a lock both deliveries get here, having read no snapshot. With it, one waits for
        # the other's commit instead, and this gives up.
        with contextlib.suppress(threading.BrokenBarrierError):
            both_have_read.wait(timeout=1)
        return balance_delta(previous, deposit)

    monkeypatch.setattr(fastapi_app, "balance_delta", meet)
    deliveries = [threading.Thread(target=_deliver, args=(http, _credited())) for _ in range(2)]
    for thread in deliveries:
        thread.start()
    for thread in deliveries:
        thread.join()
    assert _balance(database) == 2500


def test_every_delivery_is_kept_as_received(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, _, database = app
    credit = _credited()
    contradiction = _delivery("deposit.refunded", _event_id(5), amount=2600)
    unknown = _delivery("deposit.archived", _event_id(6))
    for delivery in (credit, credit, contradiction, unknown):
        _deliver(http, delivery)
    assert _balance(database) == 2500
    with sqlite3.connect(database) as db:
        kept = db.execute("SELECT * FROM deliveries").fetchall()
    expected = [
        (headers["webhook-id"], body, headers["webhook-timestamp"], headers["webhook-signature"])
        for body, headers in (credit, contradiction, unknown)
    ]
    assert sorted(kept) == sorted(expected)


def test_webhook_refuses_a_forged_delivery(
    app: tuple[TestClient, list[httpx.Request], Path],
) -> None:
    http, _, database = app
    body, headers = _credited()
    forged = body.replace(b'"amount": 2500', b'"amount": 999999')
    assert http.post("/webhooks/phala-pay", content=forged, headers=headers).status_code == 400
    assert http.post("/webhooks/phala-pay", content=body).status_code == 400
    # Signed with the pinned key, but another account's event: refused.
    other_body, other_headers = _credited(account="acct_" + "b2" * 16)
    response = http.post("/webhooks/phala-pay", content=other_body, headers=other_headers)
    assert response.status_code == 400
    with sqlite3.connect(database) as db:
        assert db.execute("SELECT count(*) FROM balances").fetchone() == (0,)


def test_the_quickstart_shows_the_example_files() -> None:
    root = Path(__file__).resolve().parents[3]
    quickstart = (root / "docs/quickstart.md").read_text()
    for language, path in (
        ("js", "sdk/examples/express_quickstart.mjs"),
        ("python", "sdk/examples/fastapi_quickstart.py"),
        ("tsx", "deploy/product/web/src/snippets/Quickstart.tsx"),
    ):
        assert f"```{language}\n{(root / path).read_text()}```" in quickstart, path
