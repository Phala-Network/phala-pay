"""`phala-pay setup`, run as the command against a service in memory that keeps its state."""

from __future__ import annotations

import base64
import io
import json
import os
import re
import stat
import subprocess
import time
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

import httpx
import pytest

from phala_pay import PhalaPay, _setup, parse_pins
from phala_pay.__main__ import main
from phala_pay._local_webhooks import open_test_client, read_env
from phala_pay._pins import LOCAL_KEY_VERSION
from phala_pay.addresses import FORWARDER_FACTORY, FORWARDER_IMPLEMENTATION, same_address
from phala_pay.attestation import attestation_report_data

from ._support import ACCOUNT, SERVICE_PUBLIC_KEY, TREASURY, error, valid_key

REPOSITORY = Path(__file__).resolve().parents[3]
APP_ID, COMPOSE_HASH = "ab" * 20, "cd" * 32
OS_HASH = re.findall(r"^os_hash=(\w+)$", _setup.VERIFIER.read_text(), re.MULTILINE)[0]
IDENTITY = ("--app-id", APP_ID, "--compose-hash", COMPOSE_HASH)
UNVERIFIED = "--allow-unverified-test-keys"
SIGNATURE = "0x" + "5a" * 65
# The checkout server's key of docs/integration.md, "Manage API keys".
PERMISSIONS = {
    "quotes.write",
    "deposit_addresses.write",
    "deposits.read",
    "events.read",
    "refunds.read",
    "account.read",
}


class Killed(BaseException):
    """The process ends here: nothing in the command may catch it."""


