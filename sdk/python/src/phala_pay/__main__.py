"""The `phala-pay` command. `phala-pay COMMAND --help` documents each command."""

from __future__ import annotations

import argparse
import json
import os
import secrets
import sys
from pathlib import Path

import httpx

from ._local_webhooks import TRIGGERS, listen, open_test_client, trigger
from ._secrets import printable
from .errors import PhalaPayError
from .signing import RequestSigner
from .webhooks import WEBHOOK_PUBLIC_KEY_PREFIX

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


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="phala-pay")
    commands = parser.add_subparsers(dest="command", required=True)

    def command(name: str, summary: str, description: str) -> argparse.ArgumentParser:
        return commands.add_parser(
            name,
            help=summary,
            description=description,
            formatter_class=argparse.RawDescriptionHelpFormatter,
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
        local.add_argument("--env-file", type=Path, default=Path(".env"), help="default .env")

    keygen = command(
        "keygen",
        "create an ed25519 signing key",
        "Writes a new ed25519 seed to a file only you can read, for an operator's admin key, and\n"
        "prints its key id and public key. The seed never leaves its machine.",
    )
    keygen.add_argument("--keyid", required=True, help="key identifier, for example acme/v1")
    keygen.add_argument("--seed-out", required=True, type=Path, help="new file for the seed")
    return parser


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
