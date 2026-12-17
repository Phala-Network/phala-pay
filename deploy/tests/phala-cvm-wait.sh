#!/usr/bin/env bash
# deploy/phala-cvm.sh wait against a stub Phala Cloud CLI that answers `cvms get` with a sequence of
# CVM states, each with instance_id null as Phala Cloud reports it: an upgrade waits for the CVM to
# run a new compose; a provision (--unsealed) for it to settle with a new compose, in any status.
# Neither accepts a CVM still in progress or with the previous compose, and both stop at their absolute
# deadline. And deploy/phala-cvm.sh instance-id reads the instance id from an attestation's event log,
# which must name exactly one.
set -euo pipefail

root=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM
mkdir -p "$tmp/deploy" "$tmp/bin"
cp "$root/deploy/deadline.sh" "$root/deploy/phala-cvm.sh" "$tmp/deploy/"
# The stub answers the Nth `cvms get` with line N of STUB_STATES, then repeats the last line.
cat >"$tmp/deploy/phala" <<'STUB'
#!/usr/bin/env bash
[[ "$*" == "cvms get cvm-1 --json" ]] || exit 1
count=$(($(cat "$STUB_COUNT") + 1))
echo "$count" >"$STUB_COUNT"
mapfile -t states <"$STUB_STATES"
((count <= ${#states[@]})) || count=${#states[@]}
printf '%s\n' "${states[count - 1]}"
STUB
printf '#!/bin/sh\n/bin/sleep 0.05\n' >"$tmp/bin/sleep"
export CVM_WAIT_SECONDS=3
chmod +x "$tmp/deploy/phala" "$tmp/bin/sleep"
export PATH="$tmp/bin:$PATH" STUB_COUNT="$tmp/count" STUB_STATES="$tmp/states"

# state STATUS IN_PROGRESS HASH: one `cvms get` answer.
state() {
    jq -nc --arg status "$1" --argjson in_progress "$2" --arg hash "$3" \
        '{status: $status, in_progress: $in_progress, compose_hash: $hash, instance_id: null}'
}
fail() {
    echo "phala-cvm wait: $*" >&2
    exit 1
}
# wait_for ARGS... with the states on stdin, each a JSON object: the CVM JSON it accepts, on stdout.
# It runs in a pipeline's subshell, so a bad state leaves no poll and no error for the checks below.
wait_for() {
    echo 0 >"$STUB_COUNT"
    : >"$tmp/err"
    cat >"$STUB_STATES"
    jq -es 'all(type == "object")' "$STUB_STATES" >/dev/null || fail "a stub state is not a JSON object"
    "$tmp/deploy/phala-cvm.sh" wait "$@" 2>"$tmp/err"
}
# accepted CASE OUTPUT STATE POLLS: the wait accepted exactly STATE, at poll POLLS.
accepted() {
    [[ "$(jq -c . <<<"$2")" == "$3" && "$(cat "$STUB_COUNT")" == "$4" ]] ||
        fail "$1: accepted '$2' at poll $(cat "$STUB_COUNT"), not '$3' at poll $4"
}
# timed_out CASE OUTCOME: the wait failed only by timing out, at the stage deadline, waiting for OUTCOME.
timed_out() {
    if ! grep -q "deadline expired" "$tmp/err" ||
        ! grep -qx "::error::CVM cvm-1 did not $2" "$tmp/err"; then
        fail "$1: did not time out waiting to $2 ($(tail -1 "$tmp/err"))"
    fi
}
new=0xAB12 old=0xcd34

# A provision accepts a settled CVM with the new compose, in any status.
settled=$(state error false "$new")
output=$({ state starting true "$new"; echo "$settled"; } | wait_for --unsealed cvm-1) ||
    fail "a provision refused the settled CVM: $(tail -1 "$tmp/err")"
accepted "a provision" "$output" "$settled" 2
redeployed=$(state stopped false ab12)
output=$({ state error false "$old"; state error true ab12; echo "$redeployed"; } |
    wait_for --unsealed cvm-1 cd34) || fail "a provision's redeploy refused its new compose: $(tail -1 "$tmp/err")"
accepted "a provision's redeploy" "$output" "$redeployed" 3
! state starting true "$new" | wait_for --unsealed cvm-1 >/dev/null || fail "a provision accepted a CVM in progress"
timed_out "a CVM in progress" "settle with a new compose"
! state error false "$old" | wait_for --unsealed cvm-1 cd34 >/dev/null || fail "a provision accepted the previous compose"
timed_out "a provision's redeploy with the previous compose" "settle with a new compose"

# An upgrade accepts only a settled CVM running the new compose.
running=$(state running false "$new")
output=$({ state error false "$new"; state running true "$new"; echo "$running"; } | wait_for cvm-1) ||
    fail "an upgrade refused the running CVM: $(tail -1 "$tmp/err")"
accepted "an upgrade" "$output" "$running" 3
! state error false "$new" | wait_for cvm-1 >/dev/null || fail "an upgrade accepted a CVM that does not run"
timed_out "an upgrade of a CVM that does not run" "run a new compose"
! state running true "$new" | wait_for cvm-1 >/dev/null || fail "an upgrade accepted a CVM in progress"
timed_out "an upgrade in progress" "run a new compose"
! state running false "$old" | wait_for cvm-1 cd34 >/dev/null || fail "an upgrade accepted the previous compose"
timed_out "an upgrade with the previous compose" "run a new compose"

# Compose-file PATCH is asynchronous: an old settled compose must not satisfy the read-back.
expected=$(printf 'ab%.0s' {1..32})
foreign=$(printf 'cd%.0s' {1..32})
running=$(state running false "0x${expected^^}")
output=$({ state running false "$foreign"; state running true "$expected"; echo "$running"; } |
    wait_for --compose-hash "$expected" cvm-1) || fail "exact-hash upgrade refused its compose"
accepted "exact-hash upgrade" "$output" "$running" 3
# An idempotent update may have the same hash as before; it still settles successfully.
output=$(echo "$running" | wait_for --compose-hash "$expected" cvm-1) || fail "idempotent update refused"
accepted "idempotent update" "$output" "$running" 1
settled=$(state error false "$expected")
output=$(echo "$settled" | wait_for --unsealed --compose-hash "$expected" cvm-1) || fail "unsealed exact hash refused"
accepted "unsealed exact hash" "$output" "$settled" 1
! state running false "$foreign" | wait_for --compose-hash "$expected" cvm-1 >/dev/null || fail "accepted a foreign hash"
timed_out "foreign compose" "settle with compose hash $expected"
! state running false "$expected" | wait_for --compose-hash invalid cvm-1 >/dev/null || fail "accepted malformed expected hash"
grep -qF -- '--compose-hash requires a SHA-256 hash' "$tmp/err"

# instance-id: the event log's single instance-id event, as 40 lowercase hex digits.
# attestation EVENT... : an attestation whose event log has each instance-id EVENT payload.
attestation() {
    jq -n '{tcb_info: {event_log: ([{event: "compose-hash", event_payload: "ab12"}]
        + [$ARGS.positional[] | {event: "instance-id", event_payload: .}])}}' --args "$@" >"$tmp/attestation.json"
}
id=$(printf 'A%.0s' {1..40})
attestation "$id"
[[ "$("$tmp/deploy/phala-cvm.sh" instance-id "$tmp/attestation.json")" == "$(printf 'a%.0s' {1..40})" ]] ||
    fail "instance-id did not read the event log's instance id"
