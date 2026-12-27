"""The demo API's views (reference_product.demo) of the service's objects and of this product's
ledger."""

from __future__ import annotations

from typing import Any

from topup_client.models import AttestationResponse, DepositAddress

from .ledger import ORDER_FLOW_CODE, DepositView, ProductLedger

# A refund's `failure_reason`, explained to the visitor.
REFUND_FAILURES = {
    "sender_mismatch": "The transfer was not sent from the treasury the deposit's address pays.",
    "destination_mismatch": "The transfer did not pay the refund's destination address.",
    "amount_mismatch": "The transfer's amount is not the refund's amount.",
    "transfer_not_found": "The transaction has no transfer of the deposit's token.",
    "transaction_failed": "The transaction reverted.",
    "transfer_already_used": "Another refund already used that transfer.",
    "transaction_dropped": "The transaction left the chain and its sender's nonce was reused.",
    "transaction_not_found": "No provider returned the transaction within 24 hours.",
}


def _quote_view(quote: dict[str, Any]) -> dict[str, Any]:
    return {
        key: quote.get(key)
        for key in (
            "id",
            "status",
            "amount",
            "asset",
            "chain_id",
            "amount_atomic",
            "exchange_rate",
            "address",
            "expires_at",
            "created",
            "metadata",
        )
    }


def _deposit_address_view(address: DepositAddress) -> dict[str, Any]:
    body = address.to_dict()
    return {
        "id": address.id,
        "client_reference_id": address.client_reference_id,
        "address": body.get("address"),
        "version": address.version,
        "status": address.status,
        "metadata": body.get("metadata", {}),
        "networks": body["networks"],
        "payments": body["payments"],
        "created": address.created,
    }


def _refund_view(refund: dict[str, Any], deposit: dict[str, Any] | None = None) -> dict[str, Any]:
    """The refund, with the exact transfer that pays it while it awaits one."""
    view = dict(refund)
    reason = refund.get("failure_reason")
    view["failure_explanation"] = None if reason is None else REFUND_FAILURES.get(reason, reason)
    token = None
    if deposit is not None:
        token = deposit["asset_contract"]
    elif isinstance(refund.get("deposit"), dict):
        token = refund["deposit"]["asset_contract"]
    view["transfer"] = None
    if refund["status"] == "pending" and refund.get("transaction_hash") is None and token:
        destination = refund["destination_address"]
        amount = int(refund["amount_atomic"])
        view["transfer"] = {
            "from": refund["treasury"],
            "token": token,
            "to": destination,
            "amount_atomic": refund["amount_atomic"],
            # ERC-20 transfer(to, amount), sent from the treasury to the token contract.
            "data": "0xa9059cbb"
            + destination.lower().removeprefix("0x").rjust(64, "0")
            + format(amount, "x").rjust(64, "0"),
        }
    return view


def _ledger(db: Any, deposit_id: str) -> dict[str, Any]:
    """The ledger's order for a deposit (its order key is the deposit id), its credit, and what it
    nets to after refunds and reversals."""
    row = db.execute(
        "SELECT o.id, o.provider_order_id, o.status, o.reason, c.id, c.amount_minor "
        "FROM orders o LEFT JOIN credit_transactions c ON c.order_id = o.id "
        "WHERE o.order_flow_code = ? AND o.provider_order_id = ?",
        (ORDER_FLOW_CODE, deposit_id),
    ).fetchone()
    snapshot = db.execute(
        "SELECT status, amount_refunded_minor, amount_reversed_minor FROM deposit_snapshots "
        "WHERE provider_order_id = ?",
        (deposit_id,),
    ).fetchone()
    view: dict[str, Any] = {
        "order_key": deposit_id,
        "status": None,
        "reason": None,
        "credit_transaction": None,
        "credit": None,
        "net": None,
        "bonus": None,
        "adjustments": [],
        "snapshot": None
        if snapshot is None
        else dict(zip(("status", "amount_refunded", "amount_reversed"), snapshot, strict=True)),
    }
    if row is None:
        return view
    order_id = row[0]
    view.update(status=row[2], reason=row[3], credit_transaction=row[4], credit=row[5])
    if row[5] is not None:
        view["net"] = ProductLedger.order_amounts(db, order_id)[1]
        view["bonus"] = ProductLedger.order_bonus(db, order_id)
    view["adjustments"] = [
        {"amount": amount, "reason": reason, "at": at}
        for amount, reason, at in db.execute(
            "SELECT amount_minor, reason, created_at FROM credit_adjustments WHERE order_id = ? "
            "ORDER BY created_at",
            (order_id,),
        ).fetchall()
    ]
    return view


def _ledger_view(deposit: dict[str, Any], ledger: dict[str, Any] | None) -> dict[str, Any]:
    """The snapshot rule on the service's deposit, beside what this product's ledger applied."""
    amount = deposit.get("amount") or 0
    rule = DepositView(
        deposit["status"], deposit["amount_refunded"], deposit["amount_reversed"]
    ).contribution(amount)
    return {
        "status": deposit["status"],
        "amount": deposit.get("amount"),
        "amount_refunded": deposit["amount_refunded"],
        "amount_reversed": deposit["amount_reversed"],
        "nets_to": rule,
        "product": ledger,
    }


def _ledger_lines(db: Any, account: str) -> list[dict[str, Any]]:
    """The workspace's balance, line by line, newest first: credits and their claw-backs, and
    the product's bonus lines (`kind` `bonus`: the grant, `PHA bonus +10%`, and its claw-backs,
    named by the event that took them back)."""
    rows = db.execute(
        "SELECT o.provider_order_id, c.amount_minor, 'deposit.credited', c.created_at, 'credit' "
        "FROM credit_transactions c JOIN orders o ON o.id = c.order_id WHERE c.team_id = ? "
        "UNION ALL SELECT o.provider_order_id, a.amount_minor, a.reason, a.created_at, 'credit' "
        "FROM credit_adjustments a JOIN orders o ON o.id = a.order_id WHERE a.team_id = ? "
        "UNION ALL SELECT o.provider_order_id, b.amount_minor, b.reason, b.created_at, 'bonus' "
        "FROM bonus_credits b JOIN orders o ON o.id = b.order_id WHERE b.team_id = ? "
        "ORDER BY 4 DESC, 5 DESC LIMIT 50",
        (account, account, account),
    ).fetchall()
    return [
        {"deposit": key, "amount": amount, "reason": reason, "at": at, "kind": kind}
        for key, amount, reason, at, kind in rows
    ]


def _attestation_view(evidence: AttestationResponse) -> dict[str, Any]:
    return {
        # TopupClient.attestation raises unless report_data binds the fresh nonce, the account,
        # the mode, and the account's webhook keys.
        "binding_verified": True,
        "account": evidence.account,
        "livemode": evidence.livemode,
        "webhook_public_key": evidence.webhook_keys[0].public_key,
        "report_data": evidence.report_data,
        "quote_bytes": len(evidence.tdx_quote) // 2,
    }
