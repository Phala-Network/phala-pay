#!/usr/bin/env bash
# The kept sandbox (deploy/sandbox/README.md, "Integrate an app against it") as a developer uses it:
# up twice, the quickstart's Python server on this machine credited by `phala-pay trigger` and by a
# payment on the local chain, and nothing left after down.
set -euo pipefail

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
sandbox="$root/deploy/sandbox/run-local.sh"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/topup-sandbox-keep.XXXXXX")
server=""
cleanup() {
    status=$?
    [[ -z "$server" ]] || kill "$server" 2>/dev/null || true
    ((status == 0)) || cat "$tmp/server.log" >&2 || true
    "$sandbox" down >/dev/null 2>&1 || true
    rm -rf "$tmp"
    exit "$status"
}
trap cleanup EXIT INT TERM

"$sandbox" up
state="$root/.sandbox"
before=$(sha256sum "$state/shop/.env")
"$sandbox" up >/dev/null
[[ "$(sha256sum "$state/shop/.env")" == "$before" ]] || { echo "a second up changed .env" >&2; exit 1; }
[[ "$(stat -c %a "$state/shop/.env")" == 600 ]] || { echo ".env is not 0600" >&2; exit 1; }
project=$(docker ps --filter "publish=$(jq -r '.service_url | split(":")[2]' "$state/sandbox.json")" \
    --format '{{.Label "com.docker.compose.project"}}')

port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
app="http://127.0.0.1:$port"
PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1 uv run --quiet --no-project --env-file "$state/shop/.env" \
    --with "$root/sdk/python" --with fastapi==0.168.3 --with uvicorn==0.58.0 \
    uvicorn --app-dir "$root/sdk/examples" fastapi_quickstart:app --port "$port" >"$tmp/server.log" 2>&1 &
server=$!
curl -fsS --retry 60 --retry-delay 1 --retry-connrefused "$app/payment-options" >/dev/null

quote() {
    curl --fail-with-body -sS "$app/topups" -H 'content-type: application/json' \
        -d "{\"chain_id\": 11155111, \"asset\": \"usdc\", \"idempotency_key\": \"$1\"}" >/dev/null
    grep -o 'qt_[0-9a-zA-Z_-]*' "$tmp/server.log" | tail -n 1
}
"$state/venv/bin/phala-pay" trigger deposit.credited --quote "$(quote trigger)" --check \
    --env-file "$state/shop/.env" --forward-to "$app/webhooks/phala-pay"
"$sandbox" pay "$(quote payment)" "$app/webhooks/phala-pay"
grep 'balance' "$tmp/server.log"
grep -q 'team-42: 2500 cents, balance 5000' "$tmp/server.log"

"$sandbox" down
filter="label=com.docker.compose.project=$project"
left=$(docker ps -aq --filter "$filter"; docker volume ls -q --filter "$filter"; docker network ls -q --filter "$filter")
[[ -n "$project" && -z "$left" && ! -e "$state" ]] || { echo "down left: $left $state" >&2; exit 1; }
echo "kept sandbox: OK"
