"""The `phala-pay` command. `phala-pay COMMAND --help` documents each command."""

from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import sys
from collections.abc import Callable
from pathlib import Path
from typing import NoReturn

import httpx

from ._local_webhooks import TRIGGERS, listen, open_test_client, trigger
from ._secrets import printable, redact
from ._setup import setup
from .errors import PhalaPayError
from .signing import RequestSigner
from .webhooks import WEBHOOK_PUBLIC_KEY_PREFIX

SETUP = """\
Takes you from the key your operator sent to an env file your server can use: it replaces that key,
verifies the service, proves your treasuries, sets what you accept, creates a restricted server key
and writes PHALA_PAY_API_KEY and PHALA_PAY_PINS to --env-file.

Paste the key at the hidden prompt, or pipe it to stdin. Its prefix selects test or live mode. No
secret is an argument or printed. Run the same command again whenever it stops: it reads what is
done from the service and continues, and a finished setup changes nothing.

It never asks for a wallet key. It writes the message to sign to .phala-pay/ beside --env-file and
takes the signature from a prompt or --signature. An EOA has 10 minutes to sign, a Safe 24 hours.

Files, readable by you only: .phala-pay/{test,live}.admin-key, your new secret key, to move offline;
in test mode .phala-pay/test.webhook-seed, the key of `listen` and `trigger`, which only test pins
hold. Whoever has the seed can forge test credits on any server using those pins.

Verification runs the pinned dstack verifier and needs Docker, jq, curl, tar and sha256sum, and the
--app-id and --compose-hash your operator gave you. Live mode always requires it. The service gets
your operator's key before it is verified, because the evidence is per account and needs it; setup
replaces and revokes that key right after the verification.

Exits 0 when ready, 2 when a person must act first (a signature, a pending treasury), else 1."""

LOCAL_WEBHOOKS = """\
Test mode only: a live key or live pins are refused before anything is sent. PHALA_PAY_API_KEY and
PHALA_PAY_PINS come from the environment, else from --env-file. Events are signed with the local
key that `phala-pay setup` wrote to .phala-pay/test.webhook-seed beside that file and added to the
test pins, so your server verifies them as it does the service's."""

LISTEN = f"""\
Forwards your account's test events to a server on this machine. Register no webhook endpoint and
open no tunnel: it reads GET /v1/events every 2 seconds (permission events.read).

A restart sends the last 2 minutes again, so process each event id once, as in production. A
forward your server does not answer with 2xx is retried 3 times, then only printed: this is a
development tool, not a delivery system.

{LOCAL_WEBHOOKS}"""

TRIGGER = f"""\
Sends your server one signed event of a deposit that would pay the quote, so you can test
crediting without coins. It reads the account and the quote (permissions account.read, and
quotes.read, which quotes.write implies) and writes nothing to the service.

deposit.credited credits the quote's amount, deposit.refunded takes half of it back, and
deposit.reversed all of it. All three describe one deposit, and the same command sends the same
event id, which must count once. A real deposit is refunded or reversed, never both: use another
quote for each.

The deposit does not exist in the service: GET /v1/deposits/{{id}} answers 404 for it, and really
paying the quote is a second deposit, which credits again.

{LOCAL_WEBHOOKS}

--check compares your server's answers to four requests, and does not prove that it is correct:
look at your ledger too. Exits 0 when your server accepts the event, or answers every request of
--check as expected, else 1."""


