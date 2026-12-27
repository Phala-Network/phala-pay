#!/bin/sh
set -eu

root=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d)
built_image=

cleanup() {
    find "$tmp" -depth -delete
    if [ -n "$built_image" ]; then
        docker image rm "$built_image" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT INT TERM

# The archive_command cases run in the postgres-walg image (CI passes the one it just built);
# otherwise a per-run tag is built from this checkout.
if [ "$#" -ge 1 ]; then
    image=$1
else
    built_image="phala-pay-postgres-walg:walg-cron-$$"
    docker build -q -f "$root/deploy/Dockerfile.postgres-walg" -t "$built_image" "$root" >/dev/null
    image=$built_image
fi

touch "$tmp/alpha" "$tmp/beta"
output=$(
    cd "$tmp"
    WALG_CRON_DRY_RUN=1 \
        WALG_RETENTION_FULL=3 \
        PGDATA=/var/lib/postgresql/data \
        "$root/deploy/scripts/walg-cron" backup-push "0 3 * * *"
)

printf '%s\n' "$output"
printf '%s\n' "$output" | grep -F \
    'parsed schedule: minute=0 hour=3 day-of-month=* month=* day-of-week=*' >/dev/null
printf '%s\n' "$output" | grep -F 'next WAL-G base backup at ' >/dev/null
printf '%s\n' "$output" | grep -F \
    'dry-run: wal-g backup-push /var/lib/postgresql/data' >/dev/null
printf '%s\n' "$output" | grep -F \
    'dry-run: wal-g delete retain FULL 3 --use-sentinel-time --confirm' >/dev/null

# A restored instance pushes no base backup into the prefix it restores from.
output=$(
    WALG_CRON_DRY_RUN=1 TOPUP_RESTORE_FROM_BACKUP=on \
        "$root/deploy/scripts/walg-cron" backup-push "0 3 * * *"
)
printf '%s\n' "$output" | grep -Fx 'base backups are disabled while TOPUP_RESTORE_FROM_BACKUP=on' \
    >/dev/null
if printf '%s\n' "$output" | grep -F 'dry-run:' >/dev/null; then
    echo "walg-cron scheduled a base backup while TOPUP_RESTORE_FROM_BACKUP=on" >&2
    exit 1
fi

# archive_command: in the image, so the marker is the fixed path topup reads.
docker run --rm -i --entrypoint sh "$image" -s <<'CASES'
set -eu
marker=/run/topup-observability/last-backup-unix-seconds
mkdir -p /tmp/bin
cat >/tmp/bin/wal-g <<'FAKE'
#!/bin/sh
set -eu
printf '%s\n' "$*" >>/tmp/wal-g.call
if [ "$1" = wal-push ] && [ -n "${WALG_TEST_FAIL_PUSH:-}" ]; then
    exit 1
fi
FAKE
chmod +x /tmp/bin/wal-g
touch /tmp/segment
export PATH="/tmp/bin:$PATH"

# wal-push, then the marker is refreshed.
walg-cron wal-push /tmp/segment
grep -Fx "wal-push /tmp/segment" /tmp/wal-g.call >/dev/null
grep -E '^[0-9]+$' "$marker" >/dev/null
[ "$(stat -c %a "$marker")" = 644 ]

# An old backlog upload keeps its data timestamp instead of making health fresh.
touch -d '10 minutes ago' /tmp/segment
expected=$(stat -c %Y /tmp/segment)
walg-cron wal-push /tmp/segment
[ "$(cat "$marker")" -eq "$expected" ]
[ ! -e /run/topup-observability/last-base-backup-unix-seconds ]

# A failed upload must leave the marker untouched.
rm "$marker"
if WALG_TEST_FAIL_PUSH=1 walg-cron wal-push /tmp/segment 2>/dev/null; then
    echo "failed WAL upload unexpectedly succeeded" >&2
    exit 1
fi
[ ! -e "$marker" ]

# A restored instance does not archive into the prefix it restores from.
: >/tmp/wal-g.call
if TOPUP_RESTORE_FROM_BACKUP=on walg-cron wal-push /tmp/segment 2>/dev/null; then
    echo "WAL archiving while TOPUP_RESTORE_FROM_BACKUP=on unexpectedly succeeded" >&2
    exit 1
fi
[ ! -s /tmp/wal-g.call ] && [ ! -e "$marker" ]
CASES

# walg-timeline-backup: a base backup is taken at start only when none is on the current timeline.
mkdir -p "$tmp/timeline-bin"
cat >"$tmp/timeline-bin/psql" <<'FAKE'
#!/bin/sh
printf '%s\n' "$TEST_TIMELINE"
FAKE
cat >"$tmp/timeline-bin/wal-g" <<'FAKE'
#!/bin/sh
set -eu
case "$*" in
    "backup-list --json") printf '%s\n' "$TEST_BACKUP_LIST" ;;
    "backup-push "*) printf '%s\n' "$2" >>"$TEST_BASE_BACKUP_CALL" ;;
    *) exit 70 ;;
