"""`phala-pay listen` and `phala-pay trigger`, run as the command against a mocked service and a
receiver that verifies: the FastAPI examples, or `construct_event`."""

from __future__ import annotations

import importlib
import json
import sqlite3
import sys
import time
import uuid
from collections.abc import Callable, Iterator
from dataclasses import replace
from functools import partial
from pathlib import Path
from typing import Any

import httpx
import pytest
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from fastapi.testclient import TestClient

from phala_pay import (
    PhalaPay,
    Pins,
    encode_pins,
    sign_webhook,
    verify_webhook,
)
from phala_pay.__main__ import main
from phala_pay._local_webhooks import (
    TRIGGERS,
    deposit_event,
    local_public_key,
)
from phala_pay._pins import LOCAL_KEY_VERSION
from phala_pay._transport import Transport
from phala_pay.addresses import DEPOSIT_NAMESPACE
from phala_pay.errors import SignatureError
from phala_pay.models import Quote

from ._support import EPOCH, FIXTURES, KEY, QUOTE_ID, _delivery, _quote, load, pins, valid_key

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "examples"))

from fastapi_app import create_app

LOCAL_SEED = bytes([5] * 32)
LOCAL_KEY = Ed25519PrivateKey.from_private_bytes(LOCAL_SEED)
URL = "http://localhost:3000/webhooks/phala-pay"
FIXTURE = "trigger-v1.json"


def local_pins(**changes: Any) -> Pins:
    keys = (*pins().webhook_keys, (LOCAL_KEY_VERSION, local_public_key(LOCAL_KEY)))
    return replace(pins(), **{"webhook_keys": keys, **changes})


class World:
    """The service at the pinned origin, the receiver at `URL`, and the env file and seed."""

    def __init__(self, directory: Path) -> None:
        self.directory = directory
        self.service: list[httpx.Request] = []
        self.received: list[httpx.Request] = []
        self.answer: Callable[[httpx.Request], httpx.Response] = lambda _: httpx.Response(204)
        self.polls: list[list[dict[str, Any]] | Exception | httpx.Response] = []
        self.account = pins().account  # the one the key belongs to
        self.quote: dict[str, object] = {}
        self.configure(KEY, local_pins())

    def configure(self, key: str, trust: Pins, seed: str = LOCAL_SEED.hex()) -> None:
        (self.directory / ".phala-pay").mkdir(exist_ok=True)
        (self.directory / ".phala-pay/test.webhook-seed").write_text(seed + "\n")
        (self.directory / ".env").write_text(
            f"# mine\nPORT=3000\nPHALA_PAY_API_KEY={key}\nPHALA_PAY_PINS='{encode_pins(trust)}'\n"
        )

    def send(self, request: httpx.Request) -> httpx.Response:
        if request.url.host == "localhost":
            self.received.append(request)
            return self.answer(request)
        self.service.append(request)
        if request.url.path == "/v1/events":
            page = self.polls.pop(0)
            if isinstance(page, Exception):
                raise page
            if isinstance(page, httpx.Response):
                return page
            return httpx.Response(
                200, json={"object": "list", "url": "u", "has_more": False, "data": page}
            )
        if request.url.path == "/v1/account":
            account = {"id": self.account, "object": "account", "livemode": False, "name": "n"}
            state = {"charges_enabled": True, "paused_scopes": [], "webhook_keys": []}
            return httpx.Response(200, json={**account, **state, "created": 1})
        quote = _quote(id=request.url.path.rpartition("/")[2], **self.quote)
        return httpx.Response(200, json=quote)

    def run(self, *argv: str, url: str = URL) -> int:
        return main([*argv, "--forward-to", url, "--env-file", str(self.directory / ".env")])


