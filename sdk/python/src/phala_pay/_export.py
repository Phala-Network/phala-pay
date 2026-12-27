"""`PhalaPay.export_account`: the account's data as JSON files (design §13).

The list endpoints are the export (GDPR Art. 20, a "structured, commonly used and machine-readable
format"): this pages through each and writes one file per resource. `forwarders.json` carries
every forwarder's `(factory, salt, treasury)`, so funds stay recomputable and sweepable with
`flush_transaction` even without Phala Pay.
"""

from __future__ import annotations

import json
from collections.abc import Callable, Iterable
from pathlib import Path
from typing import TYPE_CHECKING

from ._transport import Model

if TYPE_CHECKING:
    from ._client import PhalaPay


def export_account(pay: PhalaPay, directory: str | Path) -> dict[str, int]:
    """Writes the key's account and mode to `directory` (created if needed), one JSON file per
    resource, and returns how many objects each holds. Secrets are never included: API keys are
    listed without them, and no webhook signing key leaves the service."""
    target = Path(directory)
    target.mkdir(parents=True, exist_ok=True)
    resources: dict[str, Callable[[], Iterable[Model]]] = {
        "account": lambda: [pay.account.retrieve()],
        "payment_settings": lambda: [pay.payment_settings.retrieve()],
        "config": lambda: [pay.config.retrieve()],
        "balance": lambda: [pay.balance.retrieve()],
        "quotes": pay.quotes.list,
        "deposits": pay.deposits.list,
        "refunds": pay.refunds.list,
        "deposit_addresses": pay.deposit_addresses.list,
        "forwarders": pay.forwarders.list,
        "sweeps": pay.sweeps.list,
        "treasuries": pay.treasuries.list,
        "webhook_endpoints": pay.webhook_endpoints.list,
        "api_keys": pay.api_keys.list,
        "events": pay.events.list,
    }
    counts = {}
    for name, fetch in resources.items():
        objects = [item.to_dict() for item in fetch()]
        (target / f"{name}.json").write_text(
            json.dumps(objects, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
        )
        counts[name] = len(objects)
    return counts
