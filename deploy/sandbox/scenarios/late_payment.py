"""The exact locked amount arrives after the quote's window.

Expect: the late deposit is still credited, valued at spot rather than the lock price, and neither
completes the quote nor names it. `quote.expired` is not awaited: the service sends it only after
its hourly check that no payment was made in time.
"""

from __future__ import annotations

import time

from harness import Context, check

# Past `expires_at` by more than one Sepolia block, so the payment is late by chain time too.
LATE_MARGIN_S = 15


def run(ctx: Context) -> None:
    team = ctx.team("late")
    lock_ref, lock = ctx.lock(team, amount_minor=2500)
    time.sleep(max(0, lock.expires_at + LATE_MARGIN_S - time.time()))
    ctx.pay(lock, int(lock.amount_atomic))
    deposit, credited = ctx.credited(team, lock.address, lock)
    check(credited["price_source"] == "spot", "late payment was valued at the lock price")
    check(ctx.client.quotes.retrieve(lock_ref).status != "complete", "lock was completed")
    check(deposit.quote is None, "deposit names the quote it did not complete")