@pytest.fixture
def world(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> World:
    world = World(tmp_path)
    monkeypatch.setattr(httpx.HTTPTransport, "handle_request", lambda _, sent: world.send(sent))
    monkeypatch.setattr("phala_pay._client.Transport", partial(Transport, sleep=lambda _: None))
    for name in ("PHALA_PAY_API_KEY", "PHALA_PAY_PINS"):
        monkeypatch.delenv(name, raising=False)

    def sleep(_: float) -> None:
        if not world.polls:
            raise KeyboardInterrupt

    monkeypatch.setattr(time, "sleep", sleep)
    return world


@pytest.fixture(params=["fastapi_app", "fastapi_quickstart"])
def balance(
    world: World, request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch
) -> Callable[[], int]:
    """The team's balance in each FastAPI example, which becomes the receiver."""
    if request.param == "fastapi_quickstart":
        monkeypatch.setenv("PHALA_PAY_API_KEY", KEY)
        monkeypatch.setenv("PHALA_PAY_PINS", encode_pins(local_pins()))
        monkeypatch.delitem(sys.modules, "fastapi_quickstart", raising=False)
        quickstart = importlib.import_module("fastapi_quickstart")
        app = TestClient(quickstart.app)
    else:
        database = str(world.directory / "product.sqlite3")
        pay = PhalaPay(KEY, pins=local_pins())
        app = TestClient(
            create_app(pay, database, lambda: "team-42", chain_id=11155111, asset="pha")
        )
    world.answer = lambda sent: app.post(
        sent.url.path, content=sent.content, headers=dict(sent.headers)
    )

    def read() -> int:
        if request.param == "fastapi_quickstart":
            return int(quickstart.balances.get("team-42", 0))
        with sqlite3.connect(database) as db:
            row = db.execute("SELECT amount FROM balances WHERE team = 'team-42'").fetchone()
        return 0 if row is None else int(row[0])

    return read


def listed(event_type: str, number: int, created: int, **extra: object) -> dict[str, Any]:
    body, _ = _delivery(event_type, event_id=f"evt_{number:032x}")
    return {**json.loads(body), "created": created, "pending_webhooks": 0, **extra}


def test_trigger_credits_refunds_and_reverses_each_deposit_once(
    world: World, balance: Callable[[], int]
) -> None:
    for event_type, expected in (("deposit.credited", 2500), ("deposit.refunded", 1250)):
        for _ in range(2):
            assert world.run("trigger", event_type, "--quote", QUOTE_ID) == 0
            assert balance() == expected
    other = "qt_" + "0e" * 16
    for event_type, expected in (("deposit.credited", 3750), ("deposit.reversed", 1250)):
        for _ in range(2):
            assert world.run("trigger", event_type, "--quote", other) == 0
            assert balance() == expected
    assert {request.method for request in world.service} == {"GET"}


def test_check_passes_the_example_and_fails_a_receiver_that_skips_verification(
    world: World, balance: Callable[[], int], capsys: pytest.CaptureFixture[str]
) -> None:
    command = ("trigger", "deposit.credited", "--quote", QUOTE_ID, "--check")
    assert world.run(*command) == 0
    assert balance() == 2500
    world.answer = lambda _: httpx.Response(200)
    assert world.run(*command) == 1
    assert capsys.readouterr().out.count("expected 400") == 2


@pytest.mark.parametrize("command", [("listen",), ("trigger", "deposit.credited", "--quote", "q")])
def test_live_mode_and_an_unpinned_local_key_are_refused_before_any_request(
    world: World, command: tuple[str, ...], capsys: pytest.CaptureFixture[str]
) -> None:
    live, live_pins = valid_key(live=True), replace(pins(), livemode=True)
    for key, trust, seed in (
        (live, live_pins, LOCAL_SEED.hex()),
        (live, local_pins(), LOCAL_SEED.hex()),
        (KEY, live_pins, LOCAL_SEED.hex()),
        (KEY, pins(), LOCAL_SEED.hex()),
        (KEY, local_pins(), "06" * 32),
        (KEY, local_pins(), "not hex"),
    ):
        world.configure(key, trust, seed)
        assert world.run(*command) == 1
        output = "".join(capsys.readouterr())
        assert key not in output
        assert seed not in output
    assert world.service == world.received == []


def test_listen_forwards_new_events_without_an_endpoint_even_older_ones(
    world: World, capsys: pytest.CaptureFixture[str]
) -> None:
    now = int(time.time())
    first = listed("deposit.credited", 1, now)
    # Its transaction began earlier and committed later: it appears behind `first`.
    late = listed("deposit.refunded", 2, now - 30, future_field={"a": None})
    world.polls = [[first], [first, late], [first, late]]
    received = []

    def answer(request: httpx.Request) -> httpx.Response:
        with PhalaPay(KEY, pins=local_pins()) as merchant:
            received.append(merchant.webhooks.construct_event(request.content, request.headers).id)
        return httpx.Response(200)

    world.answer = answer
    assert world.run("listen", "--events", "deposit.*,quote.expired") == 130
    assert received == [first["id"], late["id"]]
    for event, request in zip((first, late), world.received, strict=True):
        assert {**json.loads(request.content), "pending_webhooks": 0} == event
    assert {request.url.path for request in world.service} == {"/v1/events"}
    query = world.service[0].url.params
    assert query.get_list("types[]") == ["deposit.*", "quote.expired"]
    assert abs(int(query["created[gte]"]) - (now - 120)) <= 2
    assert f"--> deposit.refunded {late['id']}   <-- 200" in capsys.readouterr().out


def test_listen_outlives_an_unreachable_service_and_receiver(
    world: World, capsys: pytest.CaptureFixture[str]
) -> None:
    event = listed("deposit.credited", 1, int(time.time()))
    unreachable: list[list[dict[str, Any]] | Exception | httpx.Response] = [
        httpx.ConnectError("down")
    ] * 4
    world.polls = [*unreachable, [event], [event]]
    world.answer = lambda _: httpx.Response(500)
    assert world.run("listen") == 130
    assert len(world.received) == 4
    captured = capsys.readouterr()
    assert "trying again" in captured.err
    assert captured.out.count("<-- 500") == 1


def test_trigger_refuses_pins_of_another_account_than_the_key(world: World) -> None:
    world.account, world.quote = "acct_" + "0b" * 16, {"status": "expired"}
    assert world.run("trigger", "deposit.credited", "--quote", QUOTE_ID) == 1
    assert world.received == []


def verify(request: httpx.Request, *, signature: bool = True, account: bool = True) -> int:
    sent = json.loads(request.content)
    if account and sent["account"] != pins().account:
        return 400
    try:
        if signature:
            verify_webhook(
                request.headers,
                request.content,
                LOCAL_KEY.public_key(),
                expected_account=sent["account"],
                expected_livemode=False,
            )
    except SignatureError:
        return 400
    return 204


@pytest.mark.parametrize(
    ("receiver", "unexpected"),
    [
        (verify, []),
        (partial(verify, signature=False), ["foreign signature"]),
        (partial(verify, account=False), ["other account"]),
    ],
)
def test_check_names_the_one_verification_a_receiver_skips(
    world: World,
    capsys: pytest.CaptureFixture[str],
    receiver: Callable[[httpx.Request], int],
    unexpected: list[str],
) -> None:
    world.answer = lambda sent: httpx.Response(receiver(sent))
    command = ("trigger", "deposit.credited", "--quote", QUOTE_ID, "--check")
    assert world.run(*command) == bool(unexpected)
    lines = capsys.readouterr().out.splitlines()
    assert len(lines) == 4
    assert [line for line in lines if "expected 400" in line] == [
        line for line in lines if any(case in line for case in unexpected)
    ]


def test_check_takes_a_rate_limit_for_no_refusal(world: World) -> None:
    world.answer = lambda _: httpx.Response(204 if len(world.received) <= 2 else 429)
    assert world.run("trigger", "deposit.credited", "--quote", QUOTE_ID, "--check") == 1


def test_a_triggered_refund_is_what_the_service_would_send(world: World) -> None:
    # 100 cents for 101 units: half is 50 units, whose share is 49.5 cents, rounded down.
    world.quote = {"amount": 100, "amount_atomic": "101"}
    assert world.run("trigger", "deposit.refunded", "--quote", QUOTE_ID) == 0
    event = json.loads(world.received[0].content)
    deposit = event["data"]["object"]
    assert (deposit["amount_refunded_atomic"], deposit["amount_refunded"]) == ("50", 49)
    # Its id derives from the refund, not from the deposit.
    of_deposit = f"deposit.refunded:{uuid.UUID(deposit['id'].removeprefix('dep_'))}"
    assert event["id"] != "evt_" + uuid.uuid5(DEPOSIT_NAMESPACE, of_deposit).hex

    for too_small in ({"amount": 1}, {"amount_atomic": "1"}):
        world.quote = dict(too_small)
        assert world.run("trigger", "deposit.refunded", "--quote", QUOTE_ID) == 1
    assert len(world.received) == 1


@pytest.mark.parametrize("event_type", TRIGGERS)
@pytest.mark.parametrize(
    "malformed",
    [
        *({"amount_atomic": value} for value in ("0", "", "-7", "7.5", "0x7f", "٣", "7" * 5000)),
        {"amount_atomic": 77},
        {"amount": None},
    ],
    ids=lambda fields: ascii(fields)[:30],
)
def test_a_quote_with_a_malformed_amount_forwards_nothing(
    world: World,
    capsys: pytest.CaptureFixture[str],
    event_type: str,
    malformed: dict[str, object],
) -> None:
    world.quote = {"status": "expired", **malformed}
    assert world.run("trigger", event_type, "--quote", QUOTE_ID) == 1
    assert world.received == []
    assert capsys.readouterr().err == "phala-pay: the quote has a malformed amount\n"


def test_output_hides_the_urls_secrets_and_escapes_control_characters(
    world: World, capsys: pytest.CaptureFixture[str]
) -> None:
    world.polls = [[listed("new.\x1b[2Jtype", 1, int(time.time()))]]
    url = "http://user:hunter2@localhost:3000/hook?token=s3cret#part"
    assert world.run("listen", url=url) == 130
    assert str(world.received[0].url).startswith("http://user:hunter2@localhost:3000/hook?token")
    failure = {"error": {"code": "invalid", "message": "no\x1b]0;title\x07\u009b"}}
    world.polls = [httpx.Response(400, json=failure)]
    assert world.run("listen", url=url) == 1
    captured = capsys.readouterr()
    assert "to http://localhost:3000/hook\n" in captured.out
    assert "\\x1b[2J" in captured.out
    assert "\\x1b]0;title" in captured.err
    output = captured.out + captured.err
    assert all(char.isprintable() or char == "\n" for char in output)
    assert not [secret for secret in ("user", "hunter2", "token", "part") if secret in output]


def test_listen_never_reads_a_response_body(world: World) -> None:
    class Endless(httpx.SyncByteStream):
        def __iter__(self) -> Iterator[bytes]:
            raise AssertionError("read")

    world.polls = [[listed("deposit.credited", 1, int(time.time()))]]
    world.answer = lambda _: httpx.Response(200, stream=Endless())
    assert world.run("listen") == 130
    assert len(world.received) == 1


def fixture() -> dict[str, Any]:
    """What `trigger` sends for one quote, which the JS server SDK's tests verify."""
    quote = _quote(status="expired")
    events = [deposit_event(pins().account, Quote.from_dict(quote), kind) for kind in TRIGGERS]
    bodies = [json.dumps(event, separators=(",", ":")) for event in events]
    return {
        "schema_version": 1,
        "group": "trigger",
        "pins": encode_pins(local_pins()),
        "now": EPOCH,
        "deliveries": [
            {
                "headers": sign_webhook(LOCAL_KEY, event["id"], EPOCH, body.encode()),
                "body": body,
            }
            for event, body in zip(events, bodies, strict=True)
        ],
    }


def test_the_shared_fixture_is_what_trigger_sends(
    world: World, monkeypatch: pytest.MonkeyPatch
) -> None:
    assert load(FIXTURE) == fixture()
    monkeypatch.setattr(time, "time", lambda: EPOCH)
    for event_type, delivery in zip(TRIGGERS, load(FIXTURE)["deliveries"], strict=True):
        assert world.run("trigger", event_type, "--quote", QUOTE_ID) == 0
        sent = world.received[-1]
        assert sent.content.decode() == delivery["body"]
        assert delivery["headers"].items() <= dict(sent.headers).items()


if __name__ == "__main__":  # regenerate: uv run python -m tests.test_local_webhooks
    (FIXTURES / FIXTURE).write_text(json.dumps(fixture(), indent=2) + "\n", encoding="utf-8")
