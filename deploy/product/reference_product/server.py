"""The product service: webhook receiver with fulfillment, and the product's account API.

It pins its account's webhook keys from attestation, keeps its ledger in SQLite, and serves its
own account API, through which a user registers a workspace, gets a quote-first fixed-address
address, and reads its deposits, credits, and webhook events. It holds the product key and calls
the service on the user's behalf, as Phala Cloud's backend does.
"""

from __future__ import annotations

import asyncio
import logging
import re
import socket
import threading
import time
from collections.abc import AsyncIterator, Iterator
from contextlib import asynccontextmanager, contextmanager
from dataclasses import dataclass, field
from functools import partial
from http import HTTPStatus
from typing import Any
from urllib.parse import urlsplit

import anyio
from granian import Granian
from granian.constants import HTTPModes, Interfaces
from granian.http import HTTP1Settings
from granian.server.embed import Server as EmbeddedServer
from starlette.applications import Starlette
from starlette.requests import ClientDisconnect, Request
from starlette.responses import JSONResponse
from starlette.responses import Response as HttpResponse
from starlette.routing import Route

from topup_sdk import load_public_key
from topup_sdk.addresses import deposit_address_salt, forwarder_address

from .accounts import AccountApi
from .config import MissingProductKeyError, ProductConfig
from .demo import DemoConsole
from .fulfillment import Answer, Fulfillment
from .guest_info import GuestInfo
from .ledger import ProductLedger
from .transport import OPERATION_TIMEOUT_SECONDS, operation_deadline
from .webhook_keys import WebhookKeys

LOG = logging.getLogger(__name__)

MAX_BODY_BYTES = 1024 * 1024
REQUEST_TIMEOUT_SECONDS = 30
DEMO_TIMEOUT_SECONDS = 8
HEADER_TIMEOUT_MILLISECONDS = 5000
CONNECTION_LIMIT = 32
LISTEN_BACKLOG = 128
SHUTDOWN_TIMEOUT_SECONDS = 35


@dataclass
class _PendingResponse:
    done: anyio.Event = field(default_factory=anyio.Event)
    response: HttpResponse | None = None


