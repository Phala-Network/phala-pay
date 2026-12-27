"""`phala-pay setup`: from the operator's first key to an env file both SDKs load.

The service holds the state, so each step reads it and writes only a difference: the same command
finishes a run that stopped anywhere. Nothing secret is printed or taken as an argument."""

from __future__ import annotations

import argparse
import getpass
import json
import os
import re
import secrets
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable, Sequence
from datetime import datetime
from pathlib import Path
from typing import Any

from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

from ._client import PhalaPay
from ._generated.models import ApiKeyObject, AttestationResponse
from ._local_webhooks import (
    SEED_FILE,
    STATE_DIRECTORY,
    local_public_key,
    read_env,
)
from ._origin import normalize_origin
from ._pins import LOCAL_KEY_VERSION, AddressPins, Pins, encode_pins, key_livemode, parse_pins
from ._secrets import printable
from ._transport import Transport
from .addresses import FORWARDER_FACTORY, FORWARDER_IMPLEMENTATION, same_address
from .attestation import verify_attestation_binding
from .errors import ApiError, AttestationError, ConfigurationError

VERIFIER = Path(__file__).with_name("dstack-verifier.sh")
VERIFIER_TOOLS = ("docker", "jq", "curl", "tar", "sha256sum")
SAFE_GUIDE = (
    "https://github.com/Phala-Network/phala-pay/blob/main/docs/integration.md#safe-treasuries"
)
REPLACES = "phala-pay setup, replaces "  # and the key's id: the name of an admin key made here
RUNTIME_NAME = "phala-pay setup, server"
RUNTIME_PERMISSIONS = [
    "quotes.write",
    "deposit_addresses.write",
    "deposits.read",
    "events.read",
    "refunds.read",
    "account.read",
]
DEPOSIT_EVENTS = ["deposit.credited", "deposit.refunded", "deposit.reversed", "deposit.rejected"]


def setup(args: argparse.Namespace) -> int:
    """Returns 0 when the env file is ready, and 2 when a person must act first."""
    treasuries = dict(args.treasury)
    accepted = {(chain, asset) for chain, asset in args.accept}
    if len(treasuries) != len(args.treasury) or {chain for chain, _ in accepted} - set(treasuries):
        raise ConfigurationError("give one --treasury for each chain of --accept")
    state = args.env_file.parent / STATE_DIRECTORY
    key, admin_file, saved = _admin_key(args.admin_key_file, state)
    livemode = key_livemode(key)
    origin = normalize_origin(args.api_base, test=not livemode)
    old = _old_pins(args.env_file, livemode, origin)
    for path in (state, admin_file, args.env_file):
        _refuse_symlink(path)
        if path.parent != state and not path.parent.is_dir():
            raise ConfigurationError(f"{path.parent} is not a directory")
    missing = _missing_for_verification(args)
    if livemode and args.allow_unverified_test_keys:
        raise ConfigurationError("--allow-unverified-test-keys does not work with a live key")
    if missing and not args.allow_unverified_test_keys:
        raise ConfigurationError(f"cannot verify the service without {', '.join(missing)}")

    attested = _attest(origin, key, livemode)
    if not missing:
        print("Verifying the service's hardware attestation; this downloads its OS measurements.")
        _verify(attested, args.app_id, args.compose_hash)
    webhook_keys = tuple((entry.version, entry.public_key) for entry in attested.webhook_keys)
    _check_repin(old, attested.account, webhook_keys, verified=not missing)
    pins = AddressPins(
        origin,
        attested.account,
        livemode,
        FORWARDER_FACTORY,
        FORWARDER_IMPLEMENTATION,
        treasuries,
    )

    _create_state_directory(state)
    if not saved:
        with PhalaPay(key, pins=pins) as pay:
            replaced = _own_key(pay.api_keys.list(), key)
            key = _new_key(pay, REPLACES + replaced.id)
        write_private(admin_file, key + "\n")
    with PhalaPay(key, pins=pins) as pay:
        _revoke_replaced(pay, key)
        _accept(pay, accepted)
        if args.webhook_url:
            _register(pay, args.webhook_url)
        signatures = dict(args.signature)
        proven = [
            _prove(pay, chain, address, signatures.get(chain), state)
            for chain, address in treasuries.items()
        ]
        if not all(proven):
            print("Not ready yet: run the same command again after that.")
            return 2
        if not livemode:
            # A key only this machine holds, for `listen` and `trigger`: never in live pins.
            local = _local_key(state / SEED_FILE)
            webhook_keys = (*webhook_keys, (LOCAL_KEY_VERSION, local_public_key(local)))
        full = Pins(**vars(pins), webhook_keys=webhook_keys)
        runtime = _write_env(args.env_file, pay, full, staging=state)
        others = _to_review(pay, key, runtime)
    _summarize(args, attested, admin_file, others, unverified=missing)
    return 0


