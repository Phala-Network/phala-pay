#!/usr/bin/env bash
# Phala Cloud CVM steps of .github/workflows/deploy.yml, with the locked CLI (deploy/phala: Phala
# Cloud CLI 1.3.1; PHALA_CLOUD_API_KEY and PHALA_CLOUD_DIR come from the environment).
#
# Usage:
#   deploy/phala-cvm.sh provision-prepare REQUEST_JSON OUT ENVIRONMENT_DIR
#   deploy/phala-cvm.sh provision-commit TX PREPARE_JSON ENVIRONMENT_DIR
#   deploy/phala-cvm.sh compose-prepare CVM_ID COMPOSE PRE_LAUNCH PORT_POLICY_JSON OUT ENVIRONMENT_DIR
#   deploy/phala-cvm.sh compose-commit CVM_ID HASH TX|already-registered PREPARE_JSON ENVIRONMENT_DIR
#                                                    Base KMS only, Safe signs outside CI;
#                                                    deploy/runbooks/onchain-kms-upgrade.md
#   deploy/phala-cvm.sh get CVM_ID >cvm.json
#   deploy/phala-cvm.sh url CVM_JSON PORT            the gateway URL of PORT
#   deploy/phala-cvm.sh gateway-domain CVM_JSON      the CVM's gateway host, gateway.BASE_DOMAIN: a
#                                                    custom domain's CNAME target
#   deploy/phala-cvm.sh deploy OUTPUT CLI_ARGS...    `deploy --json`; its output goes to the log, its
#                                                    JSON object to OUTPUT, and it must succeed
#   deploy/phala-cvm.sh compose-update CVM_ID COMPOSE PRE_LAUNCH PORT_POLICY_JSON OUT
#                                                    preserve the sealed env, provision and commit
#                                                    one app-compose; OUT holds the provision JSON
#   deploy/phala-cvm.sh os-image CVM_ID IMAGE >cvm.json
#                                                    change the OS image, then wait for it to run,
#                                                    settled (15 minutes including the PATCH)
#   deploy/phala-cvm.sh cloud-finality CVM_ID CORRELATION_ID
#   deploy/phala-cvm.sh wait [--unsealed] [--compose-hash HASH] CVM_ID [PREVIOUS_HASH] >cvm.json
#                                                    until the CVM runs, settled, with a compose hash
#                                                    other than PREVIOUS_HASH (15 minutes); with
#                                                    --unsealed, settled in any status
#                                                    --compose-hash waits for exactly that hash
#   deploy/phala-cvm.sh attestation CVM_ID HASH >attestation.json
#                                                    until the attestation reports compose hash HASH
#                                                    (10 minutes; an upgrade attests late): the CVM
#                                                    booted that compose
#   deploy/phala-cvm.sh instance-id ATTESTATION_JSON the instance id, from the event log's single
#                                                    instance-id event
#   deploy/phala-cvm.sh healthz URL                  until URL/healthz answers 200 (10 minutes)
set -euo pipefail

# shellcheck source=deploy/deadline.sh
source "$(dirname -- "$0")/deadline.sh"

phala() {
    stage_call 30 "$(dirname -- "$0")/phala" "$@"
}

