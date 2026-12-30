#!/usr/bin/env bash
# Runs the Python SDK example, the reference product (deploy/product), and the sandbox scenarios
# against a disposable local stack: the attested compose with the deploy/local overlay, an Anvil chain,
# and stand-ins for the exchanges and the sanctions list, so no outage elsewhere fails a run.
# Everything it starts is removed on exit.
# Usage: deploy/sandbox/run-local.sh [SCENARIO ...]
#
# Or it keeps the stack for an app on this machine (README.md, "Integrate an app against it"):
#   run-local.sh up                    start the stack, set an account up, and leave both running
#   run-local.sh pay QUOTE [URL]       pay a quote on the local chain and deliver its webhook to URL
#   run-local.sh down                  remove all of it
#
# Requires docker compose, Foundry (forge, cast), jq, Python 3, curl, and OpenSSL 3. `up` runs
# Foundry in the chain's image instead, and needs uv and Git.
# SANDBOX_PREBUILT=1 uses the stack's `:local` images as they are instead of building them.
set -euo pipefail

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
source "$root/deploy/contracts/common.sh"
mode=run tools=(forge cast) asset=pha
case "${1:-}" in up | pay | down) mode=$1 tools=(uv git); shift ;; esac
for command in docker jq python3 curl openssl "${tools[@]}"; do
    require_command "$command"
done

if [[ "$mode" == run ]]; then
    project="topup-sandbox-$$"
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/topup-sandbox.XXXXXX")
else
    # One kept sandbox per checkout. `down` finds it by this name alone.
    project="phala-pay-sandbox-$(cksum <<<"$root" | cut -d ' ' -f 1)"
    tmp="$root/.sandbox"
    docker info >/dev/null 2>&1 || die "Docker is not running, or you may not use it"
fi

# Where the kept sandbox answers and what to type next.
next_steps() {
    local cli="$tmp/venv/bin/phala-pay" options="--env-file $tmp/shop/.env"
    cat <<TEXT

The sandbox is running at $(jq -r .service_url "$tmp/sandbox.json").
Your app's settings, a test key and its pins, are in $tmp/shop/.env (keep them out of Git).

1. Start your app with that file, for example the server of docs/quickstart.md:
     node --env-file=$tmp/shop/.env server.mjs
     uv run --env-file $tmp/shop/.env uvicorn server:app --port 3000
2. Create a quote:
     curl http://localhost:3000/topups -H 'content-type: application/json' \\
       -d '{"chain_id": 11155111, "asset": "usdc", "idempotency_key": "'\$(date +%s)'"}'
3. Credit it with a signed test event, or create another and pay it on the local chain:
     $cli trigger deposit.credited --quote qt_… --check $options \\
       --forward-to http://localhost:3000/webhooks/phala-pay
     make -C $root sandbox-pay QUOTE=qt_…

Remove everything: make -C $root sandbox-down
TEXT
}

