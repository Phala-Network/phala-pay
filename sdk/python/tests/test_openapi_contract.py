"""The resources against the API's OpenAPI document: each sends one of its operations with the
parameters, body, response, and status the document gives it, and together they cover it."""

from __future__ import annotations

import inspect
import json
import re
from pathlib import Path
from typing import Any

import httpx
import pytest

from phala_pay._resource import Resource
from phala_pay._transport import Transport

from ._support import pay

SPEC = json.loads(
    (Path(__file__).resolve().parents[3] / "crates/topup/openapi.json").read_text(encoding="utf-8")
)
ID = "id_1"
# The deployment's own evidence, which the dstack verifier reads.
NOT_COVERED = {("GET", "/v1/attestation/info")}
# Query parameters left out on purpose: the browser's credential, and paging backwards.
NOT_SENT = {"client_secret", "ending_before"}
ARGUMENTS: dict[str, Any] = {
    "nonce": b"\x01",
    "expires_in": 60,
    "chains": [],
    "limit": 7,
    "delivery_success": False,
    "metadata": {"order": "1"},
    "disabled": True,
}


class _SentError(Exception):
    """Carries one request out of the resource that made it."""


def _record(_: Transport, method: str, path: str, expected: type, **request: Any) -> None:
    raise _SentError(method, path, expected, request)


def _operations() -> dict[tuple[str, str], dict[str, Any]]:
    return {
        (verb.upper(), path): operation
        for path, verbs in SPEC["paths"].items()
        for verb, operation in verbs.items()
        if verb in {"get", "post", "delete"}
    }


def _call(method: Any) -> tuple[str, str, type, dict[str, Any]]:
    """The one request `method` makes when it is given every parameter it has."""
    arguments = {
        name: ARGUMENTS.get(name, [ID] if name in LISTS else 1 if name in NUMBERS else ID)
        for name, parameter in inspect.signature(method).parameters.items()
        if parameter.kind is not inspect.Parameter.VAR_KEYWORD
    }
    with pytest.raises(_SentError) as sent:
        method(**arguments)
    return sent.value.args


LISTS = {"expand", "types", "permissions", "enabled_events"}
NUMBERS = {
    "amount",
    "amount_atomic",
    "chain_id",
    "created_gt",
    "created_gte",
    "created_lt",
    "created_lte",
    "quote_creations_per_customer_per_minute",
    "receipt_log_index",
}


def _schemas(content: dict[str, Any]) -> set[str]:
    """The schema of a body, and its variants when it is one of several."""
    name = str(content["application/json"]["schema"]["$ref"]).rpartition("/")[2]
    variants = SPEC["components"]["schemas"][name].get("oneOf", [])
    return {name} | {str(variant["$ref"]).rpartition("/")[2] for variant in variants}


def test_every_method_sends_its_operation_as_the_document_describes_it(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(Transport, "request", _record)
    operations = _operations()
    covered = set()
    with pay(lambda _: httpx.Response(500)) as client:
        resources = [value for value in vars(client).values() if isinstance(value, Resource)]
        for resource in resources:
            for name, method in inspect.getmembers(resource, inspect.ismethod):
                # `list` follows `list_page`, and `set_eoa` makes two of the others' requests.
                if name.startswith("_") or name in {"list", "set_eoa"}:
                    continue
                verb, path, expected, request = _call(method)
                template = path.replace(f"/{ID}", "/{id}")
                where = f"{type(resource).__name__}.{name}"
                operation = operations[verb, template]
                covered.add((verb, template))

                documented = {
                    parameter["name"]
                    for parameter in operation.get("parameters", [])
                    if parameter["in"] == "query"
                }
                assert set(request["query"] or {}) == documented - NOT_SENT, where

                success = {
                    status: response
                    for status, response in operation["responses"].items()
                    if re.fullmatch(r"2\d\d", status)
                }
                assert list(success) == [str(request["status"])], where
                (response,) = success.values()
                assert expected.__name__ in _schemas(response["content"]), where

                body = request["body"]
                if "requestBody" in operation:
                    schema = type(body).__name__
                    assert {schema} == _schemas(operation["requestBody"]["content"]), where
                    properties = SPEC["components"]["schemas"][schema]["properties"]
                    assert set(body.to_dict()) == set(properties), where
                else:
                    assert body is None, where
    assert covered == set(operations) - NOT_COVERED
