"""The request path every `TopupClient` operation runs on: one retry loop with its deadlines and
idempotency, the errors it raises, and the check of every response's account and mode."""

from __future__ import annotations

import math
import random
import time
import uuid
from collections.abc import Callable, Iterator, Mapping
from email.utils import parsedate_to_datetime
from typing import Any, Literal, Self, TypeVar

import httpx

from topup_client import AuthenticatedClient
from topup_client.models import (
    AccountObject,
    Deposit,
    DepositAddress,
    MetadataClear,
    MetadataParamType0,
    Quote,
)
from topup_client.types import UNSET, Response, Unset

from ._origin import normalize_origin
from ._secrets import Secret, protect, redact
from ._transport import REQUEST_STATE, BorrowedTransport, HTTPClient, RequestState
from .errors import (
    ApiError,
    ConfigurationError,
    ResponseValidationError,
    TransportError,
)
from .signing import sf_string

T = TypeVar("T")

# A `POST` retried with its `Idempotency-Key` after a `500` gets the saved `500` back, marked
# `Idempotent-Replayed`, which is not retried again.
RETRYABLE_STATUSES = frozenset({429, 500, 502, 503, 504})

API_KEY_PREFIXES = ("ppay_sk_test_", "ppay_sk_live_", "ppay_rk_test_", "ppay_rk_live_")
LIVE_KEY_PREFIXES = ("ppay_sk_live_", "ppay_rk_live_")

Metadata = Mapping[str, str] | Literal[""]
"""A `metadata` parameter: string pairs, where `""` unsets a key, or `""` to unset every key."""


def _paginate(
    page: Callable[[str | None], dict[str, Any]], starting_after: str | None
) -> Iterator[Any]:
    seen: set[str] = set()
    if starting_after is not None:
        seen.add(starting_after)
    while True:
        listed = page(starting_after)
        ids = {item.id for item in listed["data"]}
        if seen.intersection(ids):
            raise ResponseValidationError("repeated page cursor")
        seen.update(ids)
        yield from listed["data"]
        if not listed["has_more"]:
            return
        starting_after = listed["data"][-1].id


