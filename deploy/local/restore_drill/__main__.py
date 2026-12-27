"""Backs up a disposable stack, loses it, and restores it (deploy/RESTORE.md, "Local and CI
drills").

    make restore-drill
    PYTHONPATH=deploy/local python3 -m restore_drill [controlled | crash | all]

- `controlled` forces a WAL switch, requires everything up to it back, and then loses a merchant's
  later changes, which the operator reconciles from the merchant's records (merchant.py).
- `crash` kills PostgreSQL after a run of writes, without forcing a WAL switch, requires the first
  write after the base backup back, and reports the observed loss.

TOPUP_RESTORE_DRILL_ID (lowercase alphanumeric) names the run's Compose projects, so that a caller,
the weekly workflow, can find and remove them itself.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
import traceback
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from dataclasses import dataclass
from datetime import datetime
from types import FrameType
from typing import Any

from .chains import NETWORKS, start_chains
from .merchant import ADDRESSES, SALTS, TREASURY_A, Merchant, new_api_key, unfreeze
from .stack import (
    RESTORE_STORAGE,
    SOURCE_STORAGE,
    Answer,
    DrillError,
    Stack,
    require,
    wait_for,
)

ALLOWED_RPO_S = 60
ALLOWED_RTO_S = 3600
ARCHIVE_WINDOW_S = 30
# What the crash drill's writer must commit before PostgreSQL is killed.
MIN_CRASH_SAMPLES = 5
SAMPLE_TIMEOUT_S = 30
# Services only the service variant runs (deploy/compose.service.yaml).
BACKGROUND_SERVICES = {"heartbeat", "backup", "smokescreen", "dstack-ingress"}
INSERT_SAMPLE = """INSERT INTO heartbeat DEFAULT VALUES;
    INSERT INTO restore_drill_marker(mode) VALUES ('{mode}') RETURNING """


@dataclass
class Loss:
    """What was known of the source when it was lost."""

    failed_at: float
    backup: str
    first_marker: int
    last_marker: int
    expected_marker: int
    expected_lsn: str
    archive_wait_s: float
    upload_latency_s: float


def add_sample(stack: Stack, mode: str, returning: str = "id") -> str:
    """Commits one heartbeat and one marker, in one statement batch."""
    statement = INSERT_SAMPLE.format(mode=mode) + returning
    return stack.sql(statement, timeout=SAMPLE_TIMEOUT_S).splitlines()[-1]


@contextmanager
def sampling(stack: Stack, mode: str, markers: list[int]) -> Iterator[None]:
    """Appends a committed marker to `markers` every second, until the block ends and at least
    MIN_CRASH_SAMPLES are committed. Any failure of the writer, or a sample that takes over
    SAMPLE_TIMEOUT_S, fails the drill."""
    stopped = threading.Event()
    enough = len(markers) + MIN_CRASH_SAMPLES

    def write() -> None:
        while not stopped.wait(1):
            markers.append(int(add_sample(stack, mode)))

    with ThreadPoolExecutor(max_workers=1) as pool:
        writer = pool.submit(write)
        try:
            yield
            wait_for(
                f"{MIN_CRASH_SAMPLES} samples of the crash drill's writer",
                lambda: writer.done() or len(markers) >= enough,
                limit=60,
            )
        finally:
            stopped.set()
            if error := writer.exception():
                raise DrillError("the crash drill's writer failed") from error


# The source


def start_source(stack: Stack) -> None:
    stack.seed_mock_product()
    stack.compose("up", "-d", "keys", "s3-init", "mock-product")
    owned = (
        "--backup-dir",
        "/run/wal-g",
        "--owner-dir",
        "/run/db-owner",
        "--app-dir",
        "/run/db-app",
    )
    wait_for("keys", lambda: stack.exec("keys", "topup", "keys", "--check", *owned) is not None)
    stack.compose("up", "-d", "--no-deps", "postgres")
    ready = ("pg_isready", "-U", "postgres", "-d", "topup")
    wait_for("postgres", lambda: stack.exec("postgres", *ready))
    # The object store is empty, so the bootstrap listed no base backup.
    require(
        "the backup prefix holds no base backup; initializing a new cluster"
        in stack.logs("postgres"),
        "the source did not initialize from a provably empty backup prefix",
    )
    stack.compose("up", "-d", "--no-deps", "backup")
    # A new cluster has no base backup on its timeline, so backup takes one at start.
    wait_for("startup base backup", lambda: base_backups(stack))
    health = "import urllib.request; urllib.request.urlopen('http://localhost:8081/health')"
    wait_for(
        "mock-product",
        lambda: stack.exec("mock-product", "python3", "-c", health) == "",
    )
    stack.compose("run", "--rm", "--no-deps", "migrate")


def base_backups(stack: Stack) -> list[dict[str, Any]]:
    backups: list[dict[str, Any]] = json.loads(
        stack.exec("backup", "wal-g", "backup-list", "--json")
    )
    return backups


def check_restore_failures_are_fatal(stack: Stack, segment: str) -> None:
    """restore_command must abort recovery (126), not end it, when a segment does not decrypt: a
    wrong key must never promote a partial restore. The same call with the backup key is the
    control."""
    status = stack.exec(
        "backup",
        *("sh", "-c"),
        'od -An -tx1 -N32 /dev/urandom | tr -d " \\n" >/tmp/wrong.key\n'
        'WALG_LIBSODIUM_KEY_PATH=/tmp/wrong.key walg-restore-command "$1" /tmp/wrong-key-wal >&2\n'
        "echo $?",
        *("sh", segment),
    ).strip()
    require(status == "126", f"wrong WAL key returned {status} instead of 126")
    stack.exec("backup", "walg-restore-command", segment, "/tmp/restored-wal")  # noqa: S108


def write_probe(stack: Stack, service: str) -> None:
    """Writes an object with the credentials `service` runs with."""
    stack.exec(
        service,
        *("sh", "-c"),
        "printf probe >/tmp/probe &&"
        " wal-g st put --no-compress --no-encrypt /tmp/probe drill-write-probe",
    )


def check_storage_probe(stack: Stack) -> None:
    """The write probe's positive control with the source's credentials, so that the read-only check
    cannot pass on a broken probe."""
    write_probe(stack, "backup")
    stack.exec("backup", "wal-g", "st", "rm", "drill-write-probe")


def check_read_only_storage(stack: Stack) -> None:
    """The replacement's PostgreSQL can read object storage, which itself denies its write: a probe
    that fails for any other reason proves nothing."""
    require(
        stack.exec("postgres", "wal-g", "st", "ls", "basebackups_005/").strip(),
        "the replacement's credentials read no base backup",
    )
    try:
        write_probe(stack, "postgres")
    except subprocess.CalledProcessError as error:
        if "AccessDenied" not in error.stderr:
            raise DrillError("storage did not deny the replacement's failed write") from error
    else:
        raise DrillError("replacement object-storage credentials can write")


def wal_closed_at(stack: Stack, segment: str) -> float:
    """When the segment closed: PostgreSQL creates archive_status/<segment>.ready then, and the
    archiver's rename to .done keeps the mtime. pg_ls_archive_statusdir() truncates it to seconds,
    so stat the file, and as soon as it appears: a later checkpoint may recycle it."""
    script = (
        'cd "$PGDATA/pg_wal/archive_status"\n'
        'stat -c %.6Y "$1.ready" 2>/dev/null || stat -c %.6Y "$1.done"'
    )
    return float(stack.exec("postgres", "sh", "-c", script, "sh", segment))


def wal_uploaded_at(stack: Stack, segment: str) -> float:
    """The upload time of the segment that object storage records."""
    listing = stack.exec("backup", "wal-g", "st", "ls", "wal_005/")
    lines = [line.split() for line in listing.splitlines() if f" {segment}." in line]
    require(lines and len(lines[0]) >= 7, f"WAL object listing has no upload time for {segment}")
    return datetime.fromisoformat(f"{lines[0][2]}T{lines[0][3]}+00:00").timestamp()


def wait_for_archive(stack: Stack, segment: str, what: str) -> tuple[float, float]:
    """When the segment closed, and when it reached object storage."""
    closed_at = wait_for(what, lambda: wal_closed_at(stack, segment), every=0.2)
    return closed_at, wait_for("archived WAL", lambda: wal_uploaded_at(stack, segment), every=0.2)


def lose_source(stack: Stack, mode: str, merchant: Merchant | None) -> Loss:
    """Takes a base backup, archives timed WAL after it, and destroys the source."""
    stack.exec("backup", "sh", "-c", 'wal-g backup-push "$PGDATA" >&2')
    newest = max(base_backups(stack), key=lambda backup: datetime.fromisoformat(backup["time"]))
    backup = newest["backup_name"]
    require(backup.startswith("base_"), "could not determine WAL-G base backup name")

    # The wrong-key and credential controls run before the timed failure window.
    archived = stack.sql("SELECT last_archived_wal FROM pg_stat_archiver")
    require(archived, "PostgreSQL archived no WAL")
    check_restore_failures_are_fatal(stack, archived)
    check_storage_probe(stack)

    # Time the segment that holds the first write, read in the same statement as the insert.
    segment_of_insert = "id || ' ' || pg_walfile_name(pg_current_wal_insert_lsn())"
    marker, segment = add_sample(stack, mode, segment_of_insert).split()
    markers = [int(marker)]
    if mode == "controlled":
        markers.append(int(add_sample(stack, mode)))
        # The end of the switched segment: everything up to it is archived, so it is restored.
        expected_lsn = stack.sql("SELECT pg_switch_wal()")
        closed_at, uploaded_at = wait_for_archive(stack, segment, "forced WAL close")
    else:
        with sampling(stack, mode, markers):
            closed_at, uploaded_at = wait_for_archive(stack, segment, "archive_timeout WAL close")
        expected_lsn = stack.sql("SELECT pg_current_wal_lsn()")
    written_at = float(
        stack.sql(
            f"SELECT extract(epoch FROM recorded_at) FROM restore_drill_marker WHERE id = {marker}"
        )
    )
    archive_wait_s, upload_latency_s = closed_at - written_at, uploaded_at - closed_at
    # File mtimes come from the kernel's coarse clock, up to one tick (10 ms) behind
    # clock_timestamp(). Each interval spans a psql round trip, so anything below that is an error.
    for seconds in (archive_wait_s, upload_latency_s):
        require(seconds >= -0.010, f"WAL timing is negative ({seconds}s); wrong timed segment")
    expected_marker = int(stack.sql("SELECT max(id) FROM restore_drill_marker"))

    if merchant:
        # Archiving stops at the forced switch, so every later change is lost however long its
        # deliveries take: fault injection on the disposable source only.
        stack.exec(
            "postgres",
            *("sh", "-eu", "-c"),
            'pid=$(pgrep -f "^postgres: archiver")\n'
            'kill -STOP "$pid"\n'
            'test "$(ps -o stat= -p "$pid" | cut -c 1)" = T',
        )
        merchant.lose_changes()
    stack.compose("stop", "backup")
    failed_at = time.time()
    # Killed, not stopped: a clean shutdown would switch and archive the last segment
    # (PostgreSQL's ShutdownXLOG), which would keep the changes.
    stack.run(["docker", "kill", f"{stack.name}-postgres-1"])
    stack.compose("rm", "-f", "backup", "postgres", "heartbeat", "migrate")
    # The key tmpfs volumes die with the source CVM; the replacement derives the backup key and the
    # credentials again, which only the same app id (here: the same simulator keys) reproduces.
    stack.compose("rm", "-s", "-f", "keys")
    for volume in ("pgdata", "walg_key", "db_owner", "db_app"):
        stack.remove_volume(volume)
    return Loss(
        failed_at,
        backup,
        markers[0],
        markers[-1],
        expected_marker,
        expected_lsn,
        archive_wait_s,
        upload_latency_s,
    )


# The replacement


def storage_listing(stack: Stack) -> list[str]:
    """Every object with its modification time, to prove an instance wrote nothing."""
    return sorted(stack.storage("wal-g st ls -r").splitlines())


def boot_replacement(stack: Stack, loss: Loss) -> dict[str, Any]:
    """Boots the whole restore-check variant at once, as dstack's app-compose.sh starts a CVM, and
    returns its restore report. PostgreSQL reads only the restore instance's read-only credentials,
    restores the newest base backup into an empty volume, replays every archived segment, and never
    archives. No command runs inside the stack, and nothing may reach object storage from here on.

    This stack has no gateway or app-compose: verify-attestation.sh's tests cover the port policy an
    instance inherits from the source.
    """
    stack.restore_check = True
    stack.use_storage(RESTORE_STORAGE)
    stack.compose("up", "--remove-orphans", "-d")
    require(
        f"restoring base backup {loss.backup}" in stack.logs("postgres"),
        f"the replacement did not restore the newest base backup {loss.backup}",
    )
    require(stack.sql("SELECT pg_is_in_recovery()") == "f", "the replacement was not promoted")
    require(stack.sql("SHOW archive_mode") == "off", "the replacement archives WAL")
    running = set(stack.compose("ps", "--all", "--format", "{{.Service}}").split())
    require(
        not running & BACKGROUND_SERVICES,
        f"the replacement runs background work: {sorted(running)}",
    )
    key_id = stack.exec("postgres", "printenv", "AWS_ACCESS_KEY_ID").strip()
    require(
        key_id == RESTORE_STORAGE[0],
        "the replacement's PostgreSQL does not use the read-only restore credentials",
    )
    check_read_only_storage(stack)

    # The operator's only view of the replacement is /healthz and the read API on its restore URL
    # (validate-compose.sh checks how the attested variant publishes it).
    def health() -> Answer:
        return stack.topup("GET", "/healthz")

    wait_for("restore-check report on /healthz", lambda: health().expect(200)["restore_check"])
    answer = health().expect(200)
    report: dict[str, Any] = answer["restore_check"]
    require(answer["mode"] == "read-only", "the replacement is not read-only")
    require(report["status"] == "ok", f"restore-check: {json.dumps(report)}")
    stack.topup("POST", "/v1/admin/accounts").expect(503)
    # Frozen by restore-check: no merchant request is authenticated, reads included. One without a
    # well-formed key is refused before the freeze gate, any well-formed key at it.
    deposits = "/v1/deposits?tx_hash=0x00"
    status = stack.topup("GET", deposits).status
    require(status == 401, f"a keyless read answered {status} instead of 401")
    stack.merchant_call("GET", deposits, new_api_key()).expect(503)
    # The restored roles carry the source's derived passwords, which the replacement derived again:
    # restore-check logged in as the owner, and the application login works too.
    login = (
        "PGPASSFILE=/run/db-app/topup_service.pgpass psql -h postgres -U topup_service -d topup"
        ' -XAtq -c "SELECT current_user"'
    )
    require(
        stack.exec("postgres", "sh", "-c", login).strip() == "topup_service",
        "the application cannot log in to the restored cluster",
    )
    return report


def check_restored_data(
    stack: Stack, mode: str, loss: Loss, report: dict[str, Any]
) -> dict[str, Any]:
    """Compares the replacement with the source point recorded before the loss, as the operator
    compares the unanchored boot-time report with theirs."""
    sql = stack.sql
    # The newest marker is a committed transaction recovered from WAL; the failure instant includes
    # the segment's close and upload.
    newest = float(sql("SELECT extract(epoch FROM max(recorded_at)) FROM restore_drill_marker"))
    rpo = loss.failed_at - newest
    behind = f"pg_wal_lsn_diff('{loss.expected_lsn}', '{report['latest_applied_lsn']}')"
    bytes_behind = int(sql(f"SELECT GREATEST({behind}, 0)::bigint"))
    restored_marker = int(sql("SELECT max(id) FROM restore_drill_marker"))
    require(report["rpo_basis"] == "unanchored", "the boot-time report claims an anchor")
    require(
        report["post_restore_reconciliation"]["status"] == "complete",
        "restore-check did not complete its reconciliation",
    )
    # The service's own record is authoritative: the restore asks the product nothing and keeps it.
    pricing = """SELECT state || '|' || credit_minor || '|' || price_scaled FROM deposits
        WHERE id = '44444444-4444-4444-4444-444444444444'"""
    require(sql(pricing) == "credited|250|25000000", "the restored deposit's credit changed")
    window = """SELECT q.expires_at = r.restore_point FROM quotes q CROSS JOIN restores r
        WHERE q.id = '55555555-5555-5555-5555-555555555556' AND r.unfrozen_at IS NULL"""
    require(sql(window) == "t", "the open quote's window does not end at the restore point")
    require(report["allowed_rpo_seconds"] == ALLOWED_RPO_S, "restore-check allows another RPO")
    require(0 <= rpo <= ALLOWED_RPO_S, f"RPO is {rpo}s, over {ALLOWED_RPO_S}s")
    if mode == "controlled":
        require(
            restored_marker == loss.expected_marker,
            f"restored marker {restored_marker}, expected {loss.expected_marker}",
        )
        require(bytes_behind == 0, f"the restore is {bytes_behind} WAL bytes behind the switch")
    else:
        # The first marker's segment reached object storage before the loss. An older marker comes
        # from the base backup alone, so no WAL archived after it was replayed.
        require(
            restored_marker >= loss.first_marker,
            f"restored marker {restored_marker}, expected at least {loss.first_marker}",
        )
    return {
        "restored_marker": restored_marker,
        "measured_rpo_seconds": f"{rpo:.6f}",
        "wal_bytes_behind": bytes_behind,
    }


def resume_service(stack: Stack, merchant_key: str) -> None:
    """Boots the service variant on the restored cluster. The RTO ends only when it has rescanned
    the chains, an administrator lifts the freeze, and a real merchant credential reads the API."""
    stack.restore_check = False
    stack.use_storage(SOURCE_STORAGE)
    stack.read_public_origin()
    stack.compose("up", "--remove-orphans", "-d")

    def restore() -> Any:
        return stack.admin_call("GET", "/v1/admin/restore").expect(200)

    wait_for("service admin API", restore)

    def rescanned() -> bool:
        rescan = restore()["rescan"]
        chains = sorted(chain["chain_id"] for chain in rescan)
        require(chains == sorted(NETWORKS), f"the rescan covers chains {chains}")
        return all(chain["complete"] and not chain["blocked"] for chain in rescan)

    wait_for("service rescan", rescanned)
    unfreeze(stack, "restore drill: checks and merchant reconciliation complete").expect(200)
    stack.merchant_call("GET", "/v1/account", merchant_key).expect(200)


def drill(stack: Stack, mode: str) -> None:
    stack.start()
    start_chains(stack, derived=(TREASURY_A, SALTS[1], ADDRESSES[1]))
    start_source(stack)
    # A merchant credential committed before the backup must authenticate after the recovery.
    resume_key = new_api_key()
    stack.sql_file("source.sql", merchant_key=resume_key)
    merchant = Merchant(stack) if mode == "controlled" else None
    if merchant:
        merchant.start()

    loss = lose_source(stack, mode, merchant)
    listing = storage_listing(stack)
    require(listing, "object storage is empty")
    report = boot_replacement(stack, loss)
    restored = check_restored_data(stack, mode, loss, report)
    if merchant:
        stack.read_public_origin()
        merchant.reconcile(report["restore_id"])

    # Promotion wrote a new timeline; close its segment, and nothing may have reached storage.
    stack.sql("SELECT pg_switch_wal()")
    stack.sql("CHECKPOINT")
    timeline = int(stack.sql("SELECT timeline_id FROM pg_control_checkpoint()"))
    require(timeline > 1, "the replacement did not start a new timeline")
    require(storage_listing(stack) == listing, "the restore-check instance changed object storage")
    resume_service(stack, resume_key)
    rto = time.time() - loss.failed_at
    require(0 <= rto <= ALLOWED_RTO_S, f"RTO is {rto}s, over {ALLOWED_RTO_S}s")

    restored_marker = restored.pop("restored_marker")
    results = {
        "mode": mode,
        "restore_check": json.dumps(report, separators=(",", ":")),
        "base_backup": loss.backup,
        "source_marker_range": f"{loss.first_marker}..{loss.last_marker}"
        f" expected_last={loss.expected_marker} restored_last={restored_marker}",
        **restored,
        "allowed_rpo_seconds": ALLOWED_RPO_S,
        "archive_window_seconds": ARCHIVE_WINDOW_S,
        "archive_wait_seconds": f"{loss.archive_wait_s:.6f}",
        "upload_latency_seconds": f"{loss.upload_latency_s:.6f}",
        "restored_timeline": timeline,
        "elapsed_rto_seconds": f"{rto:.6f}",
    }
    for name, value in results.items():
        print(f"{name}={value}")
    print(f"restore drill {mode} passed", flush=True)


def stop(number: int, _frame: FrameType | None) -> None:
    sys.exit(128 + number)


def main() -> None:
    modes = {"all": ["controlled", "crash"], "controlled": ["controlled"], "crash": ["crash"]}
    chosen = sys.argv[1] if len(sys.argv) > 1 else "all"
    if chosen not in modes or len(sys.argv) > 2:
        sys.exit(__doc__)
    for command in ("docker", "forge", "cast", "jq", "openssl"):
        if not shutil.which(command):
            sys.exit(f"required command not found: {command}")
    drill_id = os.environ.get("TOPUP_RESTORE_DRILL_ID") or str(os.getpid())
    if not re.fullmatch("[a-z0-9]+", drill_id):
        sys.exit("TOPUP_RESTORE_DRILL_ID must be lowercase alphanumeric")
    for number in (signal.SIGINT, signal.SIGTERM):
        signal.signal(number, stop)
    for mode in modes[chosen]:
        stack = Stack(f"topup-restore-drill-{mode}-{drill_id}", merchant=mode == "controlled")
        failed = True
        try:
            drill(stack, mode)
            failed = False
        except (DrillError, subprocess.CalledProcessError) as error:
            traceback.print_exc()
            for failure in (error, error.__cause__):
                if isinstance(failure, subprocess.CalledProcessError) and failure.stderr:
                    print(failure.stderr, file=sys.stderr)
            sys.exit(f"restore drill {mode} failed: {error}")
        finally:
            # A second signal must not leave the stack behind.
            for number in (signal.SIGINT, signal.SIGTERM):
                signal.signal(number, signal.SIG_IGN)
            stack.cleanup(failed=failed)
            for number in (signal.SIGINT, signal.SIGTERM):
                signal.signal(number, stop)


if __name__ == "__main__":
    main()
