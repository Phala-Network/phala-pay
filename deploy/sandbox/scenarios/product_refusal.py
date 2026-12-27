"""The product refuses the credit, here because the workspace is suspended.

Expect: the service credits the deposit and emits `deposit.credited`; the product holds it
without a ledger credit (`account_suspended`) and requests its refund. A deposit is credited before
its block is final but refunded only after, which the service checks every ten minutes: until then
the request is refused with `deposit_not_final`; afterwards the refund is `pending` until the
merchant pays it and attaches the transaction with `mark_paid`.
"""

from __future__ import annotations

from harness import Context, check
from phala_pay import ApiError

# A refund destination the user would supply; never the deposit's sender.
REFUND_TO = "0x" + "11" * 20


def run(ctx: Context) -> None:
    team = ctx.team("refused", suspended=True)
    # Above the route's refund minimum of 20 PHA at any price up to $2.50.
    _, quote = ctx.lock(team, amount_minor=5000)
    ctx.pay(quote, int(quote.amount_atomic))
    deposit = ctx.deposit(team, quote.address)
    check(deposit.status == "credited", f"deposit is {deposit.status}, not credited")
    ctx.deposit_event("deposit.credited", deposit)
    order = ctx.ledger.find_order(deposit.id)
    check(order is not None and order.status == "held", "the refusal was not recorded")
    check(order is not None and order.reason == "account_suspended", "wrong hold reason")
    check(ctx.ledger.credits_for(team) == [], "a refused deposit was credited")
    try:
        refund = ctx.client.refunds.create(
            deposit=deposit.id,
            destination_address=REFUND_TO,
            amount_atomic=int(deposit.amount_atomic),
        )
    except ApiError as error:
        check(error.code == "deposit_not_final", f"the refund was refused with {error.code}")
    else:
        check(refund.status == "pending", f"refund is {refund.status}, not pending")