# The key -----------------------------------------------------------------------------------------


def _admin_key(chosen: Path | None, state: Path) -> tuple[str, Path, bool]:
    """The secret key to work with, its file, and whether the file already holds it."""
    paths = [chosen] if chosen else [state / "test.admin-key", state / "live.admin-key"]
    saved = [path for path in paths if path.exists()]
    typed = ""
    if not (chosen and saved):
        hint = f", or Enter to use {' or '.join(map(str, saved))}" if saved else ""
        prompt = f"Secret API key from your operator (hidden){hint}: "
        typed = (getpass.getpass(prompt) if sys.stdin.isatty() else sys.stdin.readline()).strip()
    if typed:
        path = chosen or paths[key_livemode(typed)]
        key = path.read_text("ascii").strip() if path in saved else typed
    elif len(saved) == 1:
        path = saved[0]
        key = path.read_text("ascii").strip()
    else:
        raise ConfigurationError(
            "both modes are set up: pass --admin-key-file" if saved else "no key given"
        )
    if not key.startswith("ppay_sk_"):
        raise ConfigurationError("setup needs a secret key, ppay_sk_…")
    if path in saved:
        print(f"Using the key in {path}.")
    return key, path, path in saved


def _own_key(keys: list[ApiKeyObject], key: str) -> ApiKeyObject:
    redacted = f"{key[: len('ppay_sk_test_')]}…{key[-4:]}"
    own = [entry for entry in keys if entry.redacted == redacted and _works(entry)]
    if len(own) != 1:
        raise ConfigurationError("the service does not list the given key exactly once")
    return own[0]


def _works(key: ApiKeyObject) -> bool:
    return key.status in ("active", "expiring")


def _named(key: ApiKeyObject) -> str:
    return printable(f"{key.id} ({key.redacted}, {key.name!r})")


def _new_key(pay: PhalaPay, name: str, permissions: list[str] | None = None) -> str:
    created = pay.api_keys.create(name=name, permissions=permissions)
    if not isinstance(created.secret, str):  # a replay after a lost response omits it
        raise ConfigurationError(f"the secret of {created.id} was lost in transit: run setup again")
    return str(created.secret)


def _revoke_replaced(pay: PhalaPay, key: str) -> None:
    """Revokes the key the admin key's name says it replaces."""
    keys = pay.api_keys.list()
    own = _own_key(keys, key)
    for entry in keys:
        if own.name == REPLACES + entry.id and _works(entry):
            pay.api_keys.revoke(entry.id)
            print(f"Replaced and revoked {_named(entry)}.")


def _to_review(pay: PhalaPay, *used: str) -> list[ApiKeyObject]:
    """Every other working key that is secret or, as a run that stopped leaves one, made here."""
    keys = pay.api_keys.list()
    known = [_own_key(keys, key) for key in used]
    return [
        entry
        for entry in keys
        if _works(entry)
        and entry not in known
        and (entry.type_ == "secret" or entry.name == RUNTIME_NAME)
    ]


# The service's identity --------------------------------------------------------------------------


def _run(*command: str, stdin: str = "") -> subprocess.CompletedProcess[str]:
    return subprocess.run(command, input=stdin, capture_output=True, text=True, check=False)  # noqa: S603