class ProductServer:
    """Serves `POST /webhooks`, `GET /healthz`, and, given an `AccountApi`, `/accounts`, and,
    given a `DemoConsole`, the demo's API for the website: `/api/`. It serves no web page."""

    def __init__(
        self,
        fulfillment: Fulfillment,
        accounts: AccountApi | None = None,
        demo: DemoConsole | None = None,
    ) -> None:
        guest_info = GuestInfo()
        self.fulfillment = fulfillment
        self.accounts = accounts
        self.demo = demo
        config = fulfillment.config
        base_path = urlsplit(config.public_url).path.rstrip("/")
        self._capacity = anyio.CapacityLimiter(16)
        self._webhook_capacity = anyio.CapacityLimiter(4)
        self._admission = anyio.Lock()
        self._webhook_admission = anyio.Lock()
        self._requests: anyio.abc.TaskGroup | None = None

        def dispatch(
            method: str,
            target: str,
            headers: dict[str, str],
            body: bytes,
            webhook: bool,
        ) -> HttpResponse:
            timeout = (
                DEMO_TIMEOUT_SECONDS
                if method == "GET" and self.demo is not None and self.demo.handles(target)
                else OPERATION_TIMEOUT_SECONDS
            )
            operation_deadline.set(time.monotonic() + timeout)
            if method == "GET" and urlsplit(target).path == base_path + "/v1/attestation/info":
                info = guest_info.get()
                if info is None:
                    return JSONResponse(
                        {"code": "unavailable"},
                        status_code=503,
                        headers={"Cache-Control": "no-store"},
                    )
                cache = (
                    "no-store"
                    if "authorization" in headers or "signature" in headers
                    else "public, max-age=60"
                )
                return JSONResponse(info, headers={"Cache-Control": cache})
            if webhook:
                answer = self.fulfillment.handle(headers, body)
            elif method == "GET" and urlsplit(target).path == base_path + "/healthz":
                answer = Answer(HTTPStatus.OK, {"status": "ok"})
            elif (
                self.accounts is not None and self.accounts.handles(target) and method != "OPTIONS"
            ):
                answer = self.accounts.handle(method, target, headers, body)
            elif self.demo is not None and self.demo.handles(target):
                response = self.demo.handle(method, target, headers, body)
                return HttpResponse(response.body, response.status, headers=response.headers)
            else:
                answer = Answer(HTTPStatus.NOT_FOUND)
            if answer.body is None:
                return HttpResponse(status_code=answer.status)
            return JSONResponse(answer.body, status_code=answer.status)

        def error(request: Request, status: HTTPStatus) -> HttpResponse:
            headers = self.demo.cors(request.headers.get("origin")) if self.demo is not None else {}
            return JSONResponse({"code": status.name.lower()}, status_code=status, headers=headers)

        async def run_handler(
            request: Request,
            target: str,
            body: bytes,
            webhook: bool,
            pending: _PendingResponse,
            *,
            task_status: anyio.abc.TaskStatus[None] = anyio.TASK_STATUS_IGNORED,
        ) -> None:
            started = anyio.Event()

            def handle() -> HttpResponse:
                # Acknowledge admission only after run_sync holds the selected limiter.
                anyio.from_thread.run_sync(started.set)
                return dispatch(request.method, target, dict(request.headers), body, webhook)

            async def execute() -> None:
                try:
                    limiter = self._webhook_capacity if webhook else self._capacity
                    pending.response = await anyio.to_thread.run_sync(handle, limiter=limiter)
                except Exception:
                    LOG.exception("product request failed")
                    pending.response = error(request, HTTPStatus.INTERNAL_SERVER_ERROR)
                finally:
                    started.set()
                    pending.done.set()

            async with anyio.create_task_group() as worker:
                worker.start_soon(execute)
                await started.wait()
                task_status.started()

        async def endpoint(request: Request, *, webhook: bool = False) -> HttpResponse:
            try:
                with anyio.fail_after(REQUEST_TIMEOUT_SECONDS):
                    # The HTTP/1 parser rejects malformed wire framing. Also validate ASGI requests,
                    # and bound streamed/chunked bodies regardless of Content-Length.
                    lengths = request.headers.getlist("content-length")
                    if lengths and (
                        len(lengths) != 1
                        or len(lengths[0]) > 20
                        or not re.fullmatch(r"[0-9]+", lengths[0])
                    ):
                        return error(request, HTTPStatus.BAD_REQUEST)
                    if lengths and int(lengths[0]) > MAX_BODY_BYTES:
                        return error(request, HTTPStatus.REQUEST_ENTITY_TOO_LARGE)
                    body = bytearray()
                    async for chunk in request.stream():
                        if len(body) + len(chunk) > MAX_BODY_BYTES:
                            return error(request, HTTPStatus.REQUEST_ENTITY_TOO_LARGE)
                        body.extend(chunk)
                    if lengths and len(body) != int(lengths[0]):
                        return error(request, HTTPStatus.BAD_REQUEST)
                    target = request.scope["raw_path"].decode("ascii")
                    if request.url.query:
                        target += "?" + request.url.query
                    capacity = self._webhook_capacity if webhook else self._capacity
                    pending = _PendingResponse()
                    admission = self._webhook_admission if webhook else self._admission
                    async with admission:
                        if capacity.available_tokens == 0:
                            return error(request, HTTPStatus.SERVICE_UNAVAILABLE)
                        if self._requests is None:
                            raise RuntimeError("product server lifespan is not running")
                        await self._requests.start(
                            run_handler, request, target, bytes(body), webhook, pending
                        )
                    # The lifespan owns the worker. Cancelling this wait cannot release its
                    # limiter token or cancel a mutation; shutdown drains the task group.
                    await pending.done.wait()
                    if pending.response is None:
                        raise RuntimeError("product handler completed without a response")
                    return pending.response
            except TimeoutError:
                return error(request, HTTPStatus.REQUEST_TIMEOUT)
            except ClientDisconnect:
                return error(request, HTTPStatus.BAD_REQUEST)
            except Exception:
                LOG.exception("product request failed")
                return error(request, HTTPStatus.INTERNAL_SERVER_ERROR)

        async def webhook_endpoint(request: Request) -> HttpResponse:
            # Starlette matches decoded paths; keep the previous raw-path HTTP contract.
            webhook = request.method == "POST" and request.scope["raw_path"] == (
                base_path + "/webhooks"
            ).encode("ascii")
            return await endpoint(request, webhook=webhook)

        self._ready = threading.Event()
        self._loop: asyncio.AbstractEventLoop | None = None

        @asynccontextmanager
        async def lifespan(_: Starlette) -> AsyncIterator[None]:
            try:
                async with anyio.create_task_group() as requests:
                    self._requests = requests
                    self._ready.set()
                    yield
            finally:
                self._requests = None
                await anyio.to_thread.run_sync(self.close)

        self.app = Starlette(
            routes=[
                Route(
                    base_path + "/webhooks",
                    webhook_endpoint,
                    methods=["GET", "POST", "OPTIONS"],
                ),
                Route("/{path:path}", endpoint, methods=["GET", "POST", "OPTIONS"]),
            ],
            lifespan=lifespan,
        )
        self._server = EmbeddedServer(
            self.app,
            address=config.listen_host,
            port=config.listen_port,
            **_server_options(),
        )
        self._thread = threading.Thread(target=self._run, name="product-server")

    def _run(self) -> None:
        async def run() -> None:
            self._loop = asyncio.get_running_loop()
            await self._server.serve()

        asyncio.run(run())

    def __enter__(self) -> ProductServer:
        self._thread.start()
        deadline = time.monotonic() + 10
        if self._ready.wait(timeout=10):
            # Granian starts accepting connections after ASGI lifespan startup completes.
            config = self.fulfillment.config
            while self._thread.is_alive() and (remaining := deadline - time.monotonic()) > 0:
                try:
                    with socket.create_connection(
                        (config.listen_host, config.listen_port), timeout=remaining
                    ):
                        return self
                except OSError:
                    self._thread.join(timeout=min(0.01, max(0, deadline - time.monotonic())))
        self.__exit__()
        raise RuntimeError("product server did not start")

    def close(self) -> None:
        if self.accounts is not None:
            self.accounts.close()
        if self.demo is not None:
            self.demo.close()

    def __exit__(self, *_: object) -> None:
        if self._loop is not None and self._thread.is_alive():
            self._loop.call_soon_threadsafe(self._server.stop)
        self._thread.join()


