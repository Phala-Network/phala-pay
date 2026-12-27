"""A payment's timeline on the demo (reference_product.demo)."""

from __future__ import annotations

from typing import Any

# Views ------------------------------------------------------------------------------------------


def _steps(
    quote: dict[str, Any] | None,
    *,
    deposit: dict[str, Any] | None,
    payment: dict[str, Any] | None,
    events: list[dict[str, Any]],
    ledger: dict[str, Any] | None,
    sent: dict[str, Any] | None,
    sweep: dict[str, Any] | None,
    now: float,
) -> list[dict[str, Any]]:
    """The payment's timeline; every value and time comes from the service, the chain, or this
    product's ledger. `at` is Unix seconds, or `None` where no source reports a time."""
    status = None if deposit is None else deposit["status"]
    credited = (
        deposit is not None
        and status in ("credited", "reversed")
        and isinstance(deposit.get("valued_at"), int)
    )
    delivered = next((e for e in events if e["type"] == "deposit.credited"), None)
    reversal = next((e for e in events if e["type"] == "deposit.reversed"), None)
    expired = quote is not None and (
        quote["status"] in ("expired", "canceled")
        or (quote["status"] == "open" and now >= quote["expires_at"])
    )
    steps: list[dict[str, Any]] = []

    def step(key: str, state: str, at: float | None, details: list[dict[str, Any]]) -> None:
        steps.append({"key": key, "state": state, "at": at, "details": details})

    if quote is not None:
        step(
            "quote_created",
            "complete",
            quote["created"],
            [
                {"label": "Quote", "value": quote["id"], "kind": "id"},
                {
                    "label": "Locked price",
                    "value": quote["exchange_rate"],
                    "kind": "rate",
                    "unit": quote["asset"].upper(),
                },
                {"label": "Exact amount", "value": quote["amount_atomic"], "kind": "atomic"},
                {
                    "label": "Address (recomputed by the SDK)",
                    "value": quote["address"],
                    "kind": "address",
                },
                {"label": "Expires", "value": quote["expires_at"], "kind": "time"},
                {"label": "Metadata", "value": _metadata(quote.get("metadata")), "kind": "json"},
            ],
        )

    # Sent: the transaction's block on chain.
    if sent is not None:
        step(
            "sent",
            "complete",
            sent["at"],
            [
                {"label": "Transaction", "value": sent["tx_hash"], "kind": "tx"},
                {"label": "Block", "value": sent["block_number"], "kind": "text"},
            ],
        )
    else:
        step("sent", "failed" if expired else "current", None, [])

    # Received: the service saw the transfer (a `seen` payment), then recorded it.
    if deposit is not None:
        step(
            "received",
            "complete",
            deposit["created"],
            [
                {"label": "Deposit", "value": deposit["id"], "kind": "id"},
                {"label": "From", "value": deposit["from_address"], "kind": "address"},
                {"label": "Amount", "value": deposit["amount_atomic"], "kind": "atomic"},
            ],
        )
    elif payment is not None:
        details: list[dict[str, Any]] = [
            {"label": "Amount", "value": payment["amount_atomic"], "kind": "atomic"},
        ]
        if isinstance(payment.get("confirmations"), int):
            details.append(
                {"label": "Confirmations", "value": payment["confirmations"], "kind": "text"}
            )
        if isinstance(payment.get("matches_quote"), bool):
            details.append(
                {
                    "label": "Matches the quote",
                    "value": "yes" if payment["matches_quote"] else "no",
                    "kind": "text",
                }
            )
        step("received", "complete", None, details)
    else:
        step("received", "upcoming", None, [])

    # Credited: valued and screened at the route's confirmation.
    if status == "rejected" and deposit is not None:
        reason = deposit.get("rejection_reason") or ""
        step("credited", "failed", None, [{"label": "Reason", "value": reason, "kind": "text"}])
    elif credited and deposit is not None:
        step(
            "credited",
            "complete",
            deposit["valued_at"],
            [
                {"label": "Credit", "value": deposit.get("amount"), "kind": "usd"},
                {
                    "label": "Priced at",
                    "value": "the quote's locked price"
                    if deposit.get("price_source") == "quote"
                    else "spot (market rate on arrival)",
                    "kind": "text",
                },
                {
                    "label": "Rate",
                    "value": deposit.get("exchange_rate"),
                    "kind": "rate",
                    "unit": (deposit.get("asset") or "").upper(),
                },
            ],
        )
    else:
        step("credited", "current" if payment or deposit else "upcoming", None, [])

    # The signed webhook, as this product's handler received and applied it.
    if delivered is not None:
        obj = delivered["data"].get("object") or {}
        details = [
            {"label": "Event", "value": delivered["id"], "kind": "id"},
            {
                "label": "Signature",
                "value": "verified (Standard Webhooks v1a, pinned key)",
                "kind": "text",
            },
            {
                "label": "data.object.metadata",
                "value": _metadata(obj.get("metadata")),
                "kind": "json",
            },
        ]
        if ledger is not None and ledger["credit"] is not None:
            details += [
                {"label": "Ledger order", "value": ledger["status"], "kind": "text"},
                {"label": "Order key", "value": ledger["order_key"], "kind": "id"},
                {"label": "Credit", "value": ledger["credit"], "kind": "usd_delta"},
            ]
            if ledger["bonus"]:
                details.append(
                    {
                        "label": "Bonus (this product's)",
                        "value": ledger["bonus"],
                        "kind": "usd_delta",
                    }
                )
        step("webhook_received", "complete", delivered["received_at"], details)
    else:
        step("webhook_received", "current" if credited else "upcoming", None, [])

    # Final: the deposit's block is final on both providers; it can no longer be reversed.
    if deposit is not None and deposit["final"]:
        step(
            "final",
            "complete",
            deposit.get("final_at"),
            [{"label": "Block", "value": deposit["block_number"], "kind": "text"}],
        )
    elif status != "reversed":
        step("final", "current" if deposit is not None else "upcoming", None, [])

    if status == "reversed" and deposit is not None:
        step(
            "reversed",
            "failed",
            None if reversal is None else reversal["received_at"],
            [
                {"label": "Taken back", "value": deposit["amount_reversed"], "kind": "usd"},
                {
                    "label": "Event",
                    "value": "deposit.reversed" if reversal else "not received",
                    "kind": "text",
                },
            ],
        )

    # Swept: the merchant's own flush, indexed by the service once finalized.
    if deposit is not None and deposit["swept"]:
        details = []
        if sweep is not None:
            details = [
                {"label": "Flush transaction", "value": sweep["tx_hash"], "kind": "tx"},
                {"label": "Treasury", "value": sweep["treasury"], "kind": "address"},
                {"label": "Moved", "value": sweep["amount_atomic"], "kind": "atomic"},
            ]
        step("swept", "complete", None if sweep is None else sweep["created"], details)
    elif status != "reversed":
        waiting = deposit is not None and deposit["final"]
        step("swept", "current" if waiting else "upcoming", None, [])
    return steps


def _metadata(metadata: Any) -> dict[str, Any]:
    """Metadata as a JSON object for the page to show, its keys sorted; `{}` when there is none."""
    if not isinstance(metadata, dict):
        return {}
    return dict(sorted(metadata.items()))
