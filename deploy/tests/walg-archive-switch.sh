#!/bin/sh
# Starts the postgres-walg image and proves its bootstrap and archive switch: an empty data
# directory is initialized only when the backup prefix is listed and holds no base backup, and
# never after a listing error; a malformed object-store setting or a missing S3 credential stops it,
# on every start; the service archives;
# TOPUP_RESTORE_FROM_BACKUP=on (the restore-check variant) forces archiving off even against
# user-supplied flags, requires a base backup, and never touches a data directory that holds
# anything. WAL-G's file storage stands in for object storage. deploy/local/restore_drill runs
# the restore itself end to end.
set -eu

root=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
prefix="topup-archive-switch-$$"
tmp=$(mktemp -d)
containers=
volume="$prefix-data"
built_image=

cleanup() {
    for container in $containers; do
        docker rm -f "$container" >/dev/null 2>&1 || true
    done
    docker volume rm "$volume" >/dev/null 2>&1 || true
    find "$tmp" -depth -delete
    if [ -n "$built_image" ]; then
        docker image rm "$built_image" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Test the given image (CI passes the one it just built); otherwise build a per-run tag from this
# checkout, because a shared tag such as phala-pay-postgres-walg:local may be stale.
if [ "$#" -ge 1 ]; then
    image=$1
else
    built_image="phala-pay-postgres-walg:$prefix"
    docker build -q -f "$root/deploy/Dockerfile.postgres-walg" -t "$built_image" "$root" >/dev/null
    image=$built_image
fi

start() {
    name="$prefix-$1"
    shift
    containers="$containers $name"
    docker run -d --name "$name" -e POSTGRES_PASSWORD=postgres "$@" >/dev/null
    attempts=60
    # The init-time temporary server listens only on the socket; TCP means the final server.
    until docker exec "$name" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1; do
        attempts=$((attempts - 1))
        if [ "$attempts" -eq 0 ]; then
            docker logs "$name" >&2
            echo "PostgreSQL did not become ready in $name" >&2
            return 1
        fi
        sleep 1
    done
}

sql() {
    docker exec -e PGPASSWORD=postgres "$prefix-$1" \
        psql -h 127.0.0.1 -U postgres -Atq -v ON_ERROR_STOP=1 -c "$2"
}

expect() {
    actual=$(sql "$1" "$2")
    test "$actual" = "$3" || {
        echo "$1: $2 returned '$actual', expected '$3'" >&2
        exit 1
    }
}

# An empty prefix: WAL-G lists no base backup, so a new cluster is initialized, and it archives.
start default -e WALG_FILE_PREFIX=/tmp "$image"
expect default 'SHOW archive_mode' on
expect default 'SHOW archive_command' 'walg-cron wal-push %p'
expect default 'SHOW restore_command' 'walg-restore-command %f %p'

# The rebuilt binary must retain the upstream encrypted backup formats, not just --version.
wal=$(sql default 'SELECT pg_walfile_name(pg_current_wal_lsn())')
sql default 'SELECT pg_switch_wal()' >/dev/null
docker exec -i "$prefix-default" sh -eu -s -- "$wal" <<'ROUNDTRIP'
wal=$1
export WALG_LIBSODIUM_KEY=0000000000000000000000000000000000000000000000000000000000000000
export WALG_LIBSODIUM_KEY_TRANSFORM=hex
for compression in lz4 zstd brotli; do
    export WALG_COMPRESSION_METHOD=$compression WALG_FILE_PREFIX=/tmp/roundtrip-$compression
    mkdir -p "$WALG_FILE_PREFIX"
    wal-g wal-push "$PGDATA/pg_wal/$wal"
    wal-g wal-fetch "$wal" "/tmp/restored-$compression"
    cmp "$PGDATA/pg_wal/$wal" "/tmp/restored-$compression"
done
ROUNDTRIP


# expect_exit STATUS MESSAGE ARGS...: the container exits with STATUS and logs MESSAGE.
expect_exit() {
    expected=$1
    message=$2
    shift 2
    set +e
    output=$(docker run --rm -e POSTGRES_PASSWORD=postgres "$@" 2>&1)
    status=$?
    set -e
    if [ "$status" -ne "$expected" ] || ! printf '%s\n' "$output" | grep -F -- "$message" >/dev/null; then
        printf '%s\n' "$output" >&2
        echo "expected exit $expected with '$message', got $status" >&2
        exit 1
    fi
}

expect_exit 64 "TOPUP_RESTORE_FROM_BACKUP must be on or off" -e WALG_FILE_PREFIX=/tmp \
    -e TOPUP_RESTORE_FROM_BACKUP=maybe "$image"
# PostgreSQL and the backup job start only with WAL-G's file backend or all three S3 settings well
# formed (the Phala Cloud template takes them from its deploy form) and both credentials set; other
# commands need none.
# expect_store STATUS MESSAGE PREFIX ENDPOINT REGION ARGS...: expect_exit with those S3 settings and
# both credentials (a later `-e NAME=` in ARGS empties one).
expect_store() {
    store_status=$1 store_message=$2 store_prefix=$3 store_endpoint=$4 store_region=$5
    shift 5
    expect_exit "$store_status" "$store_message" -e "WALG_S3_PREFIX=$store_prefix" \
        -e "AWS_ENDPOINT=$store_endpoint" -e "AWS_REGION=$store_region" \
        -e AWS_ACCESS_KEY_ID=store-key-id -e AWS_SECRET_ACCESS_KEY=store-secret "$@"
}
store_bucket=s3://topup-backups/postgres
expect_exit 64 "WALG_S3_PREFIX must be s3://BUCKET[/PATH]" "$image"
expect_store 64 "WALG_S3_PREFIX must be s3://BUCKET[/PATH]" s3://a..b/p https://s3.example auto "$image"
expect_store 64 "AWS_REGION must be a region name" "$store_bucket" https://s3.example "" "$image"
expect_store 64 "set WALG_FILE_PREFIX or WALG_S3_PREFIX, not both" "$store_bucket" https://s3.example auto \
    -e WALG_FILE_PREFIX=/tmp "$image"
# AWS_ENDPOINT, parsed as a URL: an https origin with a DNS name or an IP address and a valid port.
# An accepted one reaches walg-cron, which refuses its missing arguments.
for endpoint in https://S3.EXAMPLE https://s3.example:443/ 'https://[2001:db8::1]:9000' https://192.0.2.1; do
    expect_store 64 "usage: walg-cron" "$store_bucket" "$endpoint" auto "$image" walg-cron
done
for endpoint in "" s3.example http://s3.example https://999.999.999.999 https://1.2.3 'https://[zz::1]' \
    https://a..b https://-a.example https://s3.example/path 'https://s3.example?x=1' \
    'https://s3.example#f' https://user@s3.example https://s3.example:0 https://s3.example:99999; do
    expect_store 64 "AWS_ENDPOINT must be an https origin" "$store_bucket" "$endpoint" auto "$image" walg-cron
done
# Plain http only with the local stacks' switch, which no attested compose can carry.
expect_store 64 "usage: walg-cron" "$store_bucket" http://s3:3900 us-east-1 -e TOPUP_OBJECT_STORE_ALLOW_HTTP=on \
    "$image" walg-cron

# A listing error (here: a prefix that does not exist) must fail, not fall back to initdb, in
# either variant; so must the restore-check variant with nothing to restore.
expect_exit 1 "refusing to initialize an empty data directory" \
    -v "$volume:/var/lib/postgresql" -e WALG_FILE_PREFIX=/nonexistent "$image"
expect_exit 1 "refusing to initialize an empty data directory" \
    -v "$volume:/var/lib/postgresql" -e WALG_FILE_PREFIX=/nonexistent \
    -e TOPUP_RESTORE_FROM_BACKUP=on "$image"
expect_exit 1 "the backup prefix holds no base backup" \
    -v "$volume:/var/lib/postgresql" -e WALG_FILE_PREFIX=/tmp -e TOPUP_RESTORE_FROM_BACKUP=on "$image"
test -z "$(docker run --rm -v "$volume:/var/lib/postgresql" --entrypoint ls "$image" \
    -A /var/lib/postgresql/data)" || {
    echo "a failed bootstrap left files in the data directory" >&2
    exit 1
}

# Every PostgreSQL start removes an earlier restore check's report, before topup can serve it. The
# listing error ends this start.
docker run --rm -e WALG_FILE_PREFIX=/nonexistent --entrypoint sh "$image" -c '
    report=/run/topup-observability/restore-check.json
    mkdir -p "$(dirname "$report")" && touch "$report"
    ! postgres-walg-entrypoint postgres 2>/dev/null && [ ! -e "$report" ]' || {
    echo "a PostgreSQL start kept the earlier restore-check report" >&2
    exit 1
}

