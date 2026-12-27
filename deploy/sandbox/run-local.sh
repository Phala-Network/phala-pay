#!/usr/bin/env bash
# Runs the Python SDK example, the reference product (deploy/product), and the sandbox scenarios
# against a disposable local stack: the attested compose with the deploy/local overlay, an Anvil chain,
# and stand-ins for the exchanges and the sanctions list, so no outage elsewhere fails a run.
# Everything it starts is removed on exit.
# Usage: deploy/sandbox/run-local.sh [SCENARIO ...]
#
# Requires docker compose, Foundry (forge, cast), jq, Python 3, curl, and OpenSSL 3.
# SANDBOX_PREBUILT=1 uses the stack's `:local` images as they are instead of building them.
set -euo pipefail

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
source "$root/deploy/contracts/common.sh"
for command in docker forge cast jq python3 curl openssl; do
    require_command "$command"
done

project="topup-sandbox-$$"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/topup-sandbox.XXXXXX")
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
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -addext 'basicConstraints=critical,CA:FALSE' -subj /CN=topup-tls \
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

echo "== building and starting postgres, dstack simulator, and anvil"
[[ "${SANDBOX_PREBUILT:-0}" == 1 ]] || "${compose[@]}" build postgres dstack-simulator topup
"${compose[@]}" up -d postgres dstack-simulator anvil
rpc_url="http://$("${compose[@]}" port anvil 8545)"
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

echo "== setting the account up with phala-pay setup"
# The simulator's quote is no genuine TDX evidence, so nothing can verify it: test mode's flag.
mkdir "$tmp/shop"
setup=(-m phala_pay setup --api-base https://topup-tls:8443 --env-file /sandbox/shop/.env
    --treasury "11155111:$owner" --accept 11155111:pha --allow-unverified-test-keys)
status=0
run_product "${setup[@]}" <"$tmp/product.key" || status=$?
((status == 2)) || { echo "expected setup to wait for the treasury's signature" >&2; exit 1; }
signature=$(cast wallet sign --private-key "$ANVIL_PRIVATE_KEY" \
    "$(cat "$tmp"/shop/.phala-pay/test.treasury-*.txt)")
run_product "${setup[@]}" --signature "11155111:$signature" </dev/null
run_product "${setup[@]}" </dev/null >/dev/null
# Setup revoked the first key; the steps below administer the account with its replacement.
tr -d '\n' <"$tmp/shop/.phala-pay/test.admin-key" >"$tmp/product.key"
run_product - <<'PYTHON'
from pathlib import Path
from phala_pay import PhalaPay
from phala_pay._local_webhooks import read_env

with PhalaPay.from_env(read_env(Path("/sandbox/shop/.env"))) as pay:
    quote = pay.quotes.create(
        client_reference_id="setup", amount=2500, chain_id=11155111, asset="pha"
    )
    print(f"the env file quotes: {quote.id}")
PYTHON
# The header file keeps the key out of argv.
(umask 077 && printf 'authorization: Bearer %s\n' "$(<"$tmp/product.key")" >"$tmp/auth.header")

echo "== registering the product's webhook endpoint through POST /v1/webhook_endpoints"
# The merchant registers its endpoints with its key.
jq -n --arg url "$public_url/webhooks" '{url: $url, enabled_events: ["*"]}' >"$tmp/endpoint.json"
curl --fail-with-body -sS -X POST -H 'content-type: application/json' -H @"$tmp/auth.header" \
    --data-binary @"$tmp/endpoint.json" "$service_url/v1/webhook_endpoints" >/dev/null

# Addresses as seen from the product container on the compose network.
jq -n \
    --arg account "$account" \
    --arg factory "$factory" --arg implementation "$implementation" \
    --arg token "$(jq -er .test_token "$tmp/contracts.json")" \
    --arg unsupported "$(jq -er .unsupported_token "$tmp/contracts.json")" \
    --arg public_url "$public_url" --arg payer "$owner" --arg topup "$project-topup-1" \
    '{service_url: "https://topup-tls:8443", account: $account,
      api_key_file: "/sandbox/product.key", factory: $factory, implementation: $implementation,
      chains: [{chain_id: 11155111, name: "Sepolia", rpc_url: "http://anvil:8545",
        treasury: $payer, test_tokens: [{symbol: "PHA", address: $token}]}],
      unsupported_token: $unsupported,
      listen_host: "0.0.0.0", listen_port: 8089, public_url: $public_url, payer: $payer,
      restart_command: ["python", "/repo/deploy/sandbox/scenarios/docker_restart.py", $topup]}' \
    >"$tmp/sandbox.json"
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