for events in "" "$id $id" "${id}0"; do
    # shellcheck disable=SC2086 # each word an event
    attestation $events
    ! "$tmp/deploy/phala-cvm.sh" instance-id "$tmp/attestation.json" >/dev/null 2>&1 ||
        fail "instance-id accepted the events '$events'"
done

# The handoff can race the reboot. Keep converging through transport and startup-owner failures.
export BASE_PAUSE_FILE="$tmp/lease" GITHUB_RUN_ID=1 GITHUB_RUN_ATTEMPT=1 PUBLIC_URL=https://example.invalid
jq -nc '{owner:"1-1",paused_scopes:["mutations"],expires_at:(now+200)}' >"$BASE_PAUSE_FILE"
cat >"$tmp/deploy/instance-pause.sh" <<'STUB'
#!/usr/bin/env bash
if [[ ! -e "$BASE_PAUSE_FILE.retry" ]]; then
    touch "$BASE_PAUSE_FILE.retry"
    exit 7
fi
echo '400 another deployment owns the active pause' >&2
exit 22
STUB
chmod +x "$tmp/deploy/instance-pause.sh"
output=$({ state updating true "$old"; state starting true "$new"; state running false "$new"; } |
    CVM_WAIT_SECONDS=30 wait_for cvm-1 "$old") || fail "a reboot interrupted convergence"
