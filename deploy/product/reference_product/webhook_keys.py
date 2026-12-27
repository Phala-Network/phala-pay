"""Pins the account's webhook keys from attestation or configuration."""

from __future__ import annotations

import logging
import secrets
import threading
import time

import httpx

from topup_client.models import AttestationResponse
from topup_sdk import load_webhook_public_key, verify_attestation_binding

from .config import MissingProductKeyError, ProductConfig
from .fulfillment import PinnedKeys, TransientError

LOG = logging.getLogger(__name__)


def pin_webhook_keys(config: ProductConfig, *, wait_s: float = 0) -> PinnedKeys:
    """Returns the account's webhook keys in the API key's mode, from attestation evidence bound
    to a fresh nonce and fetched with the product's API key.

    `verify_attestation_binding` checks that the report data binds the nonce, the account, the
    mode, and the keys. Production integrators must also verify the TDX quote with the dstack
    verifier and then pin the keys in configuration. Test mode may fetch keys after checking the
    report-data binding. While the service is unreachable this retries for up to `wait_s` seconds;
    without the API key it raises `MissingProductKeyError`.
    """
    livemode = config.livemode()
    if config.webhook_public_keys:
        return PinnedKeys(
            livemode,
            [load_webhook_public_key(key) for key in config.webhook_public_keys],
        )
    if livemode:
        raise MissingProductKeyError(
            "live mode requires pre-verified webhook_public_keys; refusing unpinned attestation"
        )
    deadline = time.monotonic() + wait_s
    while True:
        nonce = secrets.token_bytes(32)
        try:
            response = httpx.get(
                config.service_url.rstrip("/") + "/v1/attestation",
                params={"nonce": nonce.hex()},
                headers={"Authorization": f"Bearer {config.api_key()}"},
                timeout=30,
            )
            response.raise_for_status()
            evidence = AttestationResponse.from_dict(response.json())
            break
        except (httpx.HTTPError, ValueError, KeyError, TypeError) as error:
            if time.monotonic() >= deadline:
                raise TransientError("the service's attestation is unavailable") from error
            LOG.warning(
                "waiting for %s/v1/attestation: %s",
                config.service_url,
                type(error).__name__,
            )
            time.sleep(5)
    keys = verify_attestation_binding(
        evidence, nonce, expected_account=config.account, expected_livemode=livemode
    )
    LOG.warning("pinned webhook keys from attestation; verify the quote before production")
    return PinnedKeys(livemode, keys)


class WebhookKeys:
    """Pins the account's webhook keys once, on first use, so the product starts before its API
    key is configured (a CVM before its secrets are sealed)."""

    def __init__(self, config: ProductConfig) -> None:
        self._config = config
        self._lock = threading.Lock()
        self._pinned: PinnedKeys | None = None
        self._retry_after = 0.0

    def __call__(self, *, wait_s: float = 0) -> PinnedKeys:
        with self._lock:
            if self._pinned is None:
                if time.monotonic() < self._retry_after:
                    raise TransientError("the service's attestation is unavailable")
                try:
                    self._pinned = pin_webhook_keys(self._config, wait_s=wait_s)
                except TransientError:
                    self._retry_after = time.monotonic() + 30
                    raise
            return self._pinned