def _missing_for_verification(args: argparse.Namespace) -> list[str]:
    missing = [tool for tool in VERIFIER_TOOLS if shutil.which(tool) is None]
    if "docker" not in missing and _run("docker", "info").returncode:
        missing.append("a running Docker")
    identity = {"--app-id": args.app_id, "--compose-hash": args.compose_hash}
    return missing + [flag for flag, value in identity.items() if not value]


def _attest(origin: str, key: str, livemode: bool) -> AttestationResponse:
    """The account's evidence, bound to a fresh nonce. It names the account, so it needs no pins."""
    nonce = secrets.token_bytes(32)
    transport = Transport(origin, key, verify=lambda _: None)
    try:
        response = transport.request(
            "GET", "/v1/attestation", AttestationResponse, options={}, query={"nonce": nonce.hex()}
        )
    finally:
        transport.close()
    verify_attestation_binding(response, nonce, expected_livemode=livemode)
    return response


def _verify(attested: AttestationResponse, app_id: str, compose_hash: str) -> None:
    """Requires a genuine, up-to-date quote of the given code that carries `attested`'s keys. Never
    shows what it found instead: repeating the service's own answer would prove nothing."""
    result = _dstack_verifier(attested.tdx_quote)
    os_hash = re.search(r"^os_hash=([0-9a-f]{64})$", VERIFIER.read_text("utf-8"), re.MULTILINE)
    try:
        details, app = result["details"], result["details"]["app_info"]
        checks = {
            "quote": result["is_valid"] is True,
            "TCB status": details["tcb_status"] == "UpToDate",
            "app id": app["app_id"] == app_id,
            "compose hash": app["compose_hash"] == compose_hash,
            "OS image": os_hash is not None and app["os_image_hash"] == os_hash[1],
            "report data": details["report_data"] == attested.report_data + "0" * 64,
        }
    except (KeyError, TypeError):
        raise AttestationError("the dstack verifier gave no usable result") from None
    failed = [name for name, passed in checks.items() if not passed]
    if failed:
        raise AttestationError(f"the service is not the expected one: wrong {', '.join(failed)}")


def _dstack_verifier(attestation: str) -> Any:
    request = json.dumps({"quote": None, "attestation": attestation})
    run = _run("sh", str(VERIFIER), stdin=request)
    if run.returncode:
        raise AttestationError(f"the dstack verifier failed: {run.stderr.strip()[-300:]}")
    try:
        return json.loads(run.stdout)
    except ValueError:
        raise AttestationError("the dstack verifier gave no usable result") from None


def _old_pins(env_file: Path, livemode: bool, origin: str) -> Pins | None:
    """The env file's pins. Refuses before any request a file of the other mode or another service,
    whose keys would be sent to a service that did not issue them, and one with a secret key."""
    values = read_env(env_file)
    pins = _parsed(parse_pins, values.get("PHALA_PAY_PINS", ""))
    key = values.get("PHALA_PAY_API_KEY", "")
    if _parsed(key_livemode, key) not in (None, livemode) or (
        pins and (pins.livemode, pins.api_base) != (livemode, origin)
    ):
        raise ConfigurationError(
            f"{env_file} is for the other mode or another service: give --env-file in another "
            "directory"
        )
    if key.startswith("ppay_sk_"):
        raise ConfigurationError(f"{env_file} holds a secret key: move it offline first")
    return pins


def _parsed[T](parse: Callable[[str], T], value: str) -> T | None:
    try:
        return parse(value)
    except ValueError:
        return None


def _check_repin(
    old: Pins | None, account: str, webhook_keys: tuple[tuple[int, str], ...], *, verified: bool
) -> None:
    if old and old.account != account:
        raise ConfigurationError("the env file is set up for another account")
    pinned = {pair for pair in old.webhook_keys if pair[0] != LOCAL_KEY_VERSION} if old else None
    if not verified and pinned not in (None, set(webhook_keys)):
        raise ConfigurationError("the webhook keys changed: only a verified run may pin new ones")


# What the account accepts and where it is paid ---------------------------------------------------