class World:
    """The service, the verifier, the terminal, and a count of the writes to end the run at."""

    def __init__(self, directory: Path, capsys: pytest.CaptureFixture[str], live: bool) -> None:
        self.directory, self.capsys, self.live = directory, capsys, live
        self.env = directory / ".env"
        self.state = directory / ".phala-pay"
        self.secrets: dict[str, dict[str, Any]] = {}
        self.operator_key = self.issue("operator", None)
        self.typed, self.signature = self.operator_key, SIGNATURE
        self.treasuries: list[dict[str, Any]] = []
        self.treasury_status = "active"
        self.settings: dict[str, Any] = {"status": "unconfigured", "chains": []}
        self.endpoints: list[dict[str, Any]] = []
        self.webhook_keys: list[dict[str, Any]] = [{"version": 1, "public_key": SERVICE_PUBLIC_KEY}]
        self.verified: dict[str, str] = {}  # what the verifier finds instead of the truth
        self.absent: set[str] = set()  # tools this machine lacks
        self.requests: list[httpx.Request] = []
        self.steps, self.kill_at = 0, -1

    def issue(self, name: str, permissions: list[str] | None) -> str:
        number = len(self.secrets)
        key = valid_key(live=self.live, restricted=bool(permissions), fill=chr(ord("B") + number))
        self.secrets[key] = {
            "id": f"key_{number:032x}",
            "object": "api_key",
            "livemode": self.live,
            "type": "restricted" if permissions else "secret",
            "name": name,
            "redacted": f"{key[:13]}…{key[-4:]}",
            "status": "active",
            "permissions": permissions,
            "created": 1,
        }
        return key

    def step(self) -> None:
        self.steps += 1
        if self.steps == self.kill_at:
            raise Killed

    def handle(self, request: httpx.Request) -> httpx.Response:
        self.requests.append(request)
        writes = request.method != "GET"
        if writes:
            self.step()
        answer = self.answer(request)
        if writes:
            self.step()
        return answer

    def answer(self, request: httpx.Request) -> httpx.Response:
        key = self.secrets.get(request.headers["authorization"].removeprefix("Bearer "))
        if key is None or key["status"] != "active":
            return error(401, "invalid_api_key")
        path = request.url.path.removeprefix("/v1/")
        allowed = path == "account" and "account.read" in (key["permissions"] or [])
        if key["type"] == "restricted" and not allowed:
            return error(403, "permission_denied")
        if request.method == "GET":
            return httpx.Response(200, json=self.read(path, request))
        if request.method == "DELETE":
            revoked = next(k for k in self.secrets.values() if path.endswith(k["id"]))
            assert revoked is not key
            revoked["status"] = "revoked"
            return httpx.Response(200, json=revoked)
        body = json.loads(request.content)
        if body.get("signature", SIGNATURE) != SIGNATURE:
            return error(400, "invalid_signature")
        return httpx.Response(200, json=self.write(path, body))

    def read(self, path: str, request: httpx.Request) -> dict[str, Any]:
        if path == "attestation":
            return self.attestation(request.url.params["nonce"])
        if path == "payment_settings":
            return self.payment_settings()
        if path == "account":
            account = {"id": ACCOUNT, "object": "account", "livemode": self.live, "name": "n"}
            state = {"charges_enabled": True, "paused_scopes": [], "webhook_keys": []}
            return {**account, **state, "created": 1}
        data = {
            "api_keys": list(self.secrets.values()),
            "treasuries": self.treasuries,
            "webhook_endpoints": self.endpoints,
        }[path]
        return {"object": "list", "url": "u", "has_more": False, "data": data}

    def write(self, path: str, body: dict[str, Any]) -> dict[str, Any]:
        common = {"livemode": self.live, "created": 1}
        if path == "api_keys":
            secret = self.issue(body["name"], body.get("permissions"))
            return {**self.secrets[secret], "secret": secret}
        if path == "payment_settings":
            self.settings = {"status": "configured", "chains": body["chains"]}
            return self.payment_settings()
        if path == "webhook_endpoints":
            state = {"status": "enabled", "metadata": {}, "pending_deliveries": 0}
            endpoint = {"id": "we_1", "object": "webhook_endpoint", **state, **common, **body}
            self.endpoints.append(endpoint)
            return endpoint
        if path == "treasuries/challenge":
            until = int(time.time()) + 600
            expiry = datetime.fromtimestamp(until, UTC).isoformat().replace("+00:00", "Z")
            message = f"{body['address']}\nExpiration Time: {expiry}"
            challenge = {"object": "treasury_challenge", "nonce": "n", "expires_at": until}
            return {**challenge, **common, **body, "message": message}
        assert path == "treasuries"
        paid = {"address": body["message"].splitlines()[0].lower(), "chain_id": body["chain_id"]}
        state = {"status": self.treasury_status, "effective_at": 1, "kind": "eoa"}
        paused = {"crediting_paused": False, "crediting_paused_by": []}
        treasury = {"id": "tr_1", "object": "treasury", **common, **paid, **state, **paused}
        self.treasuries.append(treasury)
        return treasury

    def payment_settings(self) -> dict[str, Any]:
        common = {"object": "payment_settings", "livemode": self.live, "revision": "1"}
        rest: dict[str, Any] = {
            "updated": 1,
            "quote_creations_per_customer_per_minute": None,
            "available": [],
        }
        return {**common, **rest, **self.settings}

    def attestation(self, nonce: str) -> dict[str, Any]:
        keys = [
            (key["version"], base64.b64decode(key["public_key"].removeprefix("whpk_")))
            for key in self.webhook_keys
        ]
        report = attestation_report_data(bytes.fromhex(nonce), ACCOUNT, self.live, keys).hex()
        return {
            "object": "attestation",
            "account": ACCOUNT,
            "livemode": self.live,
            "webhook_keys": self.webhook_keys,
            "report_data": report,
            "tdx_quote": report,
        }

    def command(self, *command: str, stdin: str = "") -> subprocess.CompletedProcess[str]:
        assert not any(secret in part for secret in self.secrets for part in (*command, stdin))
        if command[0] == "git":
            return subprocess.CompletedProcess(command, 1, "", "")
        if command[0] == "docker":
            return subprocess.CompletedProcess(command, int("daemon" in self.absent), "", "")
        found = {
            "is_valid": True,
            "tcb_status": "UpToDate",
            "app_id": APP_ID,
            "compose_hash": COMPOSE_HASH,
            "os_image_hash": OS_HASH,
            "report_data": json.loads(stdin)["attestation"] + "0" * 64,
            **self.verified,
        }
        result = {"is_valid": found["is_valid"], "details": {**found, "app_info": found}}
        return subprocess.CompletedProcess(command, 0, json.dumps(result), "")

    def run(self, *argv: str) -> tuple[int, str]:
        """The exit code and the whole output, which never holds a secret."""
        self.requests.clear()
        chain = "1" if self.live else "11155111"
        base = ("setup", "--api-base", "https://service.test", "--env-file", str(self.env))
        paid = ("--treasury", f"{chain}:{TREASURY}", "--accept", f"{chain}:usdc")
        try:
            code = main([*base, *paid, *argv])
        finally:
            output = "".join(self.capsys.readouterr())
            seed = self.state / "test.webhook-seed"
            hidden = [*self.secrets, *([seed.read_text().strip()] if seed.exists() else [])]
            assert not [secret for secret in hidden if secret in output]
        return code, output

    def saved(self) -> str:
        admin = self.state / f"{'live' if self.live else 'test'}.admin-key"
        return admin.read_text() + self.env.read_text()

    def writes(self) -> list[str]:
        return [f"{r.method} {r.url.path}" for r in self.requests if r.method != "GET"]

    def files(self) -> dict[Path, tuple[bytes, int]]:
        paths = [path for path in self.directory.rglob("*") if path.is_file()]
        return {path: (path.read_bytes(), path.stat().st_mtime_ns) for path in paths}