# A data directory that holds a cluster is started as is, without listing the prefix: no fetch,
# and with TOPUP_RESTORE_FROM_BACKUP=on archiving off even when a user flag asks for it.
start existing -v "$volume:/var/lib/postgresql" -e WALG_FILE_PREFIX=/tmp "$image"
sql existing 'CREATE TABLE existing_probe (id int); INSERT INTO existing_probe VALUES (1)' >/dev/null
docker rm -f "$prefix-existing" >/dev/null
start restored -v "$volume:/var/lib/postgresql" -e WALG_FILE_PREFIX=/nonexistent \
    -e TOPUP_RESTORE_FROM_BACKUP=on "$image" postgres -c archive_mode=on \
    -c "archive_command=walg-cron wal-push %p"
expect restored 'SHOW archive_mode' off
expect restored 'SHOW restore_command' 'walg-restore-command %f %p'
expect restored 'SELECT count(*) FROM existing_probe' 1
sql restored 'SELECT pg_switch_wal()' >/dev/null
sql restored 'CHECKPOINT' >/dev/null
test "$(sql restored 'SELECT count(*) FROM pg_ls_archive_statusdir()')" -eq 0 || {
    echo "archive status files exist although TOPUP_RESTORE_FROM_BACKUP=on" >&2
    exit 1
}