case "$mode" in
    down)
        docker compose -p "$project" down --volumes --remove-orphans
        rm -rf "$tmp"
        echo "The sandbox is gone."
        exit
        ;;
    pay)
        [[ "${1:-}" == qt_* ]] || die "usage: $0 pay QUOTE [WEBHOOK_URL], with a quote's id, qt_…"
        [[ -f "$tmp/ready" ]] || die "no sandbox is running: start it with make sandbox-up"
        exec env -u PHALA_PAY_API_KEY -u PHALA_PAY_PINS PYTHONPATH="$root/deploy/product" \
            PYTHONDONTWRITEBYTECODE=1 "$tmp/venv/bin/python" "$root/deploy/sandbox/pay.py" \
            --config "$tmp/sandbox.json" --env-file "$tmp/shop/.env" \
            --forward-to "${2:-http://localhost:3000/webhooks/phala-pay}" "$1"
        ;;
    up)
        # What the quickstart's commands name; the scenarios need a volatile asset.
        asset=usdc
        export TEST_TOKEN_CONTRACT=UsdcLikeToken ROUTE_TEMPLATE=sandbox-usdc
        version=$(docker compose version --short) || die "Docker Compose is not installed"
        [[ "$(printf '%s\n' 2.24.4 "${version#v}" | sort -V | head -n 1)" == 2.24.4 ]] ||
            die "Docker Compose $version is too old: 2.24.4 or newer is required"
        [[ "$(openssl version)" == "OpenSSL 3"* ]] || die "OpenSSL 3 is required, not $(openssl version)"
        [[ -e "$root/contracts/lib/forge-std/src" && -e "$root/contracts/lib/openzeppelin-contracts/contracts" ]] ||
            die "the contracts' submodules are missing: run git -C $root submodule update --init"
        if [[ -f "$tmp/ready" ]] && curl -fsS "$(jq -r .service_url "$tmp/sandbox.json")/healthz" >/dev/null 2>&1 &&
            [[ -n "$(docker compose -p "$project" ps --quiet --status running anvil)" ]]; then
            next_steps
            exit
        fi
        # The new directory is also the lock against a second `up`.
        mkdir -m 700 "$tmp" 2>/dev/null ||
            die "a sandbox is starting or has stopped (its chain is in memory): run make sandbox-down first"
        ;;
esac
printf '%s\n' '{"services":{}}' >"$tmp/rpc-tls.json"
environment="$tmp/environment"
compose=("$root/deploy/local/compose.sh" --environment-dir "$environment" -p "$project"
    -f "$root/deploy/local/chains.compose.yml" -f "$root/deploy/local/sanctions.compose.yml"
    -f "$root/deploy/local/test-tls.compose.yml" -f "$root/deploy/sandbox/docker-compose.local.yml"
    -f "$tmp/rpc-tls.json")
# The product side (example, reference product, and scenarios) runs in this image on the compose
# network, so the service reaches its endpoints as http://product:8089 even where a host firewall
# drops traffic from containers to the host.
client_image="ghcr.io/astral-sh/uv:0.12.18-python3.14-trixie-slim@sha256:00facf17b58b02b725155862c5cd637f688f906bf7eb5b5194647886d8805cf3"
export TOPUP_TEST_TLS_IMAGE="$client_image" TOPUP_TEST_TLS_DIR="$tmp/tls"
client="$project-product"

# shellcheck disable=SC2329  # invoked by the trap
cleanup() {
    status=$?
    [[ ! -f "$tmp/ready" ]] || exit "$status"
    if ((status != 0)); then
        echo "--- topup logs (last 80 lines) ---" >&2
        "${compose[@]}" logs --no-color --tail 80 topup >&2 || true
    fi
    docker rm -f "$client" >/dev/null 2>&1 || true
    "${compose[@]}" down --volumes --remove-orphans >/dev/null 2>&1 || true
    rm -rf "$tmp"
    exit "$status"
}
trap cleanup EXIT INT TERM

# Trust only this run's certificate; HTTPS checks stay enabled in the SDK and HTTPX.
mkdir "$TOPUP_TEST_TLS_DIR"
openssl req -x509 -newkey rsa:2048 -nodes -days 365 -addext 'basicConstraints=critical,CA:FALSE' -subj /CN=topup-tls \
    -addext subjectAltName=DNS:topup-tls,DNS:*.rpc.test,DNS:sanctionslistservice.ofac.treas.gov,DNS:wc2h-sls-prod-public-published.s3.us-gov-west-1.amazonaws.com \
    -keyout "$TOPUP_TEST_TLS_DIR/key.pem" -out "$TOPUP_TEST_TLS_DIR/cert.pem" >/dev/null 2>&1
python3 - "$TOPUP_TEST_TLS_DIR/cert.pem" "$TOPUP_TEST_TLS_DIR/ca.pem" <<'PYTHON'
import ssl, sys
from pathlib import Path
roots = "".join(ssl.DER_cert_to_PEM_cert(c) for c in ssl.create_default_context().get_ca_certs(binary_form=True))
Path(sys.argv[2]).write_text(roots + Path(sys.argv[1]).read_text())
PYTHON
export TOPUP_TEST_TLS_PROXY TOPUP_TEST_TLS_CERTIFICATE TOPUP_TEST_TLS_KEY
TOPUP_TEST_TLS_PROXY="$(<"$root/deploy/local/tls_proxy.py")"
TOPUP_TEST_TLS_CERTIFICATE="$(<"$TOPUP_TEST_TLS_DIR/cert.pem")"
TOPUP_TEST_TLS_KEY="$(<"$TOPUP_TEST_TLS_DIR/key.pem")"
export TOPUP_PRICE_STUB_SERVER TOPUP_SANCTIONS_STUB_SERVER TOPUP_SANCTIONS_STUB_XML
TOPUP_PRICE_STUB_SERVER="$(<"$root/deploy/local/price_stub.py")"
TOPUP_SANCTIONS_STUB_SERVER="$(<"$root/deploy/local/sanctions_stub.py")"
TOPUP_SANCTIONS_STUB_XML="$(<"$root/crates/topup/tests/fixtures/sdn.xml")"

wait_for() {
    local description=$1 attempts=90
    shift
    until "$@" >/dev/null 2>&1; do
        attempts=$((attempts - 1))
        ((attempts > 0)) || { echo "timed out waiting for $description" >&2; return 1; }
        sleep 2
    done
}

# Whether contract $1 has code at Anvil's finalized block.
# shellcheck disable=SC2329  # invoked through wait_for
deployed_at_finalized() {
    local code
    code=$(cast code "$1" --block finalized --rpc-url "$rpc_url") && [[ -n "$code" && "$code" != 0x ]]
}

export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$root" log -1 --pretty=%ct)}
# Docker reserves each host port when publishing it; read it back after the container starts.
export TOPUP_LOCAL_PORT=0
public_url="http://product:8089"
slug="sandbox-local"
# A throwaway admin key for this run; the service issues the product through the admin API.
admin_key_id="sandbox-admin/v1"
openssl genpkey -algorithm ed25519 -out "$tmp/admin.pem"
admin_public_key=$(openssl pkey -in "$tmp/admin.pem" -pubout -outform DER | tail -c 32 | base64)
# The local environment until the sandbox route exists (below).
"$root/deploy/local/environment.sh" "$environment"

build=(postgres dstack-simulator topup)
release=$(git -C "$root" describe --exact-match --match 'v*' --dirty 2>/dev/null) || release=""
if [[ "$mode" == up && "${SANDBOX_PREBUILT:-0}" != 1 && -n "$release" && "$release" != *-dirty ]]; then
    if gh auth token >/dev/null 2>&1 && gh attestation verify --help >/dev/null 2>&1; then
        echo "== verifying and pulling the images of $release"
        commit=$("$root/deploy/verify-release.sh" "$release" "$tmp/release")
        [[ "$commit" == "$(git -C "$root" rev-parse HEAD)" ]] ||
            die "the tag $release here is not the released commit $commit"
        TOPUP_LOCAL_SERVICE_IMAGE=$(jq -er '."phala-pay"' "$tmp/release/images.json")
        TOPUP_LOCAL_POSTGRES_IMAGE=$(jq -er '."postgres-walg"' "$tmp/release/images.json")
        export TOPUP_LOCAL_SERVICE_IMAGE TOPUP_LOCAL_POSTGRES_IMAGE
        docker pull --quiet "$TOPUP_LOCAL_SERVICE_IMAGE"
        docker pull --quiet "$TOPUP_LOCAL_POSTGRES_IMAGE"
        build=(dstack-simulator)
    else
        echo "== a current GitHub CLI, logged in, is needed to verify the images of $release:" \
            "building them from source instead"
    fi
fi
echo "== building and starting postgres, dstack simulator, and anvil"
[[ "${SANDBOX_PREBUILT:-0}" == 1 ]] || "${compose[@]}" build "${build[@]}"
"${compose[@]}" up -d postgres dstack-simulator anvil
rpc_url="http://$("${compose[@]}" port anvil 8545)"
host_rpc_url=$rpc_url
if [[ "$mode" == up ]]; then
    # Foundry from the chain's own image: cast in the chain's container, and forge beside it with
    # its files in the sandbox's directory. Exported for deploy-test-contracts.sh.
    foundry_anvil=$("${compose[@]}" ps --quiet anvil)
    foundry_image=$(docker inspect --format '{{.Config.Image}}' "$foundry_anvil")
    cast() { docker exec -i "$foundry_anvil" cast "$@"; }
    forge() {
        docker run --rm -i --network "container:$foundry_anvil" --user "$(id -u):$(id -g)" \
            -v "$root:$root:ro" -v "$tmp:$tmp" -w "$PWD" -e HOME="$tmp/home" \
            -e FOUNDRY_OUT="$tmp/contracts/out" -e FOUNDRY_CACHE_PATH="$tmp/contracts/cache" \
            -e FOUNDRY_BROADCAST -e PRIVATE_KEY --entrypoint forge "$foundry_image" "$@"
    }
    export root tmp foundry_anvil foundry_image
    export -f forge cast
    mkdir "$tmp/home"
    rpc_url="http://127.0.0.1:8545"
fi
wait_for anvil cast chain-id --rpc-url "$rpc_url"
install_anvil_multicall3 "$rpc_url"
"${compose[@]}" run --rm migrate >"$tmp/migrate.log" 2>&1 || { cat "$tmp/migrate.log" >&2; exit 1; }

echo "== deploying the forwarder factory and sandbox test contracts"
owner="0xf39Fd6e51aad88F6F4ce6aB8827279cffFb92266"
(cd "$root/contracts" && FOUNDRY_BROADCAST="$tmp/broadcast" \
    PRIVATE_KEY="$ANVIL_PRIVATE_KEY" forge script script/DeployFactory.s.sol:DeployFactory \
    --rpc-url "$rpc_url" --broadcast --silent)
factory=$(predicted_factory)
implementation=$(cast call "$factory" 'implementation()(address)' --rpc-url "$rpc_url")
"$root/deploy/sandbox/deploy-test-contracts.sh" --anvil-unlocked "$owner" \
    --rpc-url "$rpc_url" >"$tmp/contracts.json"
jq . "$tmp/contracts.json"

echo "== rendering the sandbox route and configuration"
FORWARDER_FACTORY="$factory" \
    TEST_TOKEN=$(jq -er .test_token "$tmp/contracts.json") \
    SANCTIONS_ORACLE=$(jq -er .sanctions_oracle "$tmp/contracts.json") \
    PRODUCT_SLUG="$slug" \
    RATE_LOCK_WINDOW_S=45 \
    "$root/deploy/sandbox/render-route.sh" >"$tmp/sandbox-route.yaml"
# The sandbox's own configuration: its one route, on the Anvil chain as providers A and B.
{
    cat <<YAML
environment: sandbox
max_attached_pending_refunds: 2
max_refund_attachments_per_day: 1
public_origin: https://topup.localhost
admin_key:
  id: $admin_key_id
  public_key: $admin_public_key
rpc:
  - chain_id: 11155111
    max_issued_addresses: 1000
    read: {id: ankr-sepolia, url: 'https://rpc-read.rpc.test/{key}', sealed_key: TOPUP_RPC_ANKR_KEY, max_log_blocks: 3000}
    verify: {id: infura-sepolia, url: 'https://rpc-verify.rpc.test/{key}', sealed_key: TOPUP_RPC_INFURA_KEY, max_log_blocks: 3000}
routes:
YAML
    awk 'NR == 1 { print "  - " $0; next } { print ($0 == "" ? "" : "    " $0) }' \
        <(grep -v '^#' "$tmp/sandbox-route.yaml")
} >"$environment/topup.yaml"
# Resolve YAML before the relay writer rewrites the public test URLs.
docker run --rm -i --network none "${TOPUP_LOCAL_SERVICE_IMAGE:-phala-pay:local}" topup config show /dev/stdin <"$environment/topup.yaml" >"$tmp/resolved.json"
python3 "$root/deploy/local/rpc-tls.py" "$tmp/resolved.json" "$tmp/rpc-tls.json" \
    --certificate "$TOPUP_TEST_TLS_DIR/cert.pem" --key "$TOPUP_TEST_TLS_DIR/key.pem" \
    --image "$client_image" --chain 11155111=http://anvil:8545
cp "$tmp/resolved.json" "$environment/topup.yaml"
"${compose[@]}" run --rm --no-deps topup topup config check /etc/topup/topup.yaml

echo "== starting the service"
# It checks the factory, and later screens the treasury against the sanctions oracle, at the
# finalized block, which Anvil keeps eight blocks behind the head. The oracle was deployed last.
wait_for "the contracts at the finalized block" \
    deployed_at_finalized "$(jq -er .sanctions_oracle "$tmp/contracts.json")"
"${compose[@]}" up -d topup topup-tls
service_url="http://$("${compose[@]}" port topup 8080)"
wait_for "GET /healthz" curl -fsS "$service_url/healthz"

echo "== creating the sandbox account through POST /v1/admin/accounts"
# Signed for the service's public origin (http://topup:8080), sent to its published port. The
# response carries the account's first test key, shown once.
jq -n --arg name "$slug" --arg today "$(date -u +%F)" \
    '{name: $name, contact: {name: "Sandbox", email: "sandbox@example.com"},
      due_diligence: {reference: "sandbox", reviewed_at: $today, reviewed_by: "run-local.sh"},
      charges_enabled: false, reason: "local sandbox"}' \
    >"$tmp/product.json"
mapfile -t headers < <("$root/deploy/runbooks/sign-admin-request.sh" POST \
    http://topup:8080/v1/admin/accounts "$tmp/product.json" "$tmp/admin.pem" "$admin_key_id")
curl --fail-with-body -sS -X POST -H 'content-type: application/json' \
    -H "${headers[0]}" -H "${headers[1]}" -H "${headers[2]}" \
    --data-binary @"$tmp/product.json" "$service_url/v1/admin/accounts" >"$tmp/account.json"
account=$(jq -er .id "$tmp/account.json")
(umask 077 && jq -jer '.api_keys[0].secret' "$tmp/account.json" >"$tmp/product.key")
echo "created $account"
mkdir -p "$tmp/home"

# Runs a repository Python script in the product container on the compose network.
run_product() {
    local socket=()
    if [[ "$1" == --docker-socket ]]; then
        socket=(--group-add "$(stat -c %g /var/run/docker.sock)"
            -v /var/run/docker.sock:/var/run/docker.sock)
        shift
    fi
    docker run --rm -i --name "$client" --network "${project}_default" --network-alias product \
        --user "$(id -u):$(id -g)" "${socket[@]}" -v "$root:/repo:ro" -v "$tmp:/sandbox" \
        -e HOME=/sandbox/home -e UV_CACHE_DIR=/sandbox/uv-cache \
        -e UV_PROJECT_ENVIRONMENT=/sandbox/venv -e UV_PYTHON_DOWNLOADS=never \
        -e SSL_CERT_FILE=/sandbox/tls/ca.pem \
        -e PYTHONDONTWRITEBYTECODE=1 -e PYTHONPATH=/repo/deploy/product -w /repo "$client_image" \
        uv run --locked --project sdk/python --quiet python "$@"
}

# The product's side of the sandbox: its files and the addresses it reaches the stack at.
product_dir=/sandbox api_base=https://topup-tls:8443 product_rpc_url=http://anvil:8545
if [[ "$mode" == up ]]; then
    # The app runs on this machine, where test mode takes loopback HTTP.
    product_dir=$tmp api_base=$service_url product_rpc_url=$host_rpc_url
    # Its output addresses a merchant with an operator and a wallet; errors go to stderr.
    run_product() {
        env -u PHALA_PAY_API_KEY -u PHALA_PAY_PINS UV_PROJECT_ENVIRONMENT="$tmp/venv" \
            uv run --locked --no-editable --project "$root/sdk/python" --quiet python "$@" >>"$tmp/setup.log"
    }
fi

echo "== setting the account up with phala-pay setup"
# The simulator's quote is no genuine TDX evidence, so nothing can verify it: test mode's flag.
mkdir "$tmp/shop"
setup=(-m phala_pay setup --api-base "$api_base" --env-file "$product_dir/shop/.env"
    --treasury "11155111:$owner" --accept "11155111:$asset" --allow-unverified-test-keys)
status=0
run_product "${setup[@]}" <"$tmp/product.key" || status=$?
((status == 2)) || { echo "expected setup to wait for the treasury's signature" >&2; exit 1; }
signature=$(cast wallet sign --private-key "$ANVIL_PRIVATE_KEY" \
    "$(cat "$tmp"/shop/.phala-pay/test.treasury-*.txt)")
run_product "${setup[@]}" --signature "11155111:$signature" </dev/null
run_product "${setup[@]}" </dev/null >/dev/null
# Setup revoked the first key; the steps below administer the account with its replacement.
tr -d '\n' <"$tmp/shop/.phala-pay/test.admin-key" >"$tmp/product.key"
run_product - "$product_dir/shop/.env" "$asset" <<'PYTHON'
import sys
from pathlib import Path
from phala_pay import PhalaPay
from phala_pay._local_webhooks import read_env

with PhalaPay.from_env(read_env(Path(sys.argv[1]))) as pay:
    quote = pay.quotes.create(
        client_reference_id="setup", amount=2500, chain_id=11155111, asset=sys.argv[2]
    )
    print(f"the env file quotes: {quote.id}")
PYTHON

jq -n \
    --arg account "$account" \
    --arg factory "$factory" --arg implementation "$implementation" \
    --arg token "$(jq -er .test_token "$tmp/contracts.json")" \
    --arg unsupported "$(jq -er .unsupported_token "$tmp/contracts.json")" \
    --arg api_base "$api_base" --arg rpc_url "$product_rpc_url" --arg key_file "$product_dir/product.key" \
    --arg public_url "$public_url" --arg asset "$asset" --arg payer "$owner" --arg topup "$project-topup-1" \
    '{service_url: $api_base, account: $account,
      api_key_file: $key_file, factory: $factory, implementation: $implementation,
      chains: [{chain_id: 11155111, name: "Sepolia", rpc_url: $rpc_url,
        treasury: $payer, test_tokens: [{symbol: ($asset | ascii_upcase), address: $token}]}],
      unsupported_token: $unsupported,
      listen_host: "0.0.0.0", listen_port: 8089, public_url: $public_url, payer: $payer,
      restart_command: ["python", "/repo/deploy/sandbox/scenarios/docker_restart.py", $topup]}' \
    >"$tmp/sandbox.json"
if [[ "$mode" == up ]]; then
    : >"$tmp/ready"
    next_steps
    exit
fi

# The header file keeps the key out of argv.
(umask 077 && printf 'authorization: Bearer %s\n' "$(<"$tmp/product.key")" >"$tmp/auth.header")

echo "== registering the product's webhook endpoint through POST /v1/webhook_endpoints"
# The merchant registers its endpoints with its key.
jq -n --arg url "$public_url/webhooks" '{url: $url, enabled_events: ["*"]}' >"$tmp/endpoint.json"
curl --fail-with-body -sS -X POST -H 'content-type: application/json' -H @"$tmp/auth.header" \
    --data-binary @"$tmp/endpoint.json" "$service_url/v1/webhook_endpoints" >/dev/null

echo "== running the SDK integration example"
run_product deploy/sandbox/smoke.py --config /sandbox/sandbox.json

echo "== serving the reference product and driving one deposit through it"
run_product -m reference_product --config /sandbox/sandbox.json

echo "== running sandbox scenarios"
scenarios=(deploy/sandbox/scenarios/run.py --config /sandbox/sandbox.json)
restart=$(($# == 0))
others=()
for name in "$@"; do
    if [[ "$name" == restart_mid_flow ]]; then restart=1; else others+=("$name"); fi
done
status=0
if (($# == 0)); then
    run_product "${scenarios[@]}" --skip restart_mid_flow || status=1
elif ((${#others[@]})); then
    run_product "${scenarios[@]}" "${others[@]}" || status=1
fi
if ((restart)); then
    # Only this scenario gets the Docker socket, which it uses to restart the local service.
    run_product --docker-socket "${scenarios[@]}" restart_mid_flow || status=1
fi
exit "$status"