def make(directory: Path, world_of: Any, *, live: bool = False) -> World:
    directory.mkdir(exist_ok=True)
    world: World = world_of(directory, live)
    return world


@pytest.fixture
def world_of(monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]) -> Any:
    """Makes a world and points the command at it."""

    class Terminal(io.StringIO):
        def isatty(self) -> bool:
            return True

    def create(directory: Path, live: bool = False) -> World:
        world = World(directory, capsys, live)
        replace = os.replace

        def replacing(source: str, target: Path) -> None:
            world.step()
            replace(source, target)
            world.step()

        monkeypatch.setattr(httpx.HTTPTransport, "handle_request", lambda _, r: world.handle(r))
        monkeypatch.setattr(_setup, "_run", world.command)
        monkeypatch.setattr(
            "shutil.which", lambda tool: None if tool in world.absent else f"/bin/{tool}"
        )
        monkeypatch.setattr(os, "replace", replacing)
        monkeypatch.setattr("sys.stdin", Terminal())
        monkeypatch.setattr("getpass.getpass", lambda _: world.typed)
        monkeypatch.setattr("builtins.input", lambda _: world.signature)
        return world

    return create


@pytest.fixture
def world(tmp_path: Path, world_of: Any) -> World:
    return make(tmp_path / "shop", world_of)


@pytest.fixture
def live(tmp_path: Path, world_of: Any) -> World:
    return make(tmp_path / "shop", world_of, live=True)


def assert_ready(world: World) -> None:
    values = read_env(world.env)
    runtime = values["PHALA_PAY_API_KEY"]
    assert set(world.secrets[runtime]["permissions"]) == PERMISSIONS
    pins = parse_pins(values["PHALA_PAY_PINS"])
    assert (pins.account, pins.livemode) == (ACCOUNT, world.live)
    assert same_address(pins.factory, FORWARDER_FACTORY)
    assert same_address(pins.implementation, FORWARDER_IMPLEMENTATION)
    assert pins.webhook_keys[0] == (1, SERVICE_PUBLIC_KEY)
    # The local key is in test pins only.
    assert (LOCAL_KEY_VERSION in dict(pins.webhook_keys)) is not world.live
    assert (world.state / "test.webhook-seed").exists() is not world.live
    PhalaPay(runtime, pins=pins).close()
    admin = (world.state / f"{'live' if world.live else 'test'}.admin-key").read_text().strip()
    assert world.secrets[admin]["status"] == "active"
    assert world.secrets[world.operator_key]["status"] == "revoked"
    assert stat.S_IMODE(world.state.stat().st_mode) == 0o700
    for path in (world.env, *world.state.iterdir()):
        assert stat.S_IMODE(path.stat().st_mode) == 0o600, path
    assert not list(world.state.glob("*.txt"))
    assert not list(world.state.glob(".new-*"))


def test_a_run_ends_in_an_env_file_that_loads_and_a_second_one_writes_nothing(
    world: World,
) -> None:
    world.env.write_text("# mine\nPORT=3000\nexport PHALA_PAY_PINS=old\n")
    options = (*IDENTITY, "--webhook-url", "https://shop.test/hook")
    code, output = world.run(*options)
    assert code == 0, output
    assert "Verified: genuine TDX" in output
    assert ACCOUNT in output
    assert "git does not ignore" in output
    assert_ready(world)
    assert world.env.read_text().startswith("# mine\nPORT=3000\nPHALA_PAY_PINS=ppay_pins_v1.")
    assert world.settings["chains"] == [{"chain_id": 11155111, "assets": [{"asset": "usdc"}]}]
    assert [e["enabled_events"] for e in world.endpoints] == [_setup.DEPOSIT_EVENTS]
    open_test_client(world.env)[0].close()  # `listen` and `trigger` accept it

    before = world.files()
    for typed in ("", world.operator_key):
        world.typed = typed
        assert world.run(*options)[0] == 0
        assert world.writes() == []
        assert world.files() == before


