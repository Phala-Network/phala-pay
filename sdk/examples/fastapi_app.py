"""A minimal product backend on FastAPI with Phala Pay: quotes for the checkout, and webhook
fulfillment.

- `POST /topups` `{"amount": 2500}` creates a quote for the signed-in team and returns its
  `client_secret` and the `expected_address` the SDK recomputed, which the browser passes to
  `<Checkout clientSecret apiBase expectedAddress />`. The order id rides along as the quote's
  `metadata`, and arrives in the `metadata` of the deposit that completes the quote; a payment
  credited at spot names no quote and does not carry it.
- `POST /webhooks/phala-pay` verifies each delivery with `pay.webhooks.construct_event`, which
  fails closed unless it is signed by your account's key in the key's mode and names your account
  and mode, then applies every `deposit.*` event to the team's balance before answering `200`.

The balance is driven by the deposit snapshot each `deposit.*` event carries, never by the event
type or its arrival order: events may arrive out of order, repeated, or after a later one. The SDK's
`balance_delta` merges the snapshot into the one last applied and returns the change of what the
deposit nets to. Store both in one transaction per deposit, serially. A partial refund takes back
its share of the credit, and a reversed deposit nets to zero, even when `deposit.reversed` arrives
before `deposit.credited`.

For `PHALA_PAY_API_KEY`, use a restricted key with `quotes.write`; keep the secret key offline
for administration.

Run it in test mode (install with `uv add phala-pay fastapi uvicorn`):

    uv run --env-file .env uvicorn --factory fastapi_app:app_from_env
"""

from __future__ import annotations

import json
import logging
import os
import sqlite3
import uuid
from collections.abc import Iterator
from contextlib import contextmanager
from typing import Annotated

import httpx
from fastapi import Depends, FastAPI, Header, HTTPException, Request
from pydantic import BaseModel, Field

from phala_pay import (
    ApiError,
    Deposit,
    LedgerSnapshotError,
    PhalaPay,
    SignatureVerificationError,
    balance_delta,
)

LOG = logging.getLogger(__name__)

SCHEMA = """
CREATE TABLE IF NOT EXISTS orders (
    id TEXT PRIMARY KEY, team TEXT NOT NULL, amount INTEGER NOT NULL, quote TEXT
);
-- One row per deposit: the merged snapshot last applied, as JSON.
CREATE TABLE IF NOT EXISTS deposits (deposit TEXT PRIMARY KEY, snapshot TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS balances (team TEXT PRIMARY KEY, amount INTEGER NOT NULL);
"""


class TopupRequest(BaseModel):
    amount: int = Field(gt=0, le=10_000_000, description="US cents")


class TopupResponse(BaseModel):
    order_id: str
    client_secret: str
    expected_address: str


def apply_deposit(db: sqlite3.Connection, deposit: Deposit) -> int:
    """Merges a deposit snapshot into the stored one and moves the team's balance by the change in
    what the deposit nets to; returns that change. Run it in the transaction that locks the
    deposit's row (SQLite's `BEGIN IMMEDIATE` locks the database; on PostgreSQL, insert the row if
    missing and `SELECT ... FOR UPDATE` it), so deliveries of one deposit apply one at a time.

    `balance_delta` raises `LedgerSnapshotError` for a snapshot that contradicts the stored one,
    such as another amount."""
    row = db.execute("SELECT snapshot FROM deposits WHERE deposit = ?", (deposit.id,)).fetchone()
    change = balance_delta(json.loads(row[0]) if row else None, deposit)
    db.execute(
        "INSERT INTO deposits (deposit, snapshot) VALUES (?, ?) "
        "ON CONFLICT (deposit) DO UPDATE SET snapshot = excluded.snapshot",
        (deposit.id, json.dumps(change.snapshot)),
    )
    if change.delta:
        db.execute(
            "INSERT INTO balances (team, amount) VALUES (?, ?) "
            "ON CONFLICT (team) DO UPDATE SET amount = amount + excluded.amount",
            (deposit.client_reference_id, change.delta),
        )
    return change.delta


def current_team(x_team_id: Annotated[str, Header(pattern=r"^[A-Za-z0-9._-]{1,64}$")]) -> str:
    """Stands in for the product's session: replace it with your authentication."""
    return x_team_id


def create_app(
    pay: PhalaPay,
    database: str,
    *,
    chain_id: int,
    asset: str,
) -> FastAPI:
    app = FastAPI()

    @contextmanager
    def transaction() -> Iterator[sqlite3.Connection]:
        connection = sqlite3.connect(database, isolation_level="IMMEDIATE")
        try:
            with connection:
                yield connection
        finally:
            connection.close()

    with transaction() as db:
        db.executescript(SCHEMA)

    @app.post("/topups")
    def create_topup(
        body: TopupRequest, team: Annotated[str, Depends(current_team)]
    ) -> TopupResponse:
        order_id = str(uuid.uuid4())
        with transaction() as db:
            db.execute(
                "INSERT INTO orders (id, team, amount) VALUES (?, ?, ?)",
                (order_id, team, body.amount),
            )
        try:
            # The order id as the Idempotency-Key: repeating the call within 24 hours replays the
            # same quote and client secret, for example to resume the checkout after a reload.
            quote = pay.quotes.create(
                client_reference_id=team,
                amount=body.amount,
                chain_id=chain_id,
                asset=asset,
                idempotency_key=order_id,
                metadata={"order_id": order_id},
            )
        except ApiError as error:
            # Codes such as `amount_too_small` are stable and safe to show; messages are not.
            # `503` (`unavailable`, or `service_restoring` after a restore) is worth a retry.
            status = error.status_code if error.status_code in (400, 409, 429, 503) else 502
            raise HTTPException(status, detail={"code": error.code}) from error
        except httpx.HTTPError as error:
            raise HTTPException(503, detail={"code": "unavailable"}) from error
        if not isinstance(quote.client_secret, str):
            raise HTTPException(502, detail={"code": "unexpected_response"})
        with transaction() as db:
            db.execute("UPDATE orders SET quote = ? WHERE id = ?", (quote.id, order_id))
        # `quote.address` was recomputed from the pinned forwarder; the page shows only it.
        return TopupResponse(
            order_id=order_id, client_secret=quote.client_secret, expected_address=quote.address
        )

    @app.post("/webhooks/phala-pay")
    async def webhook(request: Request) -> dict[str, bool]:
        payload = await request.body()
        try:
            event = pay.webhooks.construct_event(payload, request.headers)
        except (SignatureVerificationError, ValueError) as error:
            raise HTTPException(400) from error

        if event.type.startswith("deposit."):
            try:
                with transaction() as db:
                    change = apply_deposit(db, event.deposit)
                LOG.info("%s %s: balance %+d", event.type, event.deposit.id, change)
            except LedgerSnapshotError as error:
                # Keep the first credit and have a person look. A 5xx would be retried forever and
                # slow down every other delivery.
                LOG.error("%s of %s not applied: %s", event.id, event.deposit.id, error)
        return {"received": True}

    return app


def app_from_env() -> FastAPI:
    pay = PhalaPay.from_env()
    return create_app(
        pay,
        os.environ.get("DATABASE", "topups.sqlite3"),
        chain_id=int(os.environ.get("PHALA_PAY_CHAIN_ID", "11155111")),
        asset=os.environ.get("PHALA_PAY_ASSET", "pha"),
    )
