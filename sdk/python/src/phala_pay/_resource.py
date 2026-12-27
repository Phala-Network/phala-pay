"""What every `PhalaPay` resource shares: its client, its request options, and its paging."""

from __future__ import annotations

from collections.abc import Callable, Iterator
from typing import Any, TypedDict

from topup_sdk import TopupClient
from topup_sdk._core import _paginate


class RequestOptions(TypedDict, total=False):
    request_deadline: float | None
    upgrade_tolerance: bool | None


def _request_options(options: RequestOptions) -> RequestOptions:
    for key in options:
        if key not in RequestOptions.__optional_keys__:
            raise TypeError(f"unexpected keyword argument {key!r}")
    return options


def _iterate(
    page_fn: Callable[..., dict[str, Any]], starting_after: str | None, **filters: Any
) -> Iterator[Any]:
    return _paginate(lambda cursor: page_fn(starting_after=cursor, **filters), starting_after)


class Resource:
    def __init__(self, client: TopupClient) -> None:
        self._client = client