def _accept(pay: PhalaPay, accepted: set[tuple[int, str]]) -> None:
    settings = pay.payment_settings.retrieve()
    if settings.status == "unconfigured":
        chains = [
            {
                "chain_id": chain,
                "assets": [{"asset": asset} for c, asset in sorted(accepted) if c == chain],
            }
            for chain in sorted({chain for chain, _ in accepted})
        ]
        pay.payment_settings.update(chains=chains)
        return
    current = {(chain.chain_id, item.asset) for chain in settings.chains for item in chain.assets}
    if settings.status != "configured" or current != accepted:
        listed = ", ".join(f"{chain}:{asset}" for chain, asset in sorted(current)) or "nothing"
        raise ConfigurationError(
            f"payment settings are {settings.status} and accept {listed}, which --accept does not "
            "match: setup never changes them, POST /v1/payment_settings does"
        )


def _register(pay: PhalaPay, url: str) -> None:
    if all(endpoint.url != url for endpoint in pay.webhook_endpoints.list()):
        pay.webhook_endpoints.create(url=url, enabled_events=DEPOSIT_EVENTS)


def _prove(pay: PhalaPay, chain: int, address: str, signature: str | None, state: Path) -> bool:
    """Whether `address` is the chain's active treasury, once its owner signed the challenge."""
    mode = "live" if pay.livemode else "test"
    challenge = state / f"{mode}.treasury-{chain}-{address.lower()}.txt"
    listed = pay.treasuries.list(chain_id=chain)
    # A pending change replaces the active treasury on its own, which would make the pins stale.
    pending = next((entry for entry in listed if entry.status == "pending"), None)
    active = any(e.status == "active" and same_address(e.address, address) for e in listed)
    if not pending and not active:
        message = challenge.read_text("utf-8") if challenge.exists() else ""
        if _expiry(message) < time.time() + 30:
            message = pay.treasuries.challenge(chain_id=chain, address=address).message
            write_private(challenge, message)
            signature = None  # made for an earlier challenge
        if not signature:
            signature = _ask_signature(chain, address, challenge, message)
        if not signature:
            return False
        created = pay.treasuries.create(chain_id=chain, message=message, signature=signature)
        pending = created if created.status == "pending" else None
    challenge.unlink(missing_ok=True)
    if pending:
        when = time.strftime("%Y-%m-%d %H:%M", time.localtime(pending.effective_at))
        print(printable(f"Treasury {pending.address} on chain {chain} applies at {when}."))
        return False
    return True


def _expiry(message: str) -> float:
    found = re.search(r"^Expiration Time: (\S+)$", message, re.MULTILINE)
    return datetime.fromisoformat(found[1]).timestamp() if found else 0


def _ask_signature(chain: int, address: str, challenge: Path, message: str) -> str:
    until = time.strftime("%Y-%m-%d %H:%M", time.localtime(_expiry(message)))
    file = shlex.quote(str(challenge))
    print(
        f"\nProve that {address} on chain {chain} is yours. Read and sign {challenge} by {until}:\n"
        f'  a wallet:  cast wallet sign --interactive "$(cat {file})"\n'
        "             (or --ledger, or personal_sign of the exact text in any wallet)\n"
        f"  a Safe:    its owners sign it as a Safe message: {SAFE_GUIDE}\n"
        f"Then give --signature {chain}:0x… to the same command."
    )
    if not sys.stdin.isatty():
        return ""
    return input("Or paste the signature here (Enter to stop and sign later): ").strip()


# Files -------------------------------------------------------------------------------------------


def write_private(path: Path, text: str, *, staging: Path | None = None) -> None:
    """Replaces `path` at once with a file only you can read, never through a symlink. The new file
    is prepared in `staging`, on the same volume, else beside `path`."""
    _refuse_symlink(path)
    descriptor, temporary = tempfile.mkstemp(dir=staging or path.parent, prefix=".new-")  # 0600
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    except BaseException:
        Path(temporary).unlink(missing_ok=True)
        raise


