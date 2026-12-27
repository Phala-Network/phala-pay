"""Business consistency after a restore, in the controlled drill (deploy/runbooks/restore.md).

A test-mode account whose key revocation, deposit address rotations, treasury change, quote, and
delivered events happen after the last archived WAL, so the restore loses them. Its merchant is the
reference product (deploy/product), whose ledger survives the loss: the operator brings back what
the restore lost from the records the product exports, not from records the drill makes up.

No service runs on the source, since `topup run` checks every route's contracts before it starts, so
`Merchant.lose_changes` signs and delivers the events as the service's delivery worker does, and
`Merchant.reconcile` is the operator's work on the frozen replacement.
"""

from __future__ import annotations

import hmac
import json
import secrets
import time
import uuid
import zlib
from collections.abc import Mapping
from typing import Any

from .stack import Ed25519Key, Stack, require, wait_for

ACCOUNT_UUID = "66666666-6666-6666-6666-666666666666"
ACCOUNT = "acct_66666666666666666666666666666666"
CUSTOMER = "restore-drill-da"
CHAIN = 11155111

# Treasury A is in force in the backup, and its change to B is pending with its time-lock ended. B
# applies, replacing A, after the last archived WAL.
TREASURY_A = "0x0000000000000000000000000000000000007ea6"
TREASURY_A_ID = "trs_77777777777777777777777777777773"
TREASURY_B = "0x0000000000000000000000000000000000007ea7"
TREASURY_B_ID = "trs_77777777777777777777777777777775"

# The customer's deposit addresses by version, from the address formula (docs/design/multi-tenant.md
# §5a) for this account, customer, factory (chains.py), and treasury: 1 and 2 over A, 3 over B. The
# backup holds version 1 only.
SALTS = {
    1: "0x5364d14f27c908c6861df22196c51b7b693306887fa5984420aeaf04b35527f1",
    2: "0xb284965b0e0bc5759251ed751eee59732336798de341530456cbb3c57373f457",
    3: "0x022d0f0b136e5721ff46ee4522a0b741609049f8f67b9345f2c6cb368368942d",
}
ADDRESSES = {
    1: "0xcac987989e30d486588c3fcdd059ce71168a8c64",
    2: "0xfbf725ff86da685728ec7275c9fc155b4443ea35",
    3: "0x2ab8636aa082933ff69e28dcb938ca8dc8fae00b",
}
ADDRESS_IDS = {
    2: "da_99999999999999999999999999999992",
    3: "da_99999999999999999999999999999993",
}
# A quote created after the backup, on the version 3 address.
QUOTE_ID = "qt_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

# Deposits to the version 2 address and their events, by their deterministic ids (receipt position
# 0): one credited; one rejected as unsupported, never valued, then reversed; and one credited,
# reversed by a reorganization, and recorded again as the successor that replaces it.
CREDITED = "e2facb38-9b5c-57c6-9f75-01e57d34b8d5"
CREDITED_EVENT = "c371cbc5-44c4-5e44-a795-6242ab4606d9"
UNVALUED = "bcd5eacf-3542-5175-9502-cbbf70ec9baa"
UNVALUED_EVENT = "evt_40c4dfa74e6053a494d88c8fb32cacf3"
REORGED = "dd1da4cd-1092-5496-8382-ca14b8734919"
REORGED_EVENT = "evt_9760e10d32995d689263ea3c4de08055"
SUCCESSOR = "5e0d5b86-cde2-5a86-885b-a4d8122337ae"
SUCCESSOR_EVENT = "evt_80ee71be371554f0b955be8bacabd517"
PHA = "0x8f40e7e99678f44c88158f049e62817580ab113b"
PAYER = "0x00000000000000000000000000000000000000f7"

LOST_KEY_REVOKED = """SELECT revoked_at IS NOT NULL FROM api_keys
    WHERE id = '77777777-7777-7777-7777-777777777772'"""

Json = dict[str, Any]


def public_id(prefix: str, value: str) -> str:
    return f"{prefix}_{uuid.UUID(value).hex}"


def new_api_key() -> str:
    """A well-formed test-mode secret key (crates/topup/src/api_keys.rs): 43 random base62
    characters and the base62 CRC-32 of everything before the checksum."""
    alphabet = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
    body = "ppay_sk_test_" + "".join(secrets.choice(alphabet) for _ in range(43))
    value, checksum = zlib.crc32(body.encode()), ""
    for _ in range(6):
        value, digit = divmod(value, 62)
        checksum = alphabet[digit] + checksum
    return body + checksum


