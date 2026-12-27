"""A minimal product backend on FastAPI with Phala Pay: quotes for the checkout, and webhook
fulfillment.

- `POST /topups` `{"amount": 2500, "idempotency_key": "…"}` creates a quote for the signed-in team
  and returns its `client_secret` and the `expected_address` the SDK recomputed, which the browser
  passes to `<Checkout clientSecret apiBase expectedAddress />`. The browser makes a new key for
  each attempt and repeats it only to retry a lost response. The order id rides along as the quote's
  `metadata`, and arrives in the `metadata` of the deposit that completes the quote; a payment
  credited at spot names no quote and does not carry it.
- `POST /webhooks/phala-pay` verifies each delivery with `pay.webhooks.construct_event`, which
  fails closed unless it is signed by your account's key in the key's mode and names your account
  and mode, keeps the delivery as received, which a service restored from backup asks you for, and
  applies the deposit events to the team's balance, all in one transaction before answering `200`.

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

import json
import logging
import os
import sqlite3
import uuid
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from typing import Annotated

from fastapi import Depends, FastAPI, HTTPException, Request
from pydantic import BaseModel, Field

from phala_pay import (
    ApiError,
    Deposit,
    LedgerSnapshotError,
    PhalaPay,
    SignatureVerificationError,
    TransportError,
    balance_delta,
)

LOG = logging.getLogger(__name__)

SCHEMA = """
CREATE TABLE IF NOT EXISTS orders (
    id TEXT PRIMARY KEY, team TEXT NOT NULL, idempotency_key TEXT NOT NULL,
    amount INTEGER NOT NULL, quote TEXT, UNIQUE (team, idempotency_key)
);
-- Each delivery as first received, by event id (its `webhook-id`): the raw body and other headers.
CREATE TABLE IF NOT EXISTS deliveries (
    event TEXT PRIMARY KEY, body BLOB NOT NULL, timestamp TEXT NOT NULL, signature TEXT NOT NULL
);
-- One row per deposit: the merged snapshot last applied, as JSON.
CREATE TABLE IF NOT EXISTS deposits (deposit TEXT PRIMARY KEY, snapshot TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS balances (team TEXT PRIMARY KEY, amount INTEGER NOT NULL);
"""


class TopupRequest(BaseModel):
    amount: int = Field(gt=0, le=10_000_000, description="US cents")
    idempotency_key: str = Field(min_length=1, max_length=255)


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


def create_app(
    pay: PhalaPay,
    database: str,
    current_team: Callable[..., str],
    *,
    chain_id: int,
    asset: str,
) -> FastAPI:
    """`current_team` is your authentication, as a FastAPI dependency: the signed-in team's id."""
    app = FastAPI()

    @contextmanager
    def transaction() -> Iterator[sqlite3.Connection]:
        # Locks before the first read. sqlite3's own `isolation_level` would begin only at the first
        # write, and two deliveries could both read the old snapshot and both credit it.
        connection = sqlite3.connect(database, isolation_level=None)
        try:
            with connection:
                connection.execute("BEGIN IMMEDIATE")
                yield connection
        finally:
            connection.close()

    with transaction() as db:
        db.executescript(SCHEMA)

    @app.post("/topups")
    def create_topup(
        body: TopupRequest, team: Annotated[str, Depends(current_team)]
    ) -> TopupResponse:
        with transaction() as db:
            db.execute(
                "INSERT OR IGNORE INTO orders (id, team, idempotency_key, amount) "
                "VALUES (?, ?, ?, ?)",
                (str(uuid.uuid4()), team, body.idempotency_key, body.amount),
            )
            order_id, amount = db.execute(
                "SELECT id, amount FROM orders WHERE team = ? AND idempotency_key = ?",
                (team, body.idempotency_key),
            ).fetchone()
        if amount != body.amount:
            raise HTTPException(400, detail={"code": "idempotency_key_reused"})
        try:
            # The browser's retry finds its order, whose id is the service's Idempotency-Key: within
            # 24 hours it replays the same quote and client secret.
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
        except TransportError as error:
            raise HTTPException(503, detail={"code": "unavailable"}) from error
        if not isinstance(quote.client_secret, str):
            raise HTTPException(502, detail={"code": "unexpected_response"})
        with transaction() as db:
            stored = db.execute(
                "UPDATE orders SET quote = ? WHERE id = ? AND (quote IS NULL OR quote = ?)",
                (quote.id, order_id, quote.id),
            ).rowcount
        if not stored:
            # A retry after 24 hours: the service made a new quote. Keep the order's first one, and
            # have the browser start a new attempt with a new key.
            raise HTTPException(409, detail={"code": "attempt_expired"})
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

        with transaction() as db:
            db.execute(
                "INSERT OR IGNORE INTO deliveries VALUES (?, ?, ?, ?)",
                (
                    event.id,
                    payload,
                    request.headers["webhook-timestamp"],
                    request.headers["webhook-signature"],
                ),
            )
            # A repeated event is applied again, which changes nothing, or shows a contradiction.
            # Any other type, also a `deposit.*` one added later, is kept and acknowledged.
            deposit = event.data.object
            if isinstance(deposit, Deposit):
                try:
                    change = apply_deposit(db, deposit)
                    LOG.info("%s %s: balance %+d", event.type, deposit.id, change)
                except LedgerSnapshotError as error:
                    # Keep the first credit and have a person look. A 5xx would be retried forever
                    # and slow down every other delivery.
                    LOG.error("%s of %s not applied: %s", event.id, deposit.id, error)
        return {"received": True}

    return app


def app_from_env() -> FastAPI:
    """For a test run: every request is `team-42`'s. Your product passes its authentication."""
    pay = PhalaPay.from_env()
    return create_app(
        pay,
        os.environ.get("DATABASE", "topups.sqlite3"),
        lambda: "team-42",
        chain_id=int(os.environ.get("PHALA_PAY_CHAIN_ID", "11155111")),
        asset=os.environ.get("PHALA_PAY_ASSET", "pha"),
    )