def _server_options() -> dict[str, Any]:
    return {
        "interface": Interfaces.ASGI,
        "http": HTTPModes.http1,
        "websockets": False,
        # Granian v2.8.4 acquires a permit before accept and holds it for the connection.
        "backpressure": CONNECTION_LIMIT,
        # Granian clamps backlog to at least 128; the OS may clamp it further.
        "backlog": LISTEN_BACKLOG,
        "http1_settings": HTTP1Settings(
            header_read_timeout=HEADER_TIMEOUT_MILLISECONDS,
            max_buffer_size=16 * 1024,
            keep_alive=False,
        ),
        "log_access": False,
    }


def deposit_address(config: ProductConfig, team: str, version: int, chain_id: int) -> str:
    return forwarder_address(
        config.factory,
        config.implementation,
        config.chain(chain_id).treasury,
        deposit_address_salt(
            config.account, livemode=False, client_reference_id=team, version=version
        ),
    )


def _make_product(config: ProductConfig, *, pin_wait_s: float = 0) -> ProductServer:
    """Runs the product: webhook receiver with fulfillment, account API, and the demo's API."""
    if config.driver_public_key is None:
        raise ValueError("driver_public_key is required to serve the account API")
    webhook_keys = WebhookKeys(config)
    try:
        webhook_keys(wait_s=pin_wait_s)
    except MissingProductKeyError:
        # A CVM starts before its secret is sealed.  An actually configured live key still
        # requires a pre-verified pin; an absent key has no mode to enforce yet and is allowed
        # to start so the provisioning health check can run.
        try:
            key = config.api_key()
        except MissingProductKeyError:
            key = ""
        if key.startswith(("ppay_sk_live_", "ppay_rk_live_")):
            raise
        LOG.warning("the product key is not configured; webhook keys are pinned once it is")
    ledger = ProductLedger(config.ledger_path)
    fulfillment = Fulfillment(config, ledger, webhook_keys)
    accounts = AccountApi(config, ledger, load_public_key(config.driver_public_key))
    demo = None if config.web_origin is None else DemoConsole(config, ledger)
    return ProductServer(fulfillment, accounts, demo)


@contextmanager
def product_service(config: ProductConfig, *, pin_wait_s: float = 0) -> Iterator[ProductServer]:
    """Runs the product in process for the sandbox and SDK examples."""
    with _make_product(config, pin_wait_s=pin_wait_s) as server:
        yield server


def _load_application(config: ProductConfig) -> Starlette:
    # Construct SQLite connections and in-memory rate limits inside the single worker.
    return _make_product(config, pin_wait_s=600).app


def serve(config: ProductConfig) -> None:
    """Serve under Granian's standard signal handling and bounded worker shutdown."""
    Granian(
        "reference_product.server",
        address=config.listen_host,
        port=config.listen_port,
        workers=1,
        workers_kill_timeout=SHUTDOWN_TIMEOUT_SECONDS,
        **_server_options(),
    ).serve(target_loader=partial(_load_application, config), wrap_loader=False)