def client_secret(key: bytes, object_id: str) -> str:
    """A client secret of the account's object under the service's derived key
    (crates/topup/src/client_secret.rs): `{id}_secret_{nonce}{tag}`, the nonce 8 random bytes and
    their owner tag."""
    nonce = secrets.token_hex(8)
    subkey = hmac.digest(key, b"client-secret/owner/v1", "sha256")
    owner = f"owner:{ACCOUNT}:{object_id}:{nonce}"
    signed = (
        f"{object_id}_secret_{nonce}" + hmac.digest(subkey, owner.encode(), "sha256").hex()[:16]
    )
    return signed + hmac.digest(key, signed.encode(), "sha256").hex()[:32]


def event(kind: str, event_id: str, created: int, data: Json) -> Json:
    """A test-mode event of the account, as the service renders it."""
    return {
        "id": event_id,
        "object": "event",
        "account": ACCOUNT,
        "livemode": False,
        "type": kind,
        "created": created,
        "actor": "system",
        "request": None,
        "data": data,
    }


def treasury(
    object_id: str, address: str, status: str, effective: int, replaced: int | None
) -> Json:
    return {
        "id": object_id,
        "object": "treasury",
        "livemode": False,
        "chain_id": CHAIN,
        "address": address,
        "kind": "eoa",
        "status": status,
        "effective_at": effective,
        "created": effective,
        "replaced_at": replaced,
        "canceled_at": None,
        "cancellation_reason": None,
        "crediting_paused": False,
        "crediting_paused_by": [],
    }


def deposit(deposit_id: str, tx_byte: str, revision: int, **fields: object) -> Json:
    """A deposit snapshot to the version 2 address, in transaction 0x`tx_byte`…, with `fields` over
    a credited one's."""
    return {
        "id": public_id("dep", deposit_id),
        "object": "deposit",
        "livemode": False,
        "client_reference_id": CUSTOMER,
        "quote": None,
        "deposit_address": ADDRESS_IDS[2],
        "status": "credited",
        "rejection_reason": None,
        "final": False,
        "swept": False,
        "chain_id": CHAIN,
        "asset": "pha",
        "asset_contract": PHA,
        "address": ADDRESSES[2],
        "from_address": PAYER,
        "tx_hash": "0x" + tx_byte * 32,
        "log_index": 0,
        "receipt_log_index": 0,
        "revision": revision,
        "block_number": 200,
        "block_hash": "0x" + "2b" * 32,
        "block_time": 1790000100,
        "amount_atomic": "4000000000000000000",
        "amount": 100,
        "currency": "usd",
        "exchange_rate": "0.25000000",
        "price_source": "spot",
        "valued_at": 1790000110,
        "amount_refunded": 0,
        "amount_reversed": 0,
        "replaces": None,
        "replaced_by": None,
        "metadata": {},
        "created": 1790000100,
        **fields,
    }


# deposit.credited, which the source records before it is lost: the older, smaller snapshot.
CREDITED_DEPOSIT: Json = {
    "id": public_id("dep", CREDITED),
    "object": "deposit",
    "livemode": False,
    "client_reference_id": CUSTOMER,
    "deposit_address": ADDRESS_IDS[2],
    "status": "credited",
    "chain_id": CHAIN,
    "address": ADDRESSES[2],
    "tx_hash": "0x" + "5a" * 32,
    "asset_contract": PHA,
    "from_address": PAYER,
    "receipt_log_index": 0,
    "revision": 0,
    "log_index": 0,
    "block_number": 199,
    "block_hash": "0x" + "1a" * 32,
    "block_time": 1789999990,
    "replaces": None,
    "replaced_by": None,
    "created": 1789999995,
    "metadata": {},
    "amount_atomic": "1000000000000000000",
    "amount": 25,
    "currency": "usd",
    "exchange_rate": "0.25000000",
    "price_source": "spot",
    "valued_at": 1790000000,
}


def reason(record: Json, why: str) -> Json:
    """An exported record as the operator's admin request: with the reason it was exported
    without."""
    return {**record, "reason": f"restore drill: {why}"}