# Only renew an existing Base topup lease. Leave five minutes for polling and retries.
renew_pause() {
    [[ -n "${BASE_PAUSE_FILE:-}" ]] || return 0
    local owner="$GITHUB_RUN_ID-$GITHUB_RUN_ATTEMPT" remaining
    remaining=$(jq -er --arg owner "$owner" 'select(.owner == $owner and .paused_scopes == ["mutations"])
        | (.expires_at - now | floor)' "$BASE_PAUSE_FILE") || { echo "Invalid maintenance lease" >&2; return 1; }
    [[ "${1:-}" == force ]] || ((remaining <= 300)) || return 0
    echo "Renewing mutation pause for $owner" >&2
    if ! stage_call 65 "$(dirname -- "$0")/instance-pause.sh" pause "$PUBLIC_URL" "$owner" >"$BASE_PAUSE_FILE.next" ||
        ! jq -e --arg owner "$owner" '.owner == $owner and .paused_scopes == ["mutations"] and
            (.expires_at | numbers) > now + 300' "$BASE_PAUSE_FILE.next" >/dev/null; then
        return 1
    fi
    mv "$BASE_PAUSE_FILE.next" "$BASE_PAUSE_FILE"
}

# After handoff the old process can disappear or the replacement can own a startup pause.
renew_during_apply() {
    renew_pause "$@" || echo "::warning::Maintenance renewal failed during apply. Continuing CVM convergence through reboot." >&2
}

cloud_operation() {
    local operations
    operations=$(phala api "/cvms/$1/operations?correlation_id=$2") || return 1
    jq -esc --arg id "$2" '[.[].items[] | select(.correlation_id == $id)] | select(length == 1) | .[0]' <<<"$operations"
}

# The cancel endpoint also accepts executing operations. Recheck immediately before POST.
cancel_finality_wait() {
    local operation result failure_reason
    stage_start cloud-cancel 60
    if operation=$(cloud_operation "$1" "$2") &&
        jq -e '.status == "completed" or (.status == "in_progress" and .finality_wait.phase == "applying")' <<<"$operation" >/dev/null; then
        echo "::warning::Cloud left finality during the last poll. Continuing through reboot." >&2
        return 0
    fi
    # Cloud can infer a cancelled status from a newer operation. Only a failed
    # finality record carries the reason that confirms how this wait ended.
    failure_reason=$(jq -r 'select(.status == "failed") | .failure_reason // empty' <<<"$operation")
    if jq -e '.status == "in_progress" and .finality_wait.phase == "awaiting_finality"' <<<"$operation" >/dev/null &&
        result=$(phala api "/cvms/$1/operations/cancel" -X POST -F "correlation_id=$2") &&
        jq -se --arg id "$2" 'length == 1 and .[0].cancelled == true and .[0].correlation_id == $id' <<<"$result" >/dev/null; then
        failure_reason=cancelled
    fi
    case "$failure_reason" in
        tx_dropped | tx_reverted | registration_removed | superseded | outdated)
            echo "::error::$3. Cloud update $2 failed and did not apply ($failure_reason)." >&2 ;;
        cancelled) echo "::error::$3. Cloud cancelled update $2. The on-chain registration remains valid." >&2 ;;
        *) echo "::error::$3. Cancellation unconfirmed. Treat Cloud update $2 as still pending. It may apply unpaused. See deploy/runbooks/onchain-kms-upgrade.md." >&2 ;;
    esac
    exit 1
}

# The compose hash of a `cvms get` or attestation document: lowercase hex without 0x.
normal_hash='ascii_downcase | ltrimstr("0x")'

