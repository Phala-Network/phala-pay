"""The one path every API request takes: a request built once and replayed as it was, its deadlines
and retries, and the checked, redacted response or public error it ends in."""

from __future__ import annotations

import math
import random
import time
import uuid
from collections.abc import Callable, Iterator, Mapping
from email.utils import parsedate_to_datetime
from typing import Any, Literal, Protocol, Self, TypedDict

import httpx

from ._secrets import protect, redact
from .errors import ApiError, ConfigurationError, ResponseValidationError, TransportError
from .signing import sf_string

# A `POST` retried with its `Idempotency-Key` after a `500` gets the saved `500` back, marked
# `Idempotent-Replayed`, which is not retried again.
RETRYABLE_STATUSES = frozenset({429, 500, 502, 503, 504})
GATEWAY_STATUSES = frozenset({502, 503, 504})
DEFAULT_DEADLINE = 60.0
UPGRADE_DEADLINE = 300.0
INITIAL_BACKOFF = 0.5

Method = Literal["GET", "POST", "DELETE"]


class RequestOptions(TypedDict, total=False):
    """What every method takes besides the operation's own parameters."""

    request_deadline: float | None
    upgrade_tolerance: bool | None


class Model(Protocol):
    """A generated model."""

    @classmethod
    def from_dict(cls, src_dict: Mapping[str, Any], /) -> Self: ...

    def to_dict(self) -> dict[str, Any]: ...