@pytest.mark.parametrize("live", [False, True])
def test_killed_around_every_write_a_rerun_finishes(
    tmp_path: Path, world_of: Any, live: bool
) -> None:
    options = (*IDENTITY, "--webhook-url", "https://shop.test/hook")
    kills = 0
    while True:
        world = make(tmp_path / f"shop-{kills}", world_of, live=live)
        world.kill_at = kills + 1
        try:
            code, _ = world.run(*options)
        except Killed:
            kills += 1
            code, output = world.run(*options)
            assert code == 0, (kills, output)
            # A key the killed run made and never saved is named.
            stray = [
                key["id"]
                for secret, key in world.secrets.items()
                if key["status"] == "active" and secret not in world.saved()
            ]
            assert re.findall(r"^Review: .* (key_\w+) ", output, re.MULTILINE) == stray
        assert_ready(world)
        if world.steps < world.kill_at:
            break
        assert len(world.treasuries) == len(world.endpoints) == 1
    # Before and after: 7 requests, and the files .gitignore, admin key, challenge, env (and seed).
    assert kills == 2 * (7 + 4 + (not live))


@pytest.mark.parametrize(
    "options",
    [IDENTITY[:2], IDENTITY[2:], (), (*IDENTITY, UNVERIFIED), (UNVERIFIED,)],
)
def test_live_mode_needs_an_identity_and_refuses_the_test_flag_before_any_request(
    live: World, options: tuple[str, ...]
) -> None:
    code, output = live.run(*options)
    assert code == 1
    assert "--app-id" in output or "--compose-hash" in output or UNVERIFIED in output
    assert live.requests == []
    assert live.files() == {}


@pytest.mark.parametrize("tool", ["docker", "daemon", "jq", "curl", "tar", "sha256sum"])
def test_live_mode_stops_without_what_verification_needs(live: World, tool: str) -> None:
    live.absent = {tool}
    assert live.run(*IDENTITY)[0] == 1
    assert live.requests == []
    assert live.files() == {}


@pytest.mark.parametrize(
    ("field", "value"),
    [
        ("is_valid", "true"),
        ("tcb_status", "OutOfDate"),
        ("app_id", "ee" * 20),
        ("compose_hash", "ee" * 32),
        ("os_image_hash", "ee" * 32),
        ("report_data", "ee" * 64),
    ],
)
@pytest.mark.parametrize("mode", [False, True])
def test_a_mismatch_stops_both_modes_before_any_write(
    tmp_path: Path, world_of: Any, mode: bool, field: str, value: str
) -> None:
    world = make(tmp_path / "shop", world_of, live=mode)
    world.verified = {field: value}
    code, output = world.run(*IDENTITY, *([] if mode else [UNVERIFIED]))
    assert code == 1
    assert "not the expected one" in output
    assert value not in output  # an observed value is never offered as the one to give
    assert world.writes() == []
    assert world.files() == {}


def test_the_test_flag_goes_on_unverified_but_never_pins_changed_keys(world: World) -> None:
    world.absent = {"docker"}
    assert world.run(*IDENTITY)[0] == 1
    code, output = world.run(UNVERIFIED)
    assert code == 0
    assert "UNVERIFIED" in output
    assert "Verified:" not in output
    assert_ready(world)

    new = "whpk_" + base64.b64encode(bytes([8] * 32)).decode()
    world.webhook_keys.insert(0, {"version": 2, "public_key": new})
    before = world.files()
    code, output = world.run(UNVERIFIED)
    assert (code, world.writes(), world.files()) == (1, [], before)
    assert "only a verified run" in output
    world.absent = set()
    assert world.run(*IDENTITY)[0] == 0
    pinned = parse_pins(read_env(world.env)["PHALA_PAY_PINS"]).webhook_keys
    assert dict(pinned)[2] == new


def test_a_signature_can_come_later_and_a_pending_treasury_leaves_the_pins_alone(
    live: World,
) -> None:
    live.signature, live.treasury_status = "", "pending"
    code, output = live.run(*IDENTITY)
    challenge = next(live.state.glob("live.treasury-1-*.txt"))
    assert code == 2
    assert str(challenge) in output
    message = challenge.read_text()
    assert live.run(*IDENTITY)[0] == 2
    assert challenge.read_text() == message  # the one being signed stays valid
    assert live.run(*IDENTITY, "--signature", f"1:{SIGNATURE}")[0] == 2
    assert live.run(*IDENTITY)[0] == 2
    assert not live.env.exists()
    live.treasuries[0]["status"] = "active"
    assert live.run(*IDENTITY)[0] == 0
    assert_ready(live)