class ClientCore:
    """Construction and the retry loop; `TopupClient` adds the operations and address checks."""

    def __init__(
        self,
        base_url: str,
        api_key: str,
        *,
        account: str | None = None,
        forwarder: tuple[str, str] | None = None,
        treasuries: Mapping[int, str] | None = None,
        timeout: float = 15.0,
        max_attempts: int = 4,
        request_deadline: float | None = None,
        upgrade_tolerance: bool = False,
        initial_backoff: float = 0.5,
        transport: httpx.BaseTransport | None = None,
        sleep: Callable[[float], None] = time.sleep,
        rng: Callable[[], float] = random.random,
        clock: Callable[[], float] = time.monotonic,
        wall_clock: Callable[[], float] = time.time,
    ) -> None:
        if type(max_attempts) is not int or not 1 <= max_attempts <= 10:
            raise ConfigurationError("max_attempts must be an integer from 1 to 10")
        for name, value in (
            ("timeout", timeout),
            ("request_deadline", 60.0 if request_deadline is None else request_deadline),
            ("initial_backoff", initial_backoff),
        ):
            if type(value) not in (int, float) or not math.isfinite(value) or value <= 0:
                raise ConfigurationError(f"{name} must be finite and positive")
        if not api_key.startswith(API_KEY_PREFIXES):
            raise ValueError(
                "an API key is a secret key, ppay_sk_test_… or ppay_sk_live_…, or a restricted "
                "key, ppay_rk_test_… or ppay_rk_live_…"
            )
        if treasuries is not None and forwarder is None:
            raise ValueError("pinning treasuries needs the forwarder to recompute addresses")
        self.livemode = api_key.startswith(LIVE_KEY_PREFIXES)
        """Whether the key is a live key, which requires every address pin."""
        self._account = account
        self._account_pinned = account is not None
        self.forwarder = forwarder
        self.treasuries = None if treasuries is None else dict(treasuries)
        if type(upgrade_tolerance) is not bool:
            raise ConfigurationError("upgrade_tolerance must be a boolean")
        self._upgrade_tolerance = upgrade_tolerance
        self._request_deadline = request_deadline
        self._max_attempts = max_attempts
        self._initial_backoff = initial_backoff
        self._sleep = sleep
        self._rng = rng
        self._clock = clock
        self._wall_clock = wall_clock
        base_url = normalize_origin(base_url, test=not self.livemode)
        http = HTTPClient(
            attempt_timeout=timeout,
            clock=clock,
            key_factory=_idempotency_key,
            on_response=_raise_error_response,
            base_url=base_url,
            headers={"Authorization": Secret(f"Bearer {api_key}")},
            timeout=timeout,
            follow_redirects=False,
            transport=BorrowedTransport(transport) if transport is not None else None,
        )
        self._client = AuthenticatedClient(
            base_url=base_url, token=Secret(api_key), raise_on_unexpected_status=False
        ).set_httpx_client(http)

    def close(self) -> None:
        """Closes the underlying connection pool."""
        self._client.get_httpx_client().close()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def _call(
        self,
        operation: Callable[[], Response[Any]],
        expected: type[T],
        *,
        retryable: bool = True,
        expected_status: int = 200,
        idempotency_key: str | None = None,
        request_deadline: float | None = None,
        upgrade_tolerance: bool | None = None,
    ) -> T:
        explicit_deadline = self._request_deadline if request_deadline is None else request_deadline
        budget = 60.0 if explicit_deadline is None else explicit_deadline
        if upgrade_tolerance is not None and type(upgrade_tolerance) is not bool:
            raise ConfigurationError("upgrade_tolerance must be a boolean")
        tolerate = self._upgrade_tolerance if upgrade_tolerance is None else upgrade_tolerance
        if type(budget) not in (int, float) or not math.isfinite(budget) or budget <= 0:
            raise ConfigurationError("request_deadline must be finite and positive")
        if idempotency_key is not None:
            _idempotency_key(idempotency_key)
        started = self._clock()
        # Explicit deadlines are hard limits; the upgrade budget starts with the logical request.
        upgrade_budget = 300.0 if explicit_deadline is None else min(300.0, explicit_deadline)
        state = RequestState(
            started + budget,
            idempotency_key,
            upgrade_deadline=started + upgrade_budget if tolerate else None,
        )
        token = REQUEST_STATE.set(state)
        try:
            return self._perform(operation, expected, state, retryable, expected_status)
        finally:
            REQUEST_STATE.reset(token)

    def _perform(  # noqa: PLR0912, PLR0915
        self,
        operation: Callable[[], Response[Any]],
        expected: type[T],
        state: RequestState,
        retryable: bool,
        expected_status: int,
    ) -> T:
        attempt = 0
        failure: ApiError | TransportError | ResponseValidationError = TransportError("timeout")
        while True:
            if self._clock() >= state.deadline:
                raise failure
            attempt += 1
            state.response = None
            try:
                response = operation()
            except ConfigurationError:
                raise
            except TransportError as error:
                failure = error
            except httpx.TimeoutException:
                failure = TransportError("timeout")
            except httpx.TransportError:
                failure = TransportError("network")
            except _ErrorResponseError as error:
                failure = _api_error(error.response, now=self._wall_clock())
            except (AttributeError, TypeError, ValueError, KeyError):
                raw = state.response
                failure = ResponseValidationError(
                    "malformed response",
                    status_code=None if raw is None else raw.status_code,
                    request_id=None if raw is None else raw.headers.get("request-id"),
                )
                # Raise outside the decoder exception context; it may contain a raw body.
            else:
                parsed = response.parsed
                if response.status_code == expected_status and isinstance(parsed, expected):
                    try:
                        self._verify_identity(parsed)
                    except ResponseValidationError as validation:
                        validation.status_code = response.status_code
                        validation.request_id = (
                            redact(response.headers.get("request-id", "")) or None
                        )
                        raise
                    return protect(parsed)
                if 300 <= response.status_code < 400:
                    raise _unexpected(response.status_code, response.headers)
                raise ResponseValidationError(
                    "malformed response",
                    status_code=response.status_code,
                    request_id=response.headers.get("request-id"),
                )
            if isinstance(failure, ResponseValidationError):
                raise failure
            method = state.request.method if state.request is not None else "GET"
            raw = state.response
            replayed = (
                raw is not None and raw.headers.get("idempotent-replayed", "").lower() == "true"
            )
            can_retry = retryable and method in {"GET", "POST"} and not replayed
            if isinstance(failure, ApiError):
                can_retry = can_retry and (
                    failure.status_code in RETRYABLE_STATUSES
                    or (failure.status_code == 409 and failure.code == "idempotency_key_in_use")
                )
            upgrade_failure = (
                can_retry
                and state.upgrade_deadline is not None
                and (
                    isinstance(failure, TransportError)
                    or (isinstance(failure, ApiError) and failure.status_code in {502, 503, 504})
                )
            )
            if upgrade_failure and state.upgrade_deadline is not None:
                state.deadline = state.upgrade_deadline
            if not can_retry or (not upgrade_failure and attempt >= self._max_attempts):
                raise failure
            delay = min(
                10.0 if upgrade_failure else 5.0, self._initial_backoff * 2 ** min(attempt - 1, 10)
            )
            delay *= 0.5 + 0.5 * self._rng()
            minimum = (
                _seconds(raw.headers.get("retry-after"), now=self._wall_clock()) if raw else None
            )
            if minimum is not None:
                delay = max(delay, minimum)
            if self._clock() + delay >= state.deadline:
                raise failure
            self._sleep(delay)

    def _verify_identity(self, value: Any) -> None:
        if isinstance(value, Quote | Deposit | DepositAddress):
            for name in ("id", "status", "client_reference_id"):
                if not isinstance(getattr(value, name), str):
                    raise ResponseValidationError("malformed response resource")
        if hasattr(value, "livemode") and (
            type(value.livemode) is not bool or value.livemode != self.livemode
        ):
            raise ResponseValidationError("response mode does not match client")
        if isinstance(value, AccountObject) and self._account_pinned and value.id != self._account:
            raise ResponseValidationError("response account does not match pins")
        if self._account_pinned and hasattr(value, "account") and value.account != self._account:
            raise ResponseValidationError("response account does not match pins")
        if hasattr(value, "data") and isinstance(value.data, list):
            for item in value.data:
                self._verify_identity(item)
        if (
            isinstance(value, Quote | Deposit)
            and type(value.amount) is not int
            and value.amount is not None
        ):
            raise ResponseValidationError("invalid response amount")


