#!/usr/bin/env bash
set -euo pipefail
source "$(dirname "$0")/../deadline.sh"
stage_start blocked-call 1
started=$SECONDS
if stage_call 30 bash -c 'sleep 20'; then
    echo 'blocked call escaped deadline' >&2; exit 1
else
    [[ $? == 124 ]] || exit 1
fi
((SECONDS - started <= 3))
if stage_remaining; then exit 1; fi
if stage_call 10 true; then exit 1; fi
echo 'absolute deadline and blocked-call timeout passed'

# A silent blocked pull must report expiry, not lose diagnostics through pipefail.
root=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d "$root/.deadline-test.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
printf '#!/bin/sh\nexec /bin/sleep 20\n' >"$tmp/bin/docker"
chmod +x "$tmp/bin/docker"
printf '%s\n' example-image >"$tmp/images"
# Two seconds: the clock can tick once before the pull starts, and the pull must still start.
export PATH="$tmp/bin:$PATH" DOCKER_HOST=unix:///stub PULL_STAGE_SECONDS=2
# shellcheck disable=SC2329 # Called by the sourced preflight helpers.
fail() { echo "FAIL: $*"; }
# shellcheck disable=SC2329 # Called by the sourced preflight helpers.
ok() { echo "ok: $*"; }
source "$root/deploy/preflight-phala.sh"
if check_anonymous_pulls "$tmp/images" >"$tmp/out" 2>"$tmp/err"; then exit 1; fi
grep -q 'exceeded its deadline' "$tmp/out"
[[ $(tool_error "$tmp/pull.err") == *call_status=124* ]]
echo 'silent anonymous pull expires with preserved diagnostics'
# macOS coreutils exposes gtimeout instead of timeout; exercise that executable lookup.
# A wrapper, not a symlink: multicall coreutils (uutils, Ubuntu 26.04) dispatch on argv[0].
mkdir "$tmp/only-gtimeout"
printf '#!/bin/sh\nexec %q "$@"\n' "$(command -v timeout)" >"$tmp/only-gtimeout/gtimeout"
chmod +x "$tmp/only-gtimeout/gtimeout"
(
    export PATH="$tmp/only-gtimeout"
    # Only the lookup matters here: a one-second budget can expire before the call starts.
    stage_start macos-timeout 60
    stage_call 1 /usr/bin/true
)
echo 'gtimeout fallback passed'
