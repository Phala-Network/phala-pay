"""What every resource shares: its requests, their verified responses, and paging."""

from __future__ import annotations

from collections.abc import Callable, Iterator, Mapping, Sequence
from typing import Any, Protocol
from urllib.parse import quote

from ._transport import Method, Model, RequestOptions, Transport
from ._trust import Trust
from .errors import ConfigurationError, ResponseValidationError


class _Listed(Protocol):
    @property
    def id(self) -> str: ...


class _Page(Model, Protocol):
    @property
    def data(self) -> Sequence[_Listed]: ...

    @property
    def has_more(self) -> bool: ...


class Resource:
    def __init__(self, transport: Transport, trust: Trust) -> None:
        self._transport = transport
        self._trust = trust

    def _request[M: Model](
        self,
        method: Method,
        path: str,
        expected: type[M],
        options: RequestOptions,
        *,
        query: Mapping[str, Any] | None = None,
        body: Model | None = None,
        idempotency_key: str | None = None,
        status: int = 200,
    ) -> M:
        """Sends one request and returns its response, any address to pay recomputed."""
        _check_options(options)
        response = self._transport.request(
            method,
            path,
            expected,
            options=options,
            query=query,
            body=body,
            idempotency_key=idempotency_key,
            status=status,
        )
        self._trust.verify_addresses(response)
        return response

    def _page(
        self, path: str, expected: type[_Page], options: RequestOptions, query: Mapping[str, Any]
    ) -> dict[str, Any]:
        """One page of a list, whose `query` holds its `limit` and `starting_after`, checked to
        be one the next page can follow."""
        limit = query["limit"]
        if type(limit) is not int or not 1 <= limit <= 100:
            raise ConfigurationError("limit must be an integer from 1 to 100")
        page = self._request("GET", path, expected, options, query=query)
        if type(page.has_more) is not bool or not isinstance(page.data, list):
            raise ResponseValidationError("malformed list page")
        if page.has_more and not page.data:
            raise ResponseValidationError("empty continuing page")
        ids = [item.id for item in page.data]
        if any(not isinstance(cursor, str) or not cursor for cursor in ids):
            raise ResponseValidationError("invalid page cursor")
        if len(set(ids)) != len(ids) or query["starting_after"] in ids:
            raise ResponseValidationError("repeated page cursor")
        for item in page.data:
            self._trust.verify_addresses(item)
        return {"data": page.data, "has_more": page.has_more}


def _iterate(
    page: Callable[..., dict[str, Any]],
    starting_after: str | None,
    options: RequestOptions,
    **filters: Any,
) -> Iterator[Any]:
    """Every item of every page from `starting_after`, fetched as it is reached. Unknown options
    are refused here, before the first page."""
    _check_options(options)
    return _follow(lambda cursor: page(starting_after=cursor, **filters, **options), starting_after)


def _follow(page: Callable[[str | None], dict[str, Any]], cursor: str | None) -> Iterator[Any]:
    seen = set() if cursor is None else {cursor}
    while True:
        listed = page(cursor)
        ids = {item.id for item in listed["data"]}
        if seen & ids:
            raise ResponseValidationError("repeated page cursor")
        seen |= ids
        yield from listed["data"]
        if not listed["has_more"]:
            return
        cursor = listed["data"][-1].id


def _check_options(options: RequestOptions) -> None:
    for name in options:
        if name not in RequestOptions.__optional_keys__:
            raise TypeError(f"unexpected keyword argument {name!r}")


def _segment(value: str) -> str:
    """An id as one path segment."""
    return quote(str(value), safe="")
