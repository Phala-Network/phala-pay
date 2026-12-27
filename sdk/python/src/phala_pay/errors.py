"""Every exception the SDK raises, under `PhalaPayError`."""

from __future__ import annotations

from ._generated.models.known_error_code import KnownErrorCode
from ._secrets import redact

# Generated known values plus forward-compatible unknown service codes.
ApiErrorCode = KnownErrorCode | str


class PhalaPayError(Exception):
    """Base class for SDK failures."""

    def __init__(self, message: str = "SDK failure") -> None:
        super().__init__(redact(message))


class SignatureError(PhalaPayError):
    """An inbound request or webhook failed signature verification."""


class AttestationError(PhalaPayError):
    """An attestation response does not bind the keys it reports."""


class AddressMismatchError(PhalaPayError):
    """The service returned an address the product cannot derive from its pinned forwarder."""


class ApiError(PhalaPayError):
    """The service answered with a documented error object or an unexpected status.

    `error_type` is `invalid_request_error`, `idempotency_error`, or `api_error`; `param` names the
    request parameter the error is about, when there is one; `doc_url` documents `code`;
    `request_id` is the response's `Request-Id`, to quote to support; `retry_after` is the
    seconds a `429` asked to wait (`Retry-After`).
    """

    def __init__(
        self,
        status_code: int,
        code: ApiErrorCode,
        message: str,
        *,
        error_type: str | None = None,
        param: str | None = None,
        doc_url: str | None = None,
        request_id: str | None = None,
        retry_after: float | None = None,
    ) -> None:
        safe_message = redact(message)
        code = redact(code)
        request_id = None if request_id is None else redact(request_id)
        suffix = f" (request {request_id})" if request_id else ""
        super().__init__(f"{status_code} {code}: {safe_message}{suffix}")
        self.status_code = status_code
        self.code = code
        self.message = safe_message
        self.error_type = None if error_type is None else redact(error_type)
        self.param = None if param is None else redact(param)
        self.doc_url = None if doc_url is None else redact(doc_url)
        self.request_id = request_id
        self.retry_after = retry_after


class TransportError(PhalaPayError):
    """No usable response arrived; `code` is `timeout` or `network`."""

    def __init__(self, code: str, message: str = "transport failure") -> None:
        self.code = code
        super().__init__(message)


class ResponseValidationError(PhalaPayError):
    """A response, or an object given back to the SDK, is not what the API documents."""

    def __init__(
        self,
        message: str = "malformed response",
        *,
        status_code: int | None = None,
        request_id: str | None = None,
    ) -> None:
        super().__init__(message)
        self.status_code = status_code
        self.request_id = None if request_id is None else redact(request_id)


class ConfigurationError(PhalaPayError, ValueError):
    """An option or credential is invalid; nothing was sent."""


class LedgerSnapshotError(PhalaPayError):
    """A deposit snapshot is malformed or contradicts the stored one."""