esac
FAKE
chmod +x "$tmp/timeline-bin/psql" "$tmp/timeline-bin/wal-g"
timeline_backup() {
    : >"$tmp/base-backup.call"
    set +e
    PATH="$tmp/timeline-bin:$PATH" \
        WALG_BIN="$tmp/timeline-bin/wal-g" \
        WALG_OBSERVABILITY_DIR="$tmp/markers" \
        TEST_BASE_BACKUP_CALL="$tmp/base-backup.call" \
        TEST_TIMELINE="$1" \
        TEST_BACKUP_LIST="$2" \
        "$root/deploy/scripts/walg-timeline-backup" /var/lib/postgresql/data >/dev/null 2>&1
    timeline_status=$?
    set -e
}
listed='[{"backup_name":"base_000000010000000000000003","time":"2026-09-22T03:00:00Z"}]'
timeline_backup 1 "$listed"
[ "$timeline_status" -eq 3 ] && [ ! -s "$tmp/base-backup.call" ] || {
    echo "walg-timeline-backup took a backup although one covers timeline 1" >&2
    exit 1
}
timeline_backup 2 "$listed"
if [ "$timeline_status" -ne 0 ] || ! grep -Fx /var/lib/postgresql/data "$tmp/base-backup.call" >/dev/null; then
    echo "walg-timeline-backup did not back up the uncovered timeline 2" >&2
    exit 1
fi
timeline_backup 1 '[]'
[ "$timeline_status" -eq 0 ] && [ -s "$tmp/base-backup.call" ] || {
    echo "walg-timeline-backup did not back up a prefix without base backups" >&2
    exit 1
}

echo "walg-cron dry-run test passed"

# More than ten initial failures must still retry before the daily schedule. Accelerate only
# the sleep clock; no PostgreSQL or object store is needed for this scheduler fault injection.
cat >"$tmp/timeline-bin/wal-g" <<'FAKE'
#!/bin/sh
set -eu
case "$1" in
    backup-list)
        count=$(cat "$TEST_COUNTER" 2>/dev/null || echo 0)
        count=$((count + 1))
        echo "$count" > "$TEST_COUNTER"
        [ "$count" -gt 12 ] || exit 1
        echo '[]' ;;
    backup-push) touch "$TEST_SUCCEEDED" ;;
    *) exit 70 ;;
esac
FAKE
cat >"$tmp/timeline-bin/sleep" <<'FAKE'
#!/bin/sh
# Stop the background SQL monitor; stop the scheduler only after the first backup succeeded.
[ "$1" -ne 30 ] || exit 77
[ ! -e "$TEST_SUCCEEDED" ] || exit 77
FAKE
chmod +x "$tmp/timeline-bin/sleep"
set +e
PATH="$tmp/timeline-bin:$root/deploy/scripts:$PATH" TEST_TIMELINE=1 \
    TEST_COUNTER="$tmp/retry-count" TEST_SUCCEEDED="$tmp/succeeded" \
    WALG_BASE_ATTEMPTS=1 WALG_OBSERVABILITY_DIR="$tmp/markers" \
    "$root/deploy/scripts/walg-cron" backup-push '0 3 * * *' >"$tmp/retry.log" 2>&1
status=$?
set -e
[ "$status" -eq 77 ] && [ "$(cat "$tmp/retry-count")" -eq 13 ] && [ -e "$tmp/succeeded" ]
[ -s "$tmp/markers/last-base-backup-unix-seconds" ]
echo 'first base backup retries past the old budget and succeeds'

# A pending segment one second ahead of the sample's clock is rounding; further ahead, the clock
# moved, and the sample must stay negative so topup rejects it.
mkdir -p "$tmp/pgdata/pg_wal/archive_status"
cat >"$tmp/timeline-bin/date" <<'FAKE'
#!/bin/sh
[ "$*" != "-u +%s" ] || { echo 1000; exit; }
exec env PATH="$TEST_REAL_PATH" date "$@"
FAKE
cat >"$tmp/timeline-bin/sleep" <<'FAKE'
#!/bin/sh
# Stop the sampler after one sample, then the scheduler.
[ "$1" -ne 30 ] || exit 77
until [ -e "$WALG_OBSERVABILITY_DIR/wal-progress" ]; do env PATH="$TEST_REAL_PATH" sleep 0.1; done
exit 77
FAKE
chmod +x "$tmp/timeline-bin/date"
real_path=$PATH
for case in 990:10 1000:0 1001:0 1002:-2 1045:-45; do
    touch -d "@${case%:*}" "$tmp/pgdata/pg_wal/archive_status/000000010000000000000001.ready"
    rm -f "$tmp/markers/wal-progress"
    PATH="$tmp/timeline-bin:$root/deploy/scripts:$PATH" TEST_REAL_PATH="$real_path" TEST_TIMELINE=1 \
        TEST_COUNTER="$tmp/retry-count" TEST_SUCCEEDED="$tmp/succeeded" PGDATA="$tmp/pgdata" \
        WALG_BASE_ATTEMPTS=1 WALG_OBSERVABILITY_DIR="$tmp/markers" \
        timeout 30 "$root/deploy/scripts/walg-cron" backup-push '0 3 * * *' >/dev/null 2>&1 || true
    [ "$(cat "$tmp/markers/wal-progress")" = "1000 ${case#*:} 1" ] || {
        echo "backlog of a segment completed at ${case%:*}, sampled at 1000:" \
            "$(cat "$tmp/markers/wal-progress"), expected ${case#*:}" >&2
        exit 1
    }