def only(records: list[Json], **match: object) -> Json:
    """The one record with these fields."""
    found = [r for r in records if all(r.get(name) == value for name, value in match.items())]
    require(
        len(found) == 1, f"expected one record with {match}, got {len(found)} of {len(records)}"
    )
    return found[0]


def tampered(delivery: Json, change: Any) -> Json:
    """A delivery whose body `change` edits after it was signed."""
    body = json.loads(delivery["body"])
    change(body)
    return {**delivery, "body": json.dumps(body, separators=(",", ":"))}


class Merchant:
    def __init__(self, stack: Stack) -> None:
        self.stack = stack
        self.kept_key, self.lost_key = new_api_key(), new_api_key()
        self.driver = Ed25519Key(stack.work, "driver")
        # Set by `lose_changes`: when B applied, and the deliveries of deposit.credited and of A's
        # treasury.updated.
        self.treasury_applied_at = 0
        self.credited_delivery: Json = {}
        self.replaced_delivery: Json = {}

    def python(self, *arguments: str, stdin: str = "") -> str:
        """Runs the product's Python in its container, as its service user, with its ledger."""
        return self.stack.exec("product", "/opt/venv/bin/python", *arguments, stdin=stdin)

    # Before the backup

    def start(self) -> None:
        """Creates the account, and starts its product with the account's webhook key pinned (a
        merchant pins it from attestation, which nothing serves here yet)."""
        self.stack.sql_file(
            "merchant.sql",
            account=ACCOUNT_UUID,
            treasury=TREASURY_A,
            treasury_v2=TREASURY_B,
            kept=self.kept_key,
            lost=self.lost_key,
            salt=SALTS[1],
            address=ADDRESSES[1],
        )
        self.webhook_key = Ed25519Key(
            self.stack.work,
            "webhook",
            # The account's test-mode webhook key, version 1 (crates/core/src/signer.rs).
            self.stack.derived_key(f"settlement/{ACCOUNT}/test/v1"),
        )
        self.stack.env |= {
            "TOPUP_DRILL_ACCOUNT": ACCOUNT,
            "TOPUP_DRILL_TREASURY": TREASURY_A,
            "TOPUP_DRILL_PRODUCT_API_KEY": self.kept_key,
            "TOPUP_DRILL_WEBHOOK_PUBLIC_KEY": f"whpk_{self.webhook_key.public()}",
            "TOPUP_DRILL_DRIVER_PUBLIC_KEY": self.driver.public(),
        }
        self.stack.compose("up", "-d", "--no-deps", "product")
        health = "import urllib.request as r; r.urlopen('http://127.0.0.1:8089/healthz')"
        wait_for("product", lambda: self.python("-c", health) == "")
        self.python(
            "-c",
            "from reference_product.accounts import register_team\n"
            "from reference_product.ledger import ProductLedger\n"
            "ledger = ProductLedger('/data/ledger.sqlite3')\n"
            "for team in ('restore-drill-da', 'restore-drill-qt'):\n"
            "    register_team(ledger, team)\n",
        )

    # After the last archived WAL

    def lose_changes(self) -> None:
        """Makes the changes the restore loses. The source's rows for the events after
        deposit.credited are left out, since the restore loses them all the same."""
        # The quote is created while A is still in force; B applies a second later.
        quote_created = int(time.time())
        self.treasury_applied_at = quote_created + 1
        self.stack.sql_file(
            "lost.sql",
            account=ACCOUNT_UUID,
            treasury=TREASURY_A,
            salt=SALTS[2],
            address=ADDRESSES[2],
            treasury_v2=TREASURY_B,
            salt_v3=SALTS[3],
            address_v3=ADDRESSES[3],
            applied=str(self.treasury_applied_at),
            event=CREDITED_EVENT,
            data=json.dumps({"object": CREDITED_DEPOSIT}),
        )
        self.deliver_events()
        self.record_responses(quote_created)

    def deliver(self, message: Json) -> Json:
        """Signs an event as the service sends it (Standard Webhooks headers over the raw body) and
        delivers it to the merchant's receiver, which must keep it."""
        body, timestamp = json.dumps(message, separators=(",", ":")), str(int(time.time()))
        signature = self.webhook_key.sign(f"{message['id']}.{timestamp}.{body}".encode())
        delivery = {
            "webhook_id": message["id"],
            "webhook_timestamp": timestamp,
            "webhook_signature": f"v1a,{signature}",
            "body": body,
        }
        headers = {k.replace("_", "-"): v for k, v in delivery.items() if k != "body"}
        headers["content-type"] = "application/json"
        self.stack.http("POST", "http://product:8089/webhooks", headers, body).expect(204)
        return delivery

    def deliver_events(self) -> None:
        self.credited_delivery = self.deliver(
            event(
                "deposit.credited",
                public_id("evt", CREDITED_EVENT),
                1790000000,
                {"object": CREDITED_DEPOSIT},
            )
        )
        applied = self.treasury_applied_at
        # B applying: B's own update, pending to active, and A's, replaced.
        for updated, previous in (
            (
                treasury(TREASURY_B_ID, TREASURY_B, "active", 1789500000, None),
                {"status": "pending"},
            ),
            (
                treasury(TREASURY_A_ID, TREASURY_A, "replaced", 1789000000, applied),
                {"status": "active", "replaced_at": None},
            ),
        ):
            data = {"object": updated, "previous_attributes": previous}
            event_id = f"evt_{secrets.token_hex(16)}"
            self.replaced_delivery = self.deliver(
                event("treasury.updated", event_id, applied, data)
            )
        unvalued = deposit(
            UNVALUED,
            "6b",
            0,
            status="reversed",
            rejection_reason="unsupported_asset",
            asset=None,
            asset_contract="0x287e3577c66866a3f5cb7a8dac6761eb43608392",
            amount_atomic="5",
            amount=None,
            exchange_rate=None,
            price_source=None,
            valued_at=None,
        )
        reorged = deposit(
            REORGED,
            "7c",
            0,
            status="reversed",
            amount_reversed=100,
            replaced_by=public_id("dep", SUCCESSOR),
        )
        successor = deposit(
            SUCCESSOR,
            "7c",
            1,
            amount_atomic="3600000000000000000",
            amount=90,
            block_number=201,
            block_hash="0x" + "3c" * 32,
            block_time=1790000400,
            valued_at=1790000410,
            replaces=public_id("dep", REORGED),
            created=1790000400,
        )
        for kind, event_id, created, snapshot in (
            ("deposit.reversed", UNVALUED_EVENT, 1790000200, unvalued),
            ("deposit.reversed", REORGED_EVENT, 1790000300, reorged),
            ("deposit.credited", SUCCESSOR_EVENT, 1790000410, successor),
        ):
            self.deliver(event(kind, event_id, created, {"object": snapshot}))

    def record_responses(self, quote_created: int) -> None:
        """The product records both rotated addresses and the quote as the service returned them,
        each with a client secret under the service's key."""
        key = self.stack.derived_key("client-secret/v1")
        for version, over, created in (
            (2, TREASURY_A, 1790000000),
            (3, TREASURY_B, self.treasury_applied_at),
        ):
            address = ADDRESSES[version]
            network = {
                "chain_id": CHAIN,
                "address": address,
                "treasury": over,
                "assets": [{"asset": "pha"}],
            }
            self.record(
                "record_deposit_address",
                {
                    "id": ADDRESS_IDS[version],
                    "object": "deposit_address",
                    "livemode": False,
                    "client_reference_id": CUSTOMER,
                    "version": version,
                    "status": "active",
                    "salt": SALTS[version],
                    "address": address,
                    "networks": [network],
                    "payments": [],
                    "metadata": {},
                    "created": created,
                    "retired_at": None,
                    "client_secret": client_secret(key, ADDRESS_IDS[version]),
                },
            )
        self.record(
            "record_quote",
            {
                "id": QUOTE_ID,
                "object": "quote",
                "livemode": False,
                "client_reference_id": CUSTOMER,
                "deposit_address": ADDRESS_IDS[3],
                "deposit_address_version": 3,
                "replaced_by": None,
                "window_start": quote_created,
                "amount": 25,
                "currency": "usd",
                "chain_id": CHAIN,
                "asset": "pha",
                "amount_atomic": "1000000000000000000",
                "exchange_rate": "0.25000000",
                "address": ADDRESSES[3],
                "treasury": TREASURY_B,
                "payment_uri": "ethereum:…",
                "status": "open",
                "expires_at": quote_created + 900,
                "created": quote_created,
                "payment": None,
                "deposit": None,
                "client_secret": client_secret(key, QUOTE_ID),
                "metadata": {},
            },
        )

    def record(self, method: str, response: Json) -> None:
        self.python(
            "-c",
            "import json, sys\n"
            "from reference_product.ledger import ProductLedger\n"
            "ledger = ProductLedger('/data/ledger.sqlite3')\n"
            f"ledger.{method}('{CUSTOMER}', json.load(sys.stdin))\n",
            stdin=json.dumps(response),
        )

    # On the replacement

    def reconcile(self, restore_id: str) -> None:
        """The operator's reconciliation of the frozen replacement, from the merchant's records."""
        restore = self.stack.admin_call("GET", "/v1/admin/restore").expect(200)
        require(
            restore["frozen"]
            and restore["restore"]["detected_by"] == "restore_check"
            and restore["restore"]["id"] == restore_id,
            f"the replacement is not frozen by this restore: {restore}",
        )
        self.check_frozen()
        self.check_attestation()
        self.revoke_lost_key()
        records = self.exported_records(restore["restore"]["restore_point"])
        self.reissue_address(records)
        self.restore_treasury_application(records)
        self.check_quote_stays_closed()
        self.import_events(records)
        self.check_unfreeze_refused()

    def check_frozen(self) -> None:
        """While frozen no merchant key authenticates, reads and the lost key included."""
        create = {"client_reference_id": CUSTOMER}
        refused = self.stack.merchant_call("POST", "/v1/deposit_addresses", self.kept_key, create)
        require(
            refused.headers.get("retry-after") == "300", "a frozen write has no Retry-After: 300"
        )
        for answer in (
            refused,
            self.stack.merchant_call("GET", "/v1/account", self.lost_key),
            self.stack.merchant_call("GET", "/v1/account", self.kept_key),
        ):
            require(
                answer.expect(503)["error"]["code"] == "service_restoring",
                f"a merchant was not told the service is restoring: {answer.body}",
            )
        attestation = "/v1/attestation?nonce=00ff"
        self.stack.merchant_call("GET", attestation, self.kept_key).expect(503)

    def check_attestation(self) -> None:
        """Restore step 5: the operator attests the instance with the admin API."""
        query = f"account={ACCOUNT}&livemode=false&nonce=00112233445566778899aabbccddeeff"
        answer = self.stack.admin_call("GET", f"/v1/admin/attestation?{query}").expect(200)
        key = answer["webhook_keys"][0]
        require(
            answer["account"] == ACCOUNT
            and answer["livemode"] is False
            and key["version"] == 1
            and key["public_key"] == f"whpk_{self.webhook_key.public()}"
            and len(answer["report_data"]) == 64
            and answer["tdx_quote"],
            "the admin attestation does not bind the account's webhook key",
        )

    def revoke_lost_key(self) -> None:
        """The restore made the key revoked after the backup valid again: it is revoked again, by
        prefix, before the unfreeze."""
        require(
            self.stack.sql(LOST_KEY_REVOKED) == "f",
            "the key revocation was not lost: the segment holding it was archived",
        )
        answer = self.stack.admin_call(
            "POST",
            "/v1/admin/restore/api_keys/revoke",
            reason(
                {"account": ACCOUNT, "prefix": "ppay_sk_test_", "last4": self.lost_key[-4:]},
                "revoked after the backup",
            ),
        ).expect(200)
        require(answer["status"] == "revoked", f"the lost key was not revoked: {answer}")
        require(self.stack.sql(LOST_KEY_REVOKED) == "t", "the lost key is not revoked")

    def exported_records(self, since: int) -> Json:
        """What the product exports for the operator since the restore point (runbook, step 2):
        fetched from its account API signed with the driver key, as an operator does for the staging
        product, and the same from its ledger file, opened read-only next to the running product."""
        options = ("--config", "/etc/product/config.json", "--since", str(since))
        module = ("-m", "reference_product")
        fetched = self.python(
            *(*module, "fetch-restore-records", *options, "--driver-seed-file", "/dev/stdin"),
            stdin=self.driver.seed.hex() + "\n",
        )
        exported = self.python(*module, "export-restore-records", *options)
        require(fetched == exported, "the product's API and its ledger export different records")
        records: Json = json.loads(fetched)
        return records

    def reissue(self, request: Json, version: int) -> None:
        """Re-issues a lost deposit address, identical to the one the merchant was given."""
        answer = self.stack.admin_call("POST", "/v1/admin/restore/deposit_addresses", request)
        address = answer.expect(200)["deposit_address"]
        expected = (ADDRESS_IDS[version], version, ADDRESSES[version], "active")
        require(
            answer.json()["reissued"]
            and (address["id"], address["version"], address["address"], address["status"])
            == expected,
            f"version {version} was not re-issued identically: {answer.body}",
        )

    def reissue_address(self, records: Json) -> None:
        """The address given out after the backup, with its client secret, so the payer's page reads
        it again."""
        require(
            self.stack.sql("SELECT count(*) FROM deposit_addresses WHERE version = 2") == "0",
            "the address rotation was not lost",
        )
        request = only(records["deposit_addresses"], id=ADDRESS_IDS[2])
        self.reissue(reason(request, "issued after the backup"), 2)
        secret = request["client_secret"]
        page = f"/v1/deposit_addresses/{ADDRESS_IDS[2]}?client_secret={secret}"
        self.stack.topup("GET", page).expect(200)

    def verify_treasuries(self, request: Json, b: tuple[str, str], a: tuple[str, str]) -> None:
        """Requires the (result, status) of each treasury the merchant recorded, B's then A's."""
        answer = self.stack.admin_call("POST", "/v1/admin/restore/treasuries/verify", request)
        expected = [
            {
                "id": treasury_id,
                "received_status": received,
                "status": status,
                "result": result,
                "crediting": "matches",
            }
            for treasury_id, received, (result, status) in (
                (TREASURY_B_ID, "active", b),
                (TREASURY_A_ID, "replaced", a),
            )
        ]
        require(answer.expect(200)["data"] == expected, f"unexpected treasuries: {answer.body}")

    def restore_treasury_application(self, records: Json) -> None:
        """The treasury change that applied after the backup is pending again. The address issued
        over B is refused until the operator restores the application from B's signed
        treasury.updated (step 3), which applies once, at the event's time."""
        treasuries = reason(only(records["treasuries"]), "applied after the backup")
        expected = [
            {
                "id": treasury_id,
                "status": status,
                "chain_id": CHAIN,
                "address": address,
                "crediting_paused_by": [],
            }
            for treasury_id, status, address in (
                (TREASURY_B_ID, "active", TREASURY_B),
                (TREASURY_A_ID, "replaced", TREASURY_A),
            )
        ]
        require(treasuries["treasuries"] == expected, f"unexpected records: {treasuries}")
        self.verify_treasuries(
            treasuries, b=("application_lost", "pending"), a=("replacement_lost", "active")
        )
        address = reason(
            only(records["deposit_addresses"], id=ADDRESS_IDS[3]),
            "issued over the treasury applied after the backup",
        )
        self.stack.admin_call("POST", "/v1/admin/restore/deposit_addresses", address).expect(400)

        application = reason(only(records["treasury_applications"]), "applied after the backup")
        applied = json.loads(application["delivery"]["body"])["data"]["object"]
        require(applied["id"] == TREASURY_B_ID, "the exported application is not B's")
        # A body changed after signing, and A's delivery, are refused.
        backdated = tampered(
            application["delivery"], lambda body: body.update(created=body["created"] - 1)
        )
        for delivery in (backdated, self.replaced_delivery):
            refused = self.apply_treasury({**application, "delivery": delivery}).expect(400)
            require(
                refused["error"].get("param") == "delivery",
                f"a wrong delivery was refused for another reason: {refused}",
            )
        for first in (True, False):
            answer = self.apply_treasury(application).expect(200)
            require(
                answer["applied"] is first
                and answer["treasury"]["id"] == TREASURY_B_ID
                and answer["treasury"]["status"] == "active",
                f"the application was not restored once: {answer}",
            )
        applied_at = self.stack.sql(
            f"SELECT extract(epoch FROM applied_at)::bigint FROM treasuries"
            f" WHERE address = '{TREASURY_B}'"
        )
        require(applied_at == str(self.treasury_applied_at), "B applied at another time")
        self.verify_treasuries(treasuries, b=("matches", "active"), a=("matches", "replaced"))
        self.reissue(address, 3)

    def apply_treasury(self, request: Json) -> Any:
        return self.stack.admin_call("POST", "/v1/admin/restore/treasuries/apply", request)

    def check_quote_stays_closed(self) -> None:
        """Lost quote windows are not reissued. Their fixed address was recovered and stays watched;
        later transfers are credited at spot unless a delivered credit is imported."""
        quote = f"SELECT count(*) FROM quotes WHERE id = '{QUOTE_ID.removeprefix('qt_')}'::uuid"
        require(self.stack.sql(quote) == "0", "the lost quote came back")

    def import_events(self, records: Json) -> None:
        """Imports the deliveries the merchant kept, the first byte for byte as it was sent, as
        delivered, and never sends them again. Each reversed deposit is restored at its revision."""
        sql = self.stack.sql
        count = f"SELECT count(*) FROM events WHERE id = '{CREDITED_EVENT}'"
        require(sql(count) == "0", "the delivered event was not lost")
        request = reason(only(records["events"]), "delivered after the backup")
        require(
            request["deliveries"][0] == self.credited_delivery,
            "the product did not export deposit.credited as it received it",
        )
        path = "/v1/admin/restore/events"
        answer = self.stack.admin_call("POST", path, request).expect(200)
        expected = [
            {"id": event_id, "result": "imported", "reversed_deposit": reversed_deposit}
            for event_id, reversed_deposit in (
                (public_id("evt", CREDITED_EVENT), None),
                (UNVALUED_EVENT, "restored"),
                (REORGED_EVENT, "restored"),
                (SUCCESSOR_EVENT, None),
            )
        ]
        require(answer["data"] == expected, f"unexpected imports: {answer}")
        states = f"""SELECT string_agg(state, ',' ORDER BY revision) FROM deposits
            WHERE id IN ('{UNVALUED}', '{REORGED}')"""
        require(sql(states) == "reversed,reversed", "the reversed deposits were not restored")
        tombstone = f"""SELECT successor_id FROM restore_deposit_tombstones
            WHERE deposit_id = '{REORGED}'"""
        require(sql(tombstone) == SUCCESSOR, "the reorganized deposit lost its successor")
        # The credit is kept for the deposit the rescan re-derives, which is valued at it.
        credit = f"""SELECT credit_minor || '|' || price_scaled || '|' || price_source
            FROM restore_delivered_credits WHERE deposit_id = '{CREDITED}'"""
        require(sql(credit) == "25|25000000|spot", "the delivered credit was not kept")

        first, *others = request["deliveries"]
        revalued = tampered(first, lambda body: body["data"]["object"].update(amount=26))
        refused = self.stack.admin_call(
            "POST", path, reason({**request, "deliveries": [revalued, *others]}, "re-valued")
        ).expect(400)
        require(
            refused["error"].get("param") == "deliveries",
            f"a re-valued delivery was refused for another reason: {refused}",
        )
        stored = json.dumps({"object": CREDITED_DEPOSIT})
        unchanged = f"""SELECT (data = '{stored}'::jsonb)::text || ':' || (
                SELECT count(*) FROM webhook_deliveries WHERE event_id = '{CREDITED_EVENT}'
            ) FROM events WHERE id = '{CREDITED_EVENT}'"""
        require(sql(unchanged) == "true:0", "the imported event changed, or was sent again")

    def check_unfreeze_refused(self) -> None:
        """Nothing scans on the restore-check instance, so the freeze cannot be lifted there."""
        refused = unfreeze(self.stack, "restore drill").expect(400)
        require(
            refused["error"]["code"] == "restore_rescan_incomplete",
            f"the unfreeze was refused for another reason: {refused}",
        )
        frozen = "SELECT count(*) FROM restores WHERE unfrozen_at IS NULL"
        require(self.stack.sql(frozen) == "1", "the refused unfreeze lifted the freeze")


def unfreeze(stack: Stack, why: str) -> Any:
    confirmed = (
        "security_changes_reapplied",
        "deposit_addresses_reissued",
        "delivered_events_imported",
    )
    body: Mapping[str, object] = {"reason": why, **dict.fromkeys(confirmed, True)}
    return stack.admin_call("POST", "/v1/admin/restore/unfreeze", body)