command=${1:-}
shift || true
case "$command" in
    provision-prepare | provision-commit | compose-prepare | compose-commit)
        exec "$(dirname -- "$0")/phala-onchain.sh" "$command" "$@"
        ;;
    get)
        stage_start get 60
        phala cvms get "$1" --json
        ;;
    url)
        jq -er --arg port "$2" '"https://\(.app_id | ltrimstr("0x"))-\($port).\(.gateway.base_domain)"' "$1"
        ;;
    gateway-domain)
        jq -er '"gateway.\(.gateway.base_domain)"' "$1"
        ;;
    deploy)
        stage_start deploy 300
        output=$1
        shift
        # `deploy --json` writes `Provisioning CVM ...` before the JSON object on a new CVM.
        # Keep the CLI's machine-readable stdout separate from stage diagnostics on stderr.  The
        # deadline wrapper reports elapsed time on stderr; merging both streams makes jq parse the
        # diagnostic line as if it were part of the JSON response.
        # On failure the CLI's --json error (code, message, request id) is on stdout: show it.
        status=0
        stage_call 300 "$(dirname -- "$0")/phala" deploy --json "$@" >"$output.raw" || status=$?
        cat "$output.raw" >&2
        ((status == 0)) || exit "$status"
        sed -n '/^{/,$p' "$output.raw" >"$output"
        jq -e '.success == true' "$output" >/dev/null
        ;;
    compose-update)
        [[ $# -eq 5 && "$1" =~ ^[A-Za-z0-9_-]+$ ]] || {
            echo "usage: $0 compose-update CVM_ID COMPOSE PRE_LAUNCH PORT_POLICY_JSON OUT" >&2
            exit 64
        }
        cvm_id=$1 compose=$2 pre_launch=$3 policy=$4 output=$5
        jq -en --argjson policy "$policy" '$policy | type == "object" and
            keys == ["ports", "restrict_mode"] and .restrict_mode == false and
            (.ports | type == "array" and all(type == "object" and keys == ["port", "pp"] and
                (.port | type == "number" and floor == . and . >= 1 and . <= 65535) and
                (.pp | type == "boolean"))) and
            ([.ports[].port] | length == (unique | length))' >/dev/null || {
            echo "invalid port policy (restrict_mode must remain false)" >&2
            exit 64
        }
        [[ -r "$compose" && -r "$pre_launch" ]] || {
            echo "compose and pre-launch script must be readable files" >&2
            exit 64
        }
        stage_start compose-update "${COMPOSE_UPDATE_SECONDS:-300}"
        # Raw API JSON goes to files; print errors even when the CLI puts them on stdout (#466).
        status=0
        phala cvms get "$cvm_id" --json >"$output.cvm.json" || status=$?
        if ((status != 0)); then cat "$output.cvm.json" >&2; exit "$status"; fi
        current_hash=$(jq -er '.compose_hash
            | select(type == "string" and test("^(0x)?[0-9a-fA-F]{64}$"))
            | '"$normal_hash" "$output.cvm.json") || {
            echo "CVM returned no valid current compose hash" >&2
            exit 1
        }
        status=0
        phala api "/cvms/$cvm_id/compose_file" >"$output.current.json" || status=$?
        if ((status != 0)); then cat "$output.current.json" >&2; exit "$status"; fi
        # Keep the current app-compose, including allowed_envs and all KMS/storage settings.
        # No encrypted_env, env_keys, or update_env_vars: the sealed environment stays untouched.
        jq -e --rawfile compose "$compose" --rawfile pre_launch "$pre_launch" --argjson policy "$policy" '
            select(type == "object" and (.docker_compose_file | type == "string")
                and (has("encrypted_env") | not) and (has("env_keys") | not)
                and (has("update_env_vars") | not))
            | .docker_compose_file = $compose | .pre_launch_script = $pre_launch
            | .port_policy = $policy | .public_logs = false | .public_sysinfo = false
        ' "$output.current.json" >"$output.request.json" || {
            cat "$output.current.json" >&2
            echo "invalid current app-compose response" >&2
            exit 1
        }
        status=0
        phala api "/cvms/$cvm_id/compose_file/provision" -X POST --input "$output.request.json" >"$output" || status=$?
        cat "$output" >&2
        ((status == 0)) || exit "$status"
        hash=$(jq -er '.compose_hash | select(type == "string" and test("^(0x)?[0-9a-fA-F]{64}$"))' "$output") || {
            echo "compose provision returned no valid compose hash" >&2
            exit 1
        }
        # Registration alone does not prove this CVM runs the target compose (for example, rollback).
        if jq -e --arg current "$current_hash" '.compose_hash | '"$normal_hash"' | . == $current' "$output" >/dev/null; then
            echo "compose hash $current_hash unchanged; nothing to commit" >&2
            exit 0
        fi
        jq -n --arg hash "$hash" '{compose_hash: $hash}' >"$output.commit.json"
        status=0
        response=$(phala api "/cvms/$cvm_id/compose_file" -X PATCH --input "$output.commit.json") || status=$?
        [[ -z "$response" ]] || printf '%s\n' "$response" >&2
        ((status == 0)) || exit "$status"
        ;;
    os-image)
        [[ $# -eq 2 && "$1" =~ ^[A-Za-z0-9_-]+$ && "$2" =~ ^[A-Za-z0-9._-]+$ ]] || {
            echo "usage: $0 os-image CVM_ID IMAGE" >&2
            exit 64
        }
        stage_start os-image "${OS_IMAGE_WAIT_SECONDS:-900}"
        # CLI 1.3.1's raw API sends this JSON body; Cloud
        # responds 202 with no body and reboots the same CVM, retaining app/KMS identity.
        status=0
        response=$(phala api "/cvms/$1/os-image" -X PATCH -F "os_image_name=$2") || status=$?
        [[ -z "$response" ]] || printf '%s\n' "$response" >&2
        ((status == 0)) || exit "$status"
        operation_started=false
        while stage_remaining; do
            status=0
            cvm=$(phala cvms get "$1" --json) || status=$?
            if ((status == 0)); then
                jq -r '"status=\(.status) in_progress=\(.in_progress) os_image=\(.os.name)"' \
                    <<<"$cvm" >&2 || true
                # Cloud can publish the new image name before the reboot starts. Require a
                # busy/non-running observation before accepting its settled running state.
                if jq -e '.in_progress == true or
                    ((.status | type) == "string" and .status != "running")' <<<"$cvm" >/dev/null; then
                    operation_started=true
                fi
                if [[ "$operation_started" == true ]] && jq -e --arg image "$2" \
                    '.os.name == $image and .status == "running" and .in_progress == false' \
                    <<<"$cvm" >/dev/null; then
                    printf '%s\n' "$cvm"
                    exit 0
                fi
            else
                # --json errors are on stdout, just as with `deploy --json` (#466).
                [[ -z "$cvm" ]] || printf '%s\n' "$cvm" >&2
            fi
            stage_sleep 15
        done
        stage_expired
        echo "::error::CVM $1 did not run OS image $2" >&2
        exit 1
        ;;
    cloud-finality)
        [[ $# == 2 && "$1" =~ ^[A-Za-z0-9_-]+$ && "$2" =~ ^[A-Za-z0-9_-]{1,100}$ ]] || exit 64
        stage_start cloud-finality "${CLOUD_FINALITY_SECONDS:-2400}"
        while true; do
            if operation=$(cloud_operation "$1" "$2"); then
                case $(jq -r '.status' <<<"$operation") in
                    completed) break ;;
                    in_progress)
                        [[ $(jq -r '.finality_wait.phase' <<<"$operation") == awaiting_finality ]] || break
                        ;;
                    *) echo "::error::Cloud update $2 failed or returned an unexpected status" >&2; exit 1 ;;
                esac
            else
                echo "Waiting for Cloud operation $2" >&2
            fi
            if ! renew_pause; then
                cancel_finality_wait "$1" "$2" "Maintenance renewal failed during Cloud finality"
                break
            fi
            if [[ -n "$operation" ]]; then
                policy=$(jq -r '.finality_wait.finality.policy_block_number | numbers' <<<"$operation")
                finalized=$(stage_call 30 node "$(dirname -- "$0")/tools/onchain-kms.mjs" finalized-block) || finalized=unknown
                echo "Cloud awaiting_finality policy_block_number=${policy:-unknown} finalized=$finalized" >&2
            fi
            stage_sleep 15
            if ! stage_remaining; then
                cancel_finality_wait "$1" "$2" "stage=cloud-finality deadline expired"
                break
            fi
        done
        stage_start cloud-handoff 65
        renew_during_apply force
        ;;
    wait)
        # Settled: no operation in progress, with a new compose. A provision (--unsealed) only
        # creates the CVM: an unsealed CVM's app-compose fails until its owner seals the secrets
        # (topup's PostgreSQL refuses to start without the storage credentials), and Phala Cloud
        # shows it as error, so it is accepted in any status. Whether it booted the compose is the
        # attestation's to say (attestation, then instance-id): `cvms get` reports instance_id
        # null in practice. The upgrade after the sealing proves the CVM: running, /healthz, the
        # attestation, the certificate.
        accepted='(.in_progress | not) and ((.compose_hash | '"$normal_hash"') != $previous)'
        expected_hash=""
        if [[ "${1:-}" == --unsealed ]]; then
            shift
            outcome="settle with a new compose"
        else
            accepted='.status == "running" and '$accepted outcome="run a new compose"
        fi
        if [[ "${1:-}" == --compose-hash ]]; then
            expected_hash=$(jq -ner --arg hash "${2:-}" '$hash | ascii_downcase | ltrimstr("0x")
                | select(test("^[0-9a-f]{64}$"))') || {
                echo "--compose-hash requires a SHA-256 hash" >&2
                exit 64
            }
            shift 2
            accepted+=' and ((.compose_hash | '"$normal_hash"') == $expected)'
            outcome="settle with compose hash $expected_hash"
        fi
        stage_start cvm-wait "${CVM_WAIT_SECONDS:-900}"
        while stage_remaining; do
            if cvm=$(phala cvms get "$1" --json); then
                jq -r '"status=\(.status) in_progress=\(.in_progress) compose_hash=\(.compose_hash)"' \
                    <<<"$cvm" >&2 || true
                if jq -e --arg previous "${2:-}" --arg expected "$expected_hash" "$accepted" <<<"$cvm" >/dev/null; then
                    printf '%s\n' "$cvm"
                    exit 0
                fi
            fi
            renew_during_apply
            stage_sleep 15
        done
        stage_expired
        echo "::error::CVM $1 did not $outcome" >&2
        exit 1
        ;;
    attestation)
        attested=""
        stage_start attestation "${ATTESTATION_WAIT_SECONDS:-600}"
        while stage_remaining; do
            if attestation=$(phala cvms attestation "$1" --json) &&
                attested=$(jq -r '[.tcb_info.event_log[]? | select(.event == "compose-hash")
                    | .event_payload][0] // "" | '"$normal_hash" <<<"$attestation") &&
                [[ "$attested" == "$2" ]]; then
                printf '%s\n' "$attestation"
                exit 0
            fi
            stage_sleep 15
        done
        stage_expired
        echo "::error::the attestation reports compose hash '${attested:-none}', not the deployed $2" >&2
        exit 1
        ;;
    instance-id)
        jq -er '[.tcb_info.event_log[]? | select(.event == "instance-id") | .event_payload | ascii_downcase
            | select(test("^[0-9a-f]{40}$"))] | select(length == 1)[0]' "$1" ||
            { echo "::error::the attestation's event log names no single instance id" >&2; exit 1; }
        ;;
    healthz)
        stage_start healthz "${HEALTH_WAIT_SECONDS:-600}"
        while stage_remaining; do
            status=$(stage_call 10 curl -sS -o /dev/null -w '%{http_code}' --connect-timeout 5 --max-time 10 \
                "$1/healthz") && [[ "$status" == 200 ]] && exit 0
            stage_sleep 10
        done
        stage_expired
        echo "::error::$1/healthz did not answer 200 (last status: ${status:-none})" >&2
        exit 1
        ;;
    *)
        echo "usage: $0 get|url|gateway-domain|deploy|compose-update|os-image|wait|attestation|instance-id|healthz ARGS..." >&2
        exit 64
        ;;
esac