def _refuse_symlink(path: Path) -> None:
    if path.is_symlink():
        raise ConfigurationError(f"{path} is a symlink: refusing to write there")


def _create_state_directory(state: Path) -> None:
    state.mkdir(mode=0o700, exist_ok=True)
    state.chmod(0o700)
    if not (state / ".gitignore").exists():
        write_private(state / ".gitignore", "*\n")


def _local_key(path: Path) -> Ed25519PrivateKey:
    if not path.exists():
        write_private(path, secrets.token_hex(32) + "\n")
    try:
        return Ed25519PrivateKey.from_private_bytes(bytes.fromhex(path.read_text("ascii").strip()))
    except ValueError:
        raise ConfigurationError(f"{path} is not a seed: remove it and run setup again") from None


def _write_env(path: Path, admin: PhalaPay, pins: Pins, *, staging: Path) -> str:
    """Sets the two variables, keeping a runtime key that works and every other line; returns that
    key."""
    current = read_env(path)
    key = current.get("PHALA_PAY_API_KEY", "")
    if _parsed(key_livemode, key) is None or not _accepted(key, pins):
        key = _new_key(admin, RUNTIME_NAME, RUNTIME_PERMISSIONS)
    elif missing := _missing_permissions(_own_key(admin.api_keys.list(), key)):
        raise ConfigurationError(
            f"the key in {path} lacks {', '.join(missing)}: remove its line and run setup again, "
            "which creates one"
        )
    values = {"PHALA_PAY_API_KEY": key, "PHALA_PAY_PINS": encode_pins(pins)}
    if values.items() <= current.items():
        return key
    lines = []
    for line in path.read_text("utf-8").splitlines() if path.exists() else []:
        name = line.strip().removeprefix("export ").partition("=")[0].strip()
        if name not in ("PHALA_PAY_API_KEY", "PHALA_PAY_PINS"):
            lines.append(line)
        elif name in values:
            lines.append(f"{name}={values.pop(name)}")
    lines += [f"{name}={value}" for name, value in values.items()]
    write_private(path, "\n".join(lines) + "\n", staging=staging)
    return key


def _missing_permissions(key: ApiKeyObject) -> list[str]:
    held = set(key.permissions or [])
    held |= {code.removesuffix("write") + "read" for code in held if code.endswith(".write")}
    return [code for code in RUNTIME_PERMISSIONS if code not in held]


def _accepted(key: str, pins: Pins) -> bool:
    try:
        with PhalaPay(key, pins=pins) as pay:
            pay.account.retrieve()
    except ApiError as error:
        if error.status_code == 401:
            return False
        if error.status_code != 403:  # it works, but may not read the account
            raise
    return True


def _summarize(
    args: argparse.Namespace,
    attested: AttestationResponse,
    admin_file: Path,
    others: Sequence[ApiKeyObject],
    *,
    unverified: list[str],
) -> None:
    print(f"""
Ready: {args.env_file} holds a restricted key and your pins.
Account {attested.account}: compare it with your operator's message.
""")
    if unverified:
        print(f"""\
UNVERIFIED: checked without {", ".join(unverified)}. Nothing proves which code runs the service or
holds its webhook keys. For testing only.""")
    else:
        print("""\
Verified: genuine TDX hardware with an up-to-date TCB, the approved OS image, the app id and compose
hash you gave, and that this service holds the webhook keys pinned for this account and mode.
Your decision: that this app id and compose hash are code you trust.""")
    print(f"""\
Your decision: that each treasury is yours. The service accepted its signature.

Move {admin_file} offline: it controls keys, treasuries and settings.""")
    for entry in others:
        print(f"Review: another key works that you may not need, {_named(entry)}.")
    folder, name = str(args.env_file.parent), args.env_file.name
    if (
        shutil.which("git")
        and _run("git", "-C", folder, "check-ignore", "-q", name).returncode == 1
    ):
        print(f"Warning: git does not ignore {args.env_file}, which holds a key.")
    if not attested.livemode:
        print("\nNext: phala-pay listen --forward-to http://localhost:3000/webhooks/phala-pay")
