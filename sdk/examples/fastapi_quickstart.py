"""The quickstart's server (docs/quickstart.md). Its ledger is in memory: use your database."""

from typing import Any

from fastapi import FastAPI, HTTPException, Request
from pydantic import BaseModel

from phala_pay import Deposit, DepositSnapshot, PhalaPay, SignatureVerificationError, balance_delta

pay = PhalaPay.from_env()  # PHALA_PAY_API_KEY and PHALA_PAY_PINS
deposits: dict[str, DepositSnapshot] = {}  # deposit id: the snapshot last applied
balances: dict[str, int] = {}  # customer id: US cents
app = FastAPI()


class TopUp(BaseModel):
    chain_id: int
    asset: str
    idempotency_key: str


@app.get("/payment-options")
def payment_options() -> Any:
    return pay.config.retrieve().to_dict()["assets"]


@app.post("/topups")
def create_topup(body: TopUp) -> dict[str, str]:
    customer = "team-42"  # the signed-in customer's id, from your session
    quote = pay.quotes.create(client_reference_id=customer, amount=2500, **body.model_dump())
    print(f"created {quote.id}")
    return pay.checkout_params(quote)


@app.post("/webhooks/phala-pay")
async def webhook(request: Request) -> None:
    try:
        event = pay.webhooks.construct_event(await request.body(), request.headers)
    except SignatureVerificationError as error:
        raise HTTPException(400) from error
    if isinstance(deposit := event.data.object, Deposit):  # acknowledge any other event
        customer = deposit.client_reference_id
        change = balance_delta(deposits.get(deposit.id), deposit)
        deposits[deposit.id] = change.snapshot  # with the balance, in one transaction
        balances[customer] = balances.get(customer, 0) + change.delta
        print(f"{customer}: {change.delta} cents, balance {balances[customer]}")