def main(argv: list[str] | None = None) -> int:
    args = _parser().parse_args(argv)
    try:
        if args.command == "keygen":
            return _keygen(args.keyid, args.seed_out)
        if args.command == "setup":
            return setup(args)
        pay, key = open_test_client(args.env_file)
        with pay, httpx.Client(timeout=20, follow_redirects=False) as http:
            if args.command == "trigger":
                passed = trigger(
                    pay, key, args.forward_to, args.type, args.quote, http=http, check=args.check
                )
                return 0 if passed else 1
            url = httpx.URL(args.forward_to)  # it may hold a password or a token
            url = url.copy_with(username=None, password=None, query=None, fragment=None)
            print(f"Forwarding test events of {pay.pins.account} to {printable(url)}", flush=True)
            listen(pay, key, args.forward_to, args.events, http=http)
    except (PhalaPayError, OSError) as error:
        print(f"phala-pay: {printable(error)}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130
    return 0


class _Parser(argparse.ArgumentParser):
    def error(self, message: str) -> NoReturn:
        self.print_usage(sys.stderr)
        self.exit(
            1, f"{self.prog}: {printable(redact(message))}\n"
        )  # 2 is `setup`'s "a person must act"


def _parser() -> argparse.ArgumentParser:
    parser = _Parser(prog="phala-pay")
    commands = parser.add_subparsers(dest="command", required=True)

    def command(name: str, summary: str, description: str) -> argparse.ArgumentParser:
        return commands.add_parser(
            name,
            help=summary,
            description=description,
            formatter_class=argparse.RawDescriptionHelpFormatter,
        )

    preparing = command("setup", "set up an account from your operator's key", SETUP)
    preparing.add_argument("--api-base", required=True, metavar="URL", help="the service's origin")
    preparing.add_argument(
        "--treasury",
        required=True,
        nargs="+",
        action="extend",
        type=_chain_pair(r"0x[0-9a-fA-F]{40}"),
        metavar="CHAIN:ADDRESS",
        help="your treasury on each chain you accept, such as 11155111:0x…",
    )
    preparing.add_argument(
        "--accept",
        required=True,
        nargs="+",
        action="extend",
        type=_chain_pair(r"[a-z0-9._-]+"),
        metavar="CHAIN:ASSET",
        help="every asset you accept, such as 11155111:usdc",
    )
    preparing.add_argument("--app-id", type=_hex(40), help="the service's, from your operator")
    preparing.add_argument("--compose-hash", type=_hex(64), help="the service's, likewise")
    preparing.add_argument(
        "--webhook-url", metavar="URL", help="also register this endpoint for deposit events"
    )
    preparing.add_argument(
        "--signature",
        nargs="+",
        action="extend",
        default=[],
        type=_chain_pair(r"0x[0-9a-fA-F]*"),
        metavar="CHAIN:HEX",
        help="the signature of a treasury's saved message; 0x after a Safe approved it on chain",
    )
    preparing.add_argument(
        "--admin-key-file",
        type=Path,
        metavar="FILE",
        help="default .phala-pay/{test,live}.admin-key; may be on another volume",
    )
    preparing.add_argument(
        "--allow-unverified-test-keys",
        action="store_true",
        help="test mode only: go on, with a warning, when verification cannot run",
    )
    listening = command("listen", "forward test events to a local server", LISTEN)
    listening.add_argument(
        "--events",
        metavar="TYPE,…",
        type=lambda value: value.split(","),
        help="only these types or groups, such as deposit.*; default all",
    )
    triggering = command("trigger", "send a test deposit event to a local server", TRIGGER)
    triggering.add_argument("type", choices=TRIGGERS, help="event type")
    triggering.add_argument("--quote", required=True, metavar="qt_…", help="a test quote")
    triggering.add_argument(
        "--check",
        action="store_true",
        help="also send it twice, signed by a foreign key, and as another account's event, and "
        "require 2xx, 2xx, 400, 400",
    )
    for local in (listening, triggering):
        local.add_argument(
            "--forward-to", required=True, type=_url, metavar="URL", help="your webhook URL"
        )
    for reading in (preparing, listening, triggering):
        reading.add_argument("--env-file", type=Path, default=Path(".env"), help="default .env")

    keygen = command(
        "keygen",
        "create an ed25519 signing key",
        "Writes a new ed25519 seed to a file only you can read, for an operator's admin key, and\n"
        "prints its key id and public key. The seed never leaves its machine.",
    )
    keygen.add_argument("--keyid", required=True, help="key identifier, for example acme/v1")
    keygen.add_argument("--seed-out", required=True, type=Path, help="new file for the seed")
    return parser


def _chain_pair(pattern: str) -> Callable[[str], tuple[int, str]]:
    def parse(value: str) -> tuple[int, str]:
        found = re.fullmatch(rf"([1-9][0-9]{{0,15}}):({pattern})", value)
        if not found:
            raise argparse.ArgumentTypeError(f"{value!r} does not have this form")
        return int(found[1]), found[2]

    return parse


def _hex(digits: int) -> Callable[[str], str]:
    def parse(value: str) -> str:
        found = re.fullmatch(rf"(?:0x)?([0-9a-f]{{{digits}}})", value.lower())
        if not found:
            raise argparse.ArgumentTypeError(f"must be {digits} hexadecimal digits")
        return found[1]

    return parse


def _url(value: str) -> str:
    try:
        url = httpx.URL(value)
    except httpx.InvalidURL:
        url = httpx.URL()
    if url.scheme not in ("http", "https") or not url.host:
        raise argparse.ArgumentTypeError("must be an http:// or https:// URL")
    return value


def _keygen(keyid: str, seed_out: Path) -> int:
    seed = secrets.token_bytes(32)
    try:
        descriptor = os.open(seed_out, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    except FileExistsError:
        print(f"refusing to overwrite {seed_out}", file=sys.stderr)
        return 1
    with os.fdopen(descriptor, "w", encoding="ascii") as handle:
        handle.write(seed.hex() + "\n")
    signer = RequestSigner.from_seed(keyid, seed)
    public_key = signer.public_key_base64()
    print(
        json.dumps(
            {
                "keyid": signer.keyid,
                "public_key": public_key,
                "webhook_public_key": WEBHOOK_PUBLIC_KEY_PREFIX + public_key,
            }
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