def test_a_pending_change_to_another_treasury_stops_before_any_pins(live: World) -> None:
    assert live.run(*IDENTITY)[0] == 0
    other = "0x" + "b0" * 20
    live.treasuries.append(
        {
            **live.treasuries[0],
            "id": "tr_2",
            "address": other,
            "status": "pending",
            "effective_at": 1798372786,
        }
    )
    before = live.files()
    code, output = live.run(*IDENTITY)
    assert (code, live.writes(), live.files()) == (2, [], before)
    assert f"Treasury {other} on chain 1 applies at 2026-12-2" in output
    live.env.unlink()
    assert live.run(*IDENTITY)[0] == 2
    assert not live.env.exists()


@pytest.mark.parametrize(
    ("permissions", "missing"),
    [
        ({"account.read"}, PERMISSIONS - {"account.read"}),
        (PERMISSIONS - {"account.read"}, {"account.read"}),
        (PERMISSIONS | {"balance.read"}, set()),
        (PERMISSIONS - {"refunds.read"} | {"refunds.write"}, set()),
    ],
)
def test_a_server_key_that_cannot_serve_checkout_is_not_ready(
    world: World, permissions: set[str], missing: set[str]
) -> None:
    key = world.issue("mine", sorted(permissions))
    world.env.write_text(f"PHALA_PAY_API_KEY={key}\n")
    code, output = world.run(*IDENTITY)
    assert code == bool(missing)
    assert ("Ready" in output) is not bool(missing)
    named = re.search(r"lacks (.*): remove", output)
    assert set(named[1].split(", ") if named else []) == missing
    assert ("PHALA_PAY_PINS" in world.env.read_text()) is not bool(missing)
    assert key in world.env.read_text()


def test_settings_that_differ_are_shown_and_never_changed(world: World) -> None:
    chain = {"chain_id": 11155111, "assets": [{"asset": "pha"}]}
    world.settings = {"status": "configured", "chains": [chain]}
    code, output = world.run(*IDENTITY)
    assert code == 1
    assert "11155111:pha" in output
    assert world.settings["chains"] == [chain]
    assert not world.env.exists()


def test_an_env_file_of_another_mode_service_or_a_secret_key_is_refused(
    world: World, tmp_path: Path, world_of: Any
) -> None:
    assert world.run(*IDENTITY)[0] == 0
    before = world.files()
    code, _ = world.run(*IDENTITY, "--api-base", "https://other.test")
    assert (code, world.requests) == (1, [])
    live = world_of(world.directory, True)
    assert (live.run(*IDENTITY)[0], live.requests) == (1, [])
    assert live.files() == before

    other = make(tmp_path / "other", world_of)
    other.env.write_text(f"PHALA_PAY_API_KEY={other.operator_key}\n")
    assert (other.run(*IDENTITY)[0], other.requests) == (1, [])


@pytest.mark.parametrize("name", [".env", ".phala-pay", ".phala-pay/test.admin-key"])
def test_a_symlink_is_refused_before_any_request(world: World, tmp_path: Path, name: str) -> None:
    target = tmp_path / "elsewhere"
    target.mkdir()
    link = world.directory / name
    link.parent.mkdir(exist_ok=True)
    link.symlink_to(target / "file" if name != ".phala-pay" else target)
    assert (world.run(*IDENTITY)[0], world.requests) == (1, [])
    assert list(target.iterdir()) == []


def test_a_secret_key_given_as_an_argument_is_not_repeated(world: World) -> None:
    for argv in ((world.operator_key,), ("--signature", f"1:{world.operator_key}")):
        with pytest.raises(SystemExit) as stopped:
            world.run(*argv)
        assert stopped.value.code == 1


def test_another_secret_key_is_listed_for_review_and_kept(world: World) -> None:
    other = world.issue("theirs\x1b[2J", None)
    world.secrets[other]["id"] += "\x1b[2J"
    code, output = world.run(*IDENTITY)
    assert code == 0
    assert "Review: another key works that you may not need, key_" in output
    assert "\x1b" not in output
    assert world.secrets[other]["status"] == "active"


def test_the_forwarder_constants_are_the_deployed_pair() -> None:
    vectors = json.loads((REPOSITORY / "deploy/contracts/local-test-vectors.json").read_text())
    assert vectors["factory"] == FORWARDER_FACTORY
    assert vectors["implementation"] == FORWARDER_IMPLEMENTATION