class Transport:
    """An authenticated connection to one API origin. `verify` checks each parsed response's
    account, mode, and addresses to pay before it is returned."""

    def __init__(
        self,
        api_base: str,
        api_key: str,
        *,
        verify: Callable[[Model], None],
        timeout: float = 15.0,
        max_attempts: int = 4,
        request_deadline: float | None = None,
        upgrade_tolerance: bool = False,
        transport: httpx.BaseTransport | None = None,
        sleep: Callable[[float], None] = time.sleep,
        rng: Callable[[], float] = random.random,
        clock: Callable[[], float] = time.monotonic,
        wall_clock: Callable[[], float] = time.time,
    ) -> None:
        if type(max_attempts) is not int or not 1 <= max_attempts <= 10:
            raise ConfigurationError("max_attempts must be an integer from 1 to 10")
        self._timeout = _positive("timeout", timeout)
        self._request_deadline = (
            None if request_deadline is None else _positive("request_deadline", request_deadline)
        )
        self._upgrade_tolerance = _boolean("upgrade_tolerance", upgrade_tolerance)
        self._max_attempts = max_attempts
        self._verify = verify
        self._sleep = sleep
        self._rng = rng
        self._clock = clock
        self._wall_clock = wall_clock
        self._http = httpx.Client(
            base_url=api_base,
            headers={"Authorization": f"Bearer {api_key}"},
            follow_redirects=False,
            transport=None if transport is None else _BorrowedTransport(transport),
        )

    def close(self) -> None:
        self._http.close()

    def request[M: Model](
        self,
        method: Method,
        path: str,
        expected: type[M],
        *,
        options: RequestOptions,
        query: Mapping[str, Any] | None = None,
        body: Model | None = None,
        idempotency_key: str | None = None,
        status: int = 200,
    ) -> M:
        """Sends one logical request and returns its `expected` response, sent with `status`.

        `GET` and `POST` are retried after transport failures, `RETRYABLE_STATUSES`, and
        `409 idempotency_key_in_use`, up to `max_attempts` times within the deadline: 60 seconds
        unless given. With upgrade tolerance, failures to reach the service (transport failures
        and gateway statuses) are retried for up to 300 seconds instead, so a request outlives a
        restart; an explicit deadline is never extended.

        The deadline is checked before each attempt and sleep and between body reads, and bounds
        the timeout httpx applies to each network call (connecting, one write, one read). A call
        already blocking is not interrupted, so a request may end after its deadline.
        """
        # Building the request counts towards its deadline.
        started = self._clock()
        explicit = options.get("request_deadline")
        if explicit is None:
            explicit = self._request_deadline
        else:
            _positive("request_deadline", explicit)
        tolerance = options.get("upgrade_tolerance")
        tolerate = (
            self._upgrade_tolerance
            if tolerance is None
            else _boolean("upgrade_tolerance", tolerance)
        ) and method != "DELETE"
        if idempotency_key is None and method == "POST":
            idempotency_key = str(uuid.uuid4())
        key = None if idempotency_key is None else _idempotency_key(idempotency_key)
        # Built once: every attempt sends the same body and the same key.
        request = self._http.build_request(
            method,
            path,
            params=None
            if query is None
            else {name: value for name, value in query.items() if value is not None},
            json=None if body is None else body.to_dict(),
            headers={"Idempotency-Key": key} if key and method == "POST" else None,
        )
        deadline = started + (DEFAULT_DEADLINE if explicit is None else explicit)
        upgrade_deadline = started + (
            UPGRADE_DEADLINE if explicit is None else min(UPGRADE_DEADLINE, explicit)
        )
        attempt = 0
        failure: ApiError | TransportError = TransportError("timeout")
        while (remaining := deadline - self._clock()) > 0:
            attempt += 1
            outcome, headers = self._attempt(
                request, expected, status, timeout=min(self._timeout, remaining), upgrade=tolerate
            )
            if not isinstance(outcome, ApiError | TransportError):
                return outcome
            failure = outcome
            if method == "DELETE" or _replayed(headers) or not _transient(failure):
                break
            unreachable = tolerate and (
                isinstance(failure, TransportError) or failure.status_code in GATEWAY_STATUSES
            )
            if unreachable:
                deadline = upgrade_deadline
            elif attempt >= self._max_attempts:
                break
            backoff = INITIAL_BACKOFF * 2 ** min(attempt - 1, 10)
            delay = min(10.0 if unreachable else 5.0, backoff) * (0.5 + 0.5 * self._rng())
            minimum = _retry_after(headers, self._wall_clock())
            if minimum is not None:
                delay = max(delay, minimum)
            if self._clock() + delay >= deadline:
                break
            self._sleep(delay)
        raise failure

    def _attempt[M: Model](
        self,
        request: httpx.Request,
        expected: type[M],
        status: int,
        *,
        timeout: float,
        upgrade: bool,
    ) -> tuple[M | ApiError | TransportError, httpx.Headers]:
        """One attempt: its response, or a failure that may be retried, and the headers received.
        Raises a response that is neither."""
        response: httpx.Response | None = None
        headers = httpx.Headers()
        parsed: M | None = None
        try:
            request.extensions["timeout"] = httpx.Timeout(timeout).as_dict()
            attempt_deadline = self._clock() + timeout
            response = self._http.send(request, stream=True)
            headers = response.headers
            if not isinstance(response.stream, httpx.SyncByteStream):
                return TransportError("network"), headers
            response.stream = _DeadlineStream(response.stream, attempt_deadline, self._clock)
            try:
                response.read()
            finally:
                response.close()
            if response.status_code >= 400:
                return _api_error(response, now=self._wall_clock(), upgrade=upgrade), headers
            if response.status_code == status:
                parsed = expected.from_dict(response.json())
        except httpx.TimeoutException:
            return TransportError("timeout"), headers
        except httpx.TransportError:
            return TransportError("network"), headers
        except (AttributeError, TypeError, ValueError, KeyError):
            # Raised below, outside this exception's context, which may hold the raw body.
            pass
        status_code = None if response is None else response.status_code
        if status_code is not None and 300 <= status_code < 400:
            raise _unexpected(status_code, headers, now=self._wall_clock())
        if parsed is None:
            raise ResponseValidationError(
                "malformed response",
                status_code=status_code,
                request_id=headers.get("request-id"),
            )
        try:
            self._verify(parsed)
        except ResponseValidationError as error:
            error.status_code = status_code
            error.request_id = redact(headers.get("request-id", "")) or None
            raise
        return protect(parsed), headers


class _BorrowedTransport(httpx.BaseTransport):
    """A transport the caller gave, which stays the caller's to close."""

    def __init__(self, transport: httpx.BaseTransport) -> None:
        self._transport = transport

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        return self._transport.handle_request(request)


