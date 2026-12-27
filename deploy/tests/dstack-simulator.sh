#!/usr/bin/env bash
# The dstack adapter's key, signature and attestation tests on the pinned dstack simulator
# (crates/adapters/tests/dstack_simulator.rs), which skip without DSTACK_SIMULATOR_ENDPOINT.
# Only this test gets the endpoint: the API tests expect no guest agent, and assert 503.
set -euo pipefail
root="$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)"
image=${1:?usage: dstack-simulator.sh SIMULATOR_IMAGE (built from deploy/local/Dockerfile.dstack-simulator)}
name="topup-dstack-simulator-$(date +%s)-$$"
cleanup() {
    docker rm -fv "$name" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
# Expose only the simulator's internal API on an ephemeral loopback port.
docker run -d --name "$name" -p 127.0.0.1::8090 "$image" sh -ceu \
    'sed -i '\''/\[internal\]/,/\[external\]/{s|address = "unix:/var/run/dstack.sock"|address = "0.0.0.0"\nport = 8090|;}'\'' dstack.toml; exec dstack-simulator --config dstack.toml' >/dev/null
port=$(docker port "$name" 8090/tcp | cut -d: -f2)
export DSTACK_SIMULATOR_ENDPOINT="http://127.0.0.1:$port"
for attempt in $(seq 1 60); do
    if curl --silent --fail --max-time 2 --header Content-Type:application/json --data '{}' "$DSTACK_SIMULATOR_ENDPOINT/Info" >/dev/null; then break; fi
    if [[ "$attempt" == 60 ]]; then echo "local dstack simulator did not become ready" >&2; exit 1; fi
    sleep 1
done
cd "$root"
timeout 1200 cargo test --workspace --locked --all-features --test dstack_simulator -- --nocapture