class _ErrorResponseError(Exception):
    """Carries an error response past the generated client, which parses only the bodies the
    OpenAPI document describes."""

    def __init__(self, response: httpx.Response) -> None:
        super().__init__(response.status_code)
        self.response = response


def _raise_error_response(response: httpx.Response) -> None:
    """Raises on every error status before the generated client parses the body, so an error
    body is classified by the single retry loop instead of the generated decoder. Gateway
    bodies become transport failures in upgrade mode; other errors keep legacy parsing."""
    if response.status_code >= 400:
        response.read()
        raise _ErrorResponseError(response)


def _idempotency_key(key: str | None) -> str:
    """One `Idempotency-Key` for every attempt of a request, generated unless given."""
    # The IETF Idempotency-Key header is an RFC 8941 string; the key is its content.
    value = str(uuid.uuid4()) if key is None else key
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


def _check_limit(limit: int) -> None:
    if not isinstance(limit, int) or isinstance(limit, bool) or not 1 <= limit <= 100:
        raise ConfigurationError("limit must be an integer from 1 to 100")


def _unset[V](value: V | None) -> V | Unset:
    return UNSET if value is None else value


def _metadata(metadata: Metadata | None) -> MetadataParamType0 | MetadataClear | Unset:
    if metadata is None:
        return UNSET
    if isinstance(metadata, str):
        if metadata:
            raise ValueError('metadata is a mapping of strings, or "" to unset every key')
        return ""
    return MetadataParamType0.from_dict(dict(metadata))


def _api_error(response: httpx.Response, *, now: float | None = None) -> ApiError | TransportError:
    """The service's error object, read leniently: a missing or malformed field is `None`, and a
    body that is not an error object is `unexpected_response`. In upgrade mode, malformed
    gateway errors are transport failures without exposing the gateway's body."""
    try:
        body = response.json()
    except ValueError:
        body = None
    error = body.get("error") if isinstance(body, dict) else None
    state = REQUEST_STATE.get()
    gateway_failure = (
        state is not None
        and state.upgrade_deadline is not None
        and state.request is not None
        and state.request.method in {"GET", "POST"}
        and response.status_code in {502, 503, 504}
        and response.headers.get("idempotent-replayed", "").lower() != "true"
    )
    if gateway_failure and (
        not isinstance(error, dict)
        or not isinstance(error.get("code"), str)
        or not isinstance(error.get("message"), str)
        or any(
            error.get(field) is not None and not isinstance(error[field], str)
            for field in ("type", "param", "doc_url")
        )
    ):
        return TransportError("network")
    if not isinstance(error, dict) or not isinstance(error.get("code"), str):
        return _unexpected(response.status_code, response.headers, now=now)

    def text(key: str) -> str | None:
        value = error.get(key)
        return value if isinstance(value, str) else None

    return ApiError(
        response.status_code,
        error["code"],
        text("message") or "",
        error_type=text("type"),
        param=text("param"),
        doc_url=text("doc_url"),
        request_id=response.headers.get("request-id"),
        retry_after=_seconds(response.headers.get("retry-after"), now=now),
    )


def _unexpected(
    status_code: int, headers: Mapping[str, str], *, now: float | None = None
) -> ApiError:
    return ApiError(
        status_code,
        "unexpected_response",
        "undocumented response",
        request_id=headers.get("request-id"),
        retry_after=_seconds(headers.get("retry-after"), now=now),
    )


def _seconds(value: str | None, *, now: float | None = None) -> float | None:
    """A `Retry-After` of delay seconds; `None` when absent or not a number of seconds."""
    if value is None:
        return None
    if value.isascii() and value.isdigit():
        try:
            seconds = float(value)
        except OverflowError:
            return None
        return seconds if math.isfinite(seconds) else None
    try:
        return max(
            0.0, parsedate_to_datetime(value).timestamp() - (time.time() if now is None else now)
        )
    except (TypeError, ValueError, OverflowError):
        return None