[[ $(grep -c '::warning::Maintenance renewal failed' "$tmp/err") == 2 ]] || fail "missing renewal warnings"
grep -q 'another deployment owns' "$tmp/err" || fail "missing startup conflict"
export VARIANT=export
{ state updating true "$old"; state stopped false "$new"; } | wait_for --unsealed cvm-1 "$old" >/dev/null ||
    fail "export convergence failed"
if grep -q 'Renewing' "$tmp/err"; then fail "attempted to renew on fenced exporter"; fi

# A timeout rechecks the operation before requesting cancellation with the exact correlation ID.
unset BASE_PAUSE_FILE
cat >"$tmp/deploy/phala" <<'STUB'
#!/usr/bin/env bash
if [[ "$*" == 'api /cvms/cvm-1/operations?correlation_id=fixture-id' ]]; then
    if [[ -e "$STUB_COUNT.advance" ]]; then
        if [[ -n "$STUB_TERMINAL" ]]; then
            jq -nc --arg status "$STUB_TERMINAL" --arg reason "$STUB_REASON" '
                {items:[{status:$status, correlation_id:"fixture-id", finality_wait:null,
                    failure_reason:(if $reason == "" then null else $reason end)}]}'
            exit 0
        fi
        echo '{"items":[{"status":"in_progress","correlation_id":"fixture-id","finality_wait":{"phase":"applying"}}]}'
        exit 0
    fi
    echo '{"items":[{"status":"in_progress","correlation_id":"fixture-id","finality_wait":{"phase":"awaiting_finality"}}]}'
elif [[ "$*" == 'api /cvms/cvm-1/operations/cancel -X POST -F correlation_id=fixture-id' ]]; then
    echo '{"cancelled":false}'
    touch "$STUB_COUNT.cancel"
else exit 1; fi
STUB
if CLOUD_FINALITY_SECONDS=1 "$tmp/deploy/phala-cvm.sh" cloud-finality cvm-1 fixture-id 2>"$tmp/err"; then
    fail "accepted a timed-out finality wait"
fi
[[ -f "$STUB_COUNT.cancel" ]] || fail "missing cancellation attempt"
grep -q '::error::.*may apply unpaused.*onchain-kms-upgrade.md' "$tmp/err" || fail "missing recovery instructions"

# Recheck after a failed renewal can discover that apply has already started.
unset VARIANT
export BASE_PAUSE_FILE="$tmp/lease"
cat >"$tmp/deploy/instance-pause.sh" <<'STUB'
#!/usr/bin/env bash
touch "$STUB_COUNT.advance"
exit 7
STUB
rm "$STUB_COUNT.cancel"
"$tmp/deploy/phala-cvm.sh" cloud-finality cvm-1 fixture-id 2>"$tmp/err" || fail "failed a concurrent handoff"
[[ ! -e "$STUB_COUNT.cancel" ]] || fail "cancelled an applying update"
grep -q '::warning::Maintenance renewal failed' "$tmp/err" || fail "missing handoff warning"

check_terminal() {
    local status=$1 reason=$2 expected=$3
    rm "$STUB_COUNT.advance"
    if STUB_TERMINAL="$status" STUB_REASON="$reason" "$tmp/deploy/phala-cvm.sh" cloud-finality cvm-1 fixture-id 2>"$tmp/err"; then
        fail "accepted a $status update ($reason)"
    fi
    [[ ! -e "$STUB_COUNT.cancel" ]] || fail "requested cancellation of a $status update"
    grep -q "$expected" "$tmp/err" || fail "wrong outcome for $status ($reason)"
}

check_terminal failed cancelled 'Cloud cancelled update fixture-id'
for reason in tx_dropped tx_reverted registration_removed superseded outdated; do
    check_terminal failed "$reason" 'Cloud update fixture-id failed and did not apply'
done
warning='Cancellation unconfirmed.*may apply unpaused.*onchain-kms-upgrade.md'
for reason in apply_failed boot_failed unknown ''; do
    check_terminal failed "$reason" "$warning"
done
check_terminal cancelled '' "$warning"
check_terminal cancelled cancelled "$warning"

echo "CVM wait test passed"