class _DeadlineStream(httpx.SyncByteStream):
    """A response body whose reading stops once the attempt's timeout has passed. httpx applies the
    timeout to each read only, and this checks after each, so the last one may exceed it."""

    def __init__(
        self, stream: httpx.SyncByteStream, deadline: float, clock: Callable[[], float]
    ) -> None:
        self._stream, self._deadline, self._clock = stream, deadline, clock

    def __iter__(self) -> Iterator[bytes]:
        for chunk in self._stream:
            self._check()
            yield chunk
        self._check()

    def _check(self) -> None:
        if self._clock() >= self._deadline:
            raise httpx.ReadTimeout("response body exceeded attempt deadline")

    def close(self) -> None:
        self._stream.close()


def _positive(name: str, value: float) -> float:
    if type(value) not in (int, float) or not math.isfinite(value) or value <= 0:
        raise ConfigurationError(f"{name} must be finite and positive")
    return value


def _boolean(name: str, value: bool) -> bool:
    if type(value) is not bool:
        raise ConfigurationError(f"{name} must be a boolean")
    return value


def _idempotency_key(value: str) -> str:
    """The `Idempotency-Key` header of a key: an RFC 8941 string whose content is the key."""
    if (
        not isinstance(value, str)
        or not value
        or not value.isascii()
        or any(ord(c) < 32 or ord(c) > 126 for c in value)
    ):
        raise ConfigurationError("idempotency_key must be a nonempty printable ASCII string")
    if len(value) > 255:
        raise ConfigurationError("idempotency_key must be at most 255 characters")
    return sf_string(value)


def _replayed(headers: httpx.Headers) -> bool:
    return str(headers.get("idempotent-replayed", "")).lower() == "true"


def _transient(failure: ApiError | TransportError) -> bool:
    return (
        isinstance(failure, TransportError)
        or failure.status_code in RETRYABLE_STATUSES
        or (failure.status_code == 409 and failure.code == "idempotency_key_in_use")
    )


def _api_error(response: httpx.Response, *, now: float, upgrade: bool) -> ApiError | TransportError:
    """The service's error object, read leniently: a missing or malformed field is `None`, and a
    body that is not an error object is `unexpected_response`. With upgrade tolerance, a gateway
    status without a well-formed error object did not reach the service: a transport failure,
    without exposing the gateway's body."""
    try:
        body = response.json()
    except ValueError:
        body = None
    error = body.get("error") if isinstance(body, dict) else None
    if not isinstance(error, dict):
        error = {}
    code = error.get("code")
    gateway = (
        upgrade and response.status_code in GATEWAY_STATUSES and not _replayed(response.headers)
    )
    if gateway and (
        not isinstance(code, str)
        or not isinstance(error.get("message"), str)
        or any(
            not isinstance(error.get(field), str | None) for field in ("type", "param", "doc_url")
        )
    ):
        return TransportError("network")
    if not isinstance(code, str):
        return _unexpected(response.status_code, response.headers, now=now)

    def text(field: str) -> str | None:
        value = error.get(field)
        return value if isinstance(value, str) else None

    return ApiError(
        response.status_code,
        code,
        text("message") or "",
        error_type=text("type"),
        param=text("param"),
        doc_url=text("doc_url"),
        request_id=response.headers.get("request-id"),
        retry_after=_retry_after(response.headers, now),
    )


def _unexpected(status_code: int, headers: httpx.Headers, *, now: float) -> ApiError:
    return ApiError(
        status_code,
        "unexpected_response",
        "undocumented response",
        request_id=headers.get("request-id"),
        retry_after=_retry_after(headers, now),
    )


def _retry_after(headers: httpx.Headers, now: float) -> float | None:
    """`Retry-After` in seconds from `now`, given as seconds or an HTTP date; `None` when absent
    or neither."""
    value = headers.get("retry-after")
    if value is None:
        return None
    if value.isascii() and value.isdigit():
        try:
            seconds = float(value)
        except OverflowError:
            return None
        return seconds if math.isfinite(seconds) else None
    try:
        return max(0.0, parsedate_to_datetime(value).timestamp() - now)
    except (TypeError, ValueError, OverflowError):
        return None
