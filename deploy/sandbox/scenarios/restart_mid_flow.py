"""The service restarts before the product's acknowledgement of a credit arrives.

The product fulfills `deposit.credited` but answers 500 until the service has restarted. Expect:
the restarted service delivers the same event again, the product answers 2xx without a second
credit, and the ledger holds exactly one credit.
"""

from __future__ import annotations

from harness import Context, check


def run(ctx: Context) -> None:
    if not ctx.config.restart_command:
        ctx.restart_service()  # raises ScenarioSkipped with the reason
    team = ctx.team("restart")
    _, quote = ctx.lock(team, amount_minor=2500)
    ctx.fulfillment.lose_acks.add(team)
    ctx.pay(quote, int(quote.amount_atomic))
    ctx.wait_until(
        lambda: bool(ctx.fulfillment.unacknowledged[team]),
        "the service never delivered deposit.credited",
        timeout=600,
    )
    ctx.restart_service()
    # From here on a delivery is acknowledged, so the one awaited is the restarted service's.
    ctx.fulfillment.lose_acks.discard(team)
    ctx.wait_until(
        lambda: bool(ctx.fulfillment.acknowledged[team]),
        "the restarted service did not deliver deposit.credited again",
        timeout=600,
    )
    events = ctx.fulfillment.unacknowledged[team] + ctx.fulfillment.acknowledged[team]
    check(len(set(events)) == 1, "the credit was delivered again as another event")
    ctx.credited(team, quote.address, quote)
    check(len(ctx.ledger.credits_for(team)) == 1, "the deposit was credited more than once")
