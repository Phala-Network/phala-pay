"""Pays a quote on the kept local sandbox's chain (`run-local.sh pay`) and delivers the
`deposit.credited` that follows to the app, as `phala-pay listen` does."""

from __future__ import annotations

import argparse
import sys
import time
from pathlib import Path

import httpx
from phala_pay._local_webhooks import _accepted, _deliver, _report, open_test_client
from reference_product.config import ProductConfig
from reference_product.driver import Payer

TIMEOUT_S = 90


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", required=True)
    parser.add_argument("--env-file", required=True, type=Path)
    parser.add_argument("--forward-to", required=True, metavar="URL")
    parser.add_argument("quote", metavar="qt_…")
    args = parser.parse_args()
    config = ProductConfig.load(args.config)
    pay, key = open_test_client(args.env_file)
    with pay, httpx.Client(timeout=20, follow_redirects=False) as http:
        quote = pay.quotes.retrieve(args.quote)
        if quote.status != "open":
            print(f"{quote.id} is {quote.status}: create another quote", file=sys.stderr)
            return 1
        token = quote.payment_uri.removeprefix("ethereum:").partition("@")[0]
        payer = Payer(config, config.chain())
        tx_hash = payer.mint_and_transfer(token, quote.address, int(quote.amount_atomic))
        pay.quotes.submit_transaction(quote.id, transaction_hash=tx_hash)
        print(f"paid {quote.id} in {tx_hash}; waiting for its credit", flush=True)
        deadline = time.monotonic() + TIMEOUT_S
        while time.monotonic() < deadline:
            for event in pay.events.list(type="deposit.credited"):
                envelope = event.to_dict()
                if envelope["data"]["object"]["tx_hash"] == tx_hash:
                    del envelope["pending_webhooks"]  # not part of a delivery
                    status = _deliver(http, args.forward_to, key, envelope)
                    _report(envelope, status)
                    return 0 if _accepted(status) else 1
            time.sleep(1)
    print(f"no credit within {TIMEOUT_S} seconds", file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