docker rm -f "$prefix-restored" >/dev/null
# On every start, not only an empty data directory's bootstrap: with the cluster in place (no
# listing), S3 mode refuses each missing credential, in PostgreSQL and in the backup job.
for missing in AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY; do
    expect_store 64 "$missing must be set" "$store_bucket" https://s3.example auto \
        -v "$volume:/var/lib/postgresql" -e "$missing=" "$image"
    expect_store 64 "$missing must be set" "$store_bucket" https://s3.example auto \
        -e "$missing=" "$image" walg-cron
done

# The backup job's WAL progress samples, with real PostgreSQL and WAL-G. The wrapper holds each WAL
# upload while /tmp/hold-wal exists. The job runs in its own container in a deployment; here --init
# reaps its killed processes, which PostgreSQL as PID 1 would take for a crash of its own.
cat >"$tmp/wal-g-hold" <<'HOLD'
#!/bin/sh
while [ "$1" = wal-push ] && [ -e /tmp/hold-wal ]; do sleep 0.1; done
exec wal-g "$@"
HOLD
chmod 755 "$tmp" "$tmp/wal-g-hold"
start progress --init -v "$tmp/wal-g-hold:/usr/local/bin/wal-g-hold:ro" -e WALG_BIN=wal-g-hold \
    -e WALG_WAL_TIMEOUT_SECONDS=120 -e WALG_FILE_PREFIX=/tmp -e AWS_ACCESS_KEY_ID=test "$image"
# sample WHEN: run the backup job until its first sample and set progress_gap from it.
sample() {
    marker=/run/topup-observability/wal-progress
    docker exec "$prefix-progress" rm -f "$marker"
    docker exec -d -u postgres "$prefix-progress" sh -c \
        'echo $$ >/tmp/job.pid; exec timeout --kill-after=2 90 walg-cron backup-push "0 3 * * *" >/tmp/job.log 2>&1'
    attempts=60
    until sampled=$(docker exec "$prefix-progress" cat "$marker" 2>/dev/null); do
        attempts=$((attempts - 1))
        if [ "$attempts" -eq 0 ]; then
            docker exec "$prefix-progress" cat /tmp/job.log >&2
            sql progress 'SELECT * FROM pg_stat_archiver' >&2
            echo "the backup job wrote no WAL progress $1" >&2
            exit 1
        fi
        sleep 1
    done
    # timeout forwards the signal to the job's process group.
    docker exec "$prefix-progress" sh -c 'kill "$(cat /tmp/job.pid)"'
    progress_gap=${sampled##* }
}
# wait_archived SQL: wait until SQL over pg_stat_archiver's last archived name is true.
wait_archived() {
    attempts=60
    until [ "$(sql progress "SELECT $1 FROM pg_stat_archiver")" = t ]; do
        attempts=$((attempts - 1))
        [ "$attempts" -gt 0 ] || { echo "WAL was not archived: $1" >&2; exit 1; }
        sleep 1
    done
}
docker exec -u postgres "$prefix-progress" walg-cron run base backup-push \
    /var/lib/postgresql/data >/dev/null 2>&1
wait_archived "last_archived_wal LIKE '%.backup'"
# From here no later segment replaces that name.
docker exec "$prefix-progress" touch /tmp/hold-wal
sample "after a base backup, whose history file is the last archived name"
[ "$progress_gap" -le 16777216 ]

# A sample during the upload right after a segment switch: more than one segment is unarchived
# although nothing is late. topup must not read that gap as stale (observability/backup.rs).
sql progress 'CREATE TABLE progress_probe (id int)' >/dev/null
held=$(sql progress 'SELECT pg_walfile_name(pg_current_wal_insert_lsn())')
sql progress 'SELECT pg_switch_wal()' >/dev/null
sample "during an upload"
[ "$progress_gap" -ge 16777256 ] && [ "$progress_gap" -lt 33554432 ] || {
    echo "a sample during an upload has a gap of $progress_gap bytes, expected one segment and its header" >&2
    exit 1
}
docker exec "$prefix-progress" rm /tmp/hold-wal
wait_archived "last_archived_wal >= '$held'"
sample "after the upload"
[ "$progress_gap" -le 16777216 ]
if docker logs "$prefix-progress" 2>&1 | grep -F 'all server processes terminated; reinitializing'; then
    echo "PostgreSQL restarted during the WAL progress test" >&2
    exit 1
fi

echo "postgres-walg bootstrap and archive switch tests passed"