done
echo 'WAL progress clamps only a rounding error in the backlog age'

# The scheduled minute passes while the check before it runs: the backup still runs that day, once.
# A check that fails at that time is retried until it succeeds, then the backup runs. The clock is a
# file that only a sleep or the 5-second check advances. The time may also pass during the startup
# check, and a backup that a check takes then is the day's only one.
mkdir "$tmp/clock-bin"
cp "$tmp/timeline-bin/psql" "$tmp/clock-bin/psql"
cat >"$tmp/clock-bin/date" <<'FAKE'
#!/bin/sh
export PATH="$TEST_REAL_PATH"
now=$(cat "$TEST_CLOCK")
case "$*" in
    "-u +"*) exec date -u -d "@$now" "$2" ;;
    "-u -d tomorrow "*) exec date -u -d "$(date -u -d "@$((now + 86400))" +%F) ${3#tomorrow }" "$4" ;;
esac
exec date "$@"
FAKE
cat >"$tmp/clock-bin/sleep" <<'FAKE'
#!/bin/sh
# Stop the background SQL monitor, and the scheduler ten minutes after the scheduled time.
[ "$1" -ne 30 ] || exit 77
now=$(($(cat "$TEST_CLOCK") + $1))
[ "$now" -lt "$TEST_STOP" ] || exit 77
echo "$now" >"$TEST_CLOCK"
FAKE
cat >"$tmp/clock-bin/wal-g" <<'FAKE'
#!/bin/sh
set -eu
case "$1" in
    backup-list)
        now=$(($(cat "$TEST_CLOCK") + 5))
        echo "$now" >"$TEST_CLOCK"
        [ "$now" -ne "$TEST_FAIL_AT" ] || exit 1
        [ "$now" -ne "$TEST_EMPTY_AT" ] || { echo '[]'; exit; }
        echo '[{"backup_name":"base_000000010000000000000003","time":"2026-09-22T03:00:00Z"}]' ;;
    backup-push) cat "$TEST_CLOCK" >>"$TEST_PUSHES" ;;
    delete) ;;
    *) exit 70 ;;
esac
FAKE
chmod +x "$tmp/clock-bin/"*
scheduled=$(date -u -d '2026-09-23 03:00:00' +%s)
# START FAILED_CHECK EMPTY_LISTING PUSHED, in seconds after the scheduled time (999: never). A start
# at -307 leaves 302 seconds after the startup check.
for case in '-307 999 999 3' '-307 3 999 308' '-307 999 3 3' '-2 999 999 308' '-2 999 3 3'; do
    # shellcheck disable=SC2086  # one argument per field
    set -- $case
    echo "$((scheduled + $1))" >"$tmp/clock"
    : >"$tmp/pushes"
    PATH="$tmp/clock-bin:$root/deploy/scripts:$PATH" TEST_REAL_PATH="$real_path" TEST_TIMELINE=1 \
        TEST_CLOCK="$tmp/clock" TEST_STOP="$((scheduled + 600))" TEST_PUSHES="$tmp/pushes" \
        TEST_FAIL_AT="$((scheduled + $2))" TEST_EMPTY_AT="$((scheduled + $3))" WALG_BIN="$tmp/clock-bin/wal-g" \
        WALG_BASE_ATTEMPTS=1 WALG_OBSERVABILITY_DIR="$tmp/markers" PGDATA="$tmp/pgdata" \
        timeout 30 "$root/deploy/scripts/walg-cron" backup-push '0 3 * * *' >"$tmp/clock.log" 2>&1 || true
    [ "$(cat "$tmp/pushes")" = "$((scheduled + $4))" ] || {
        cat "$tmp/clock.log" >&2
        echo "case $case: expected one base backup at $((scheduled + $4)), got: $(cat "$tmp/pushes")" >&2
        exit 1
    }
done
echo 'the daily base backup runs when its minute passes during the check'

# Keep the real-client network fault injection in the existing CI regression entry point.
"$root/deploy/tests/walg-stalled-s3.sh" "$image"
