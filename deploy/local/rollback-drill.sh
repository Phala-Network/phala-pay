#!/usr/bin/env bash
# Published immutable N-1 workers -> current workers -> N-1 workers -> current workers.
# Uses only a disposable PostgreSQL cluster, Anvil, verified local TLS and fixture KMS.
# Usage: rollback-drill.sh VERIFIED_IMAGE VERIFIED_KIT_TOPUP_YAML
set -euo pipefail
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
previous=${1:?verified published N-1 image digest required}
previous_config=${2:?previous release config from its verified deploy kit required}
[[ -s "$previous_config" ]] || { echo 'previous release config is missing' >&2; exit 64; }
previous_config=$(realpath "$previous_config")
[[ "$previous" =~ @sha256:[0-9a-f]{64}$ ]] || { echo 'N-1 must be an immutable published image' >&2; exit 64; }
for tool in docker cargo anvil forge cast openssl; do command -v "$tool" >/dev/null || { echo "missing $tool" >&2; exit 1; }; done
mkdir -p "$root/.task-tmp"
tmp=$(mktemp -d "$root/.task-tmp/rollback-drill.XXXXXX")
export TMPDIR="$tmp"
name=topup-rollback-drill-$$
image=postgres:18.7-trixie@sha256:5bf055c7e002b432aea71501b03b09c53097f68e4456a87529efb48637fae579
cleanup() {
    local status=$?
    docker rm -fv "$name" >/dev/null 2>&1 || true
    rm -rf "$tmp"
    exit "$status"
}
trap cleanup EXIT INT TERM
docker image inspect "$previous" >/dev/null 2>&1 || timeout --kill-after=2 180 docker pull "$previous" >/dev/null
docker run -d --name "$name" -p 127.0.0.1::5432 -e POSTGRES_PASSWORD=drill "$image" -c max_connections=100 >/dev/null
for ((attempt=0; attempt<60; attempt++)); do
    docker exec "$name" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && break
    sleep 1
done
docker exec "$name" pg_isready -h 127.0.0.1 -U postgres >/dev/null
port=$(docker port "$name" 5432/tcp | cut -d: -f2)
cd "$root"
export CI=true SQLX_OFFLINE=true TOPUP_ROLLBACK_IMAGE="$previous"
export TOPUP_ROLLBACK_CONFIG="$previous_config"
export OWNER_DATABASE_URL="postgres://postgres:drill@127.0.0.1:$port/postgres"
export DATABASE_URL="postgres://topup_ci:topup_ci@127.0.0.1:$port/postgres"
# The round trip submits a real hint-recorded deposit and interrupts an unmined in-memory task.
# N-1 preserves the positive deposit and verification marker without touching the hint budget.
timeout --kill-after=10 1800 cargo test --locked -p topup --features test-support --test it \
    rollback_drill::published_image_round_trip -- --ignored --exact --nocapture
