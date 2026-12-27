"""The demo API's HTTP plumbing (reference_product.demo): its JSON responses, rate limits, the
recording of the product's service requests, and the public answer to each failure."""

from __future__ import annotations

import json
import logging
import threading
from collections import deque
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass, field
from http import HTTPStatus
from typing import Any

import httpx

from topup_sdk import AddressMismatchError, ApiError
from topup_sdk.errors import ResponseValidationError, TransportError

from .cache import CachedFailureError, Failure
from .config import MissingProductKeyError
from .transport import DeadlineTransport

LOG = logging.getLogger(__name__)

# Only these failures have a public demo response. Other SDK errors reach the server logger.
MAPPED_FAILURES: tuple[type[Exception], ...] = (
    CachedFailureError,
    ApiError,
    AddressMismatchError,
    TransportError,
    ResponseValidationError,
    httpx.HTTPError,
    MissingProductKeyError,
)


@dataclass(frozen=True)
class Response:
    status: HTTPStatus
    body: bytes = b""
    headers: dict[str, str] = field(default_factory=dict)


class RateLimiter:
    """At most `limit` events per key in any `window` seconds."""

    def __init__(self, limit: int, window: float, clock: Callable[[], float]) -> None:
        self.limit = limit
        self.window = window
        self._clock = clock
        self._hits: dict[str, deque[float]] = {}
        self._lock = threading.Lock()

    def allow(self, key: str) -> bool:
        now = self._clock()
        with self._lock:
            hits = self._hits.setdefault(key, deque())
            while hits and hits[0] <= now - self.window:
                hits.popleft()
            if len(hits) >= self.limit:
                return False
            hits.append(now)
            if len(self._hits) > 10_000:
                self._hits = {
                    k: v for k, v in self._hits.items() if v and v[-1] > now - self.window
                }
            return True


class ApiRecorder(httpx.BaseTransport):
    """The product's transport to the service; records the exchanges of the current request for
    the developer view, with the API key redacted to its prefix and client secrets masked."""

    def __init__(self, inner: httpx.BaseTransport | None = None) -> None:
        self._inner = inner or DeadlineTransport()
        self._local = threading.local()

    @contextmanager
    def capture(self) -> Iterator[list[dict[str, Any]]]:
        calls: list[dict[str, Any]] = []
        self._local.calls = calls
        try:
            yield calls
        finally:
            self._local.calls = None

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        response = self._inner.handle_request(request)
        calls: list[dict[str, Any]] | None = getattr(self._local, "calls", None)
        if calls is not None:
            response.read()
            calls.append(_exchange(request, response))
        return response

    def close(self) -> None:
        self._inner.close()


def _exchange(request: httpx.Request, response: httpx.Response) -> dict[str, Any]:
    # An allowlist: the API key never leaves the server, only its mode's prefix is shown.
    headers = {
        name: _redact_key(value) if name == "authorization" else value
        for name, value in request.headers.items()
        if name in ("authorization", "content-type", "idempotency-key")
    }
    return {
        "method": request.method,
        "url": str(request.url),
        "request": {"headers": headers, "body": _body(request.content)},
        "status": response.status_code,
        "response": _mask(_body(response.content)),
    }


def _body(content: bytes) -> Any:
    if not content:
        return None
    try:
        return json.loads(content)
    except ValueError:
        return "<non-JSON body>"


def _mask(value: Any) -> Any:
    if isinstance(value, dict):
        return {
            key: "…_secret_… (handed to this browser's page)"
            if key == "client_secret" and isinstance(item, str)
            else _mask(item)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [_mask(item) for item in value]
    return value


def _redact_key(authorization: str) -> str:
    """`Bearer ppay_rk_test_…`: the scheme and the key's prefix, never the key."""
    _, _, key = authorization.partition(" ")
    for prefix in ("ppay_sk_test_", "ppay_sk_live_", "ppay_rk_test_", "ppay_rk_live_"):
        if key.startswith(prefix):
            return f"Bearer {prefix}…"
    return "Bearer …"


def _failure_value(error: Exception) -> Failure:
    """Map failures once, preserving the demo's HTTP contract without SDK exceptions."""
    if isinstance(error, CachedFailureError):
        return error.failure
    source_type = type(error).__name__
    if isinstance(error, ApiError):
        if error.status_code == 429:
            status = HTTPStatus.TOO_MANY_REQUESTS
        elif error.status_code == 409:
            # Only `idempotency_key_in_use`: the first request with the key still runs, and the
            # same request retried with the same key gets its response.
            status = HTTPStatus.CONFLICT
        elif 400 <= error.status_code < 500:
            status = HTTPStatus.BAD_REQUEST
        else:
            status = HTTPStatus.BAD_GATEWAY
        return Failure(
            status,
            error.code,
            None,
            f"demo: service answered {error.status_code} {error.code}",
            source_type=source_type,
            source_message=str(error),
        )
    if isinstance(error, AddressMismatchError):
        return Failure(
            HTTPStatus.BAD_GATEWAY,
            "address_not_derivable",
            None,
            "demo: the service returned an address the pins do not derive",
            logging.ERROR,
            source_type=source_type,
            source_message=str(error),
        )
    if isinstance(error, TransportError):
        return Failure(
            HTTPStatus.SERVICE_UNAVAILABLE,
            "unavailable",
            "2",
            "demo: service transport unavailable",
            source_type=source_type,
            source_message=str(error),
        )
    if isinstance(error, ResponseValidationError):
        return Failure(
            HTTPStatus.BAD_GATEWAY,
            "bad_gateway",
            None,
            "demo: service response validation failed",
            source_type=source_type,
            source_message=str(error),
        )
    if isinstance(error, (httpx.HTTPError, MissingProductKeyError)):
        return Failure(
            HTTPStatus.SERVICE_UNAVAILABLE,
            "unavailable",
            None,
            "demo: service unavailable",
            log_exc_info=True,
            source_type=source_type,
            source_message=str(error),
        )
    raise error


def _failure_response(failure: Failure) -> Response:
    LOG.log(failure.log_level, failure.message, exc_info=failure.log_exc_info)
    response = _json(failure.status, {"code": failure.code})
    if failure.retry_after is not None:
        response.headers["retry-after"] = failure.retry_after
    return response


def _json_body(body: bytes) -> dict[str, Any] | None:
    try:
        value = json.loads(body or b"{}")
    except ValueError:
        return None
    return value if isinstance(value, dict) else None


def _json(status: HTTPStatus, body: dict[str, Any]) -> Response:
    return Response(
        status,
        json.dumps(body).encode(),
        {"content-type": "application/json", "cache-control": "no-store"},
    )
