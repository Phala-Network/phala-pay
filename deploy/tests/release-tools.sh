#!/usr/bin/env bash
# Deploy, deploy.sh, and the self-hosting guide fetch verify-release.sh outside the kit, so each
# must also fetch every script it sources; a missing one fails release verification at deploy.
# Release's PyPI check accepts only this run's files among those PyPI already has.
set -euo pipefail
root=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
sourced=$(sed -n 's#^source "$(dirname -- "$0")/\([^"]*\)"$#\1#p' "$root/deploy/verify-release.sh")
[[ -n "$sourced" ]] || { echo "no sourced scripts found in verify-release.sh; update this check" >&2; exit 1; }
for consumer in .github/workflows/deploy.yml deploy/deploy.sh docs/self-hosting.md; do
    tools=$(grep -E '^\s*for tool in verify-release\.sh' "$root/$consumer" | sed 's/.*for tool in//; s/;.*//' || true)
    for script in $sourced; do
        [[ " $tools " == *" $script "* ]] ||
            { echo "$consumer does not fetch $script, which verify-release.sh sources" >&2; exit 1; }
    done
    fetch=$(sed -n '/^[[:space:]]*for tool in verify-release\.sh/,/^[[:space:]]*done/p' "$root/$consumer")
    grep -Fq '/contents/deploy/$tool?ref=' <<<"$fetch" ||
        { echo "$consumer does not fetch helpers from deploy/\$tool" >&2; exit 1; }
done
echo "deploy.yml, deploy.sh, and docs/self-hosting.md fetch every script verify-release.sh sources: $sourced"

# The step as release.yml runs it, with a stub curl that answers $STUB_STATUS and $STUB_BODY.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sed -n '/^      - name: Verify the files PyPI already has$/,/^      - name: Publish to PyPI$/{/^          /p}' \
    "$root/.github/workflows/release.yml" | sed '/^          VERSION: /d; s/^          //' >"$tmp/step.sh"
[[ -s "$tmp/step.sh" ]] || { echo "release.yml has no step that verifies the files PyPI already has" >&2; exit 1; }
mkdir "$tmp/bin" "$tmp/dist"
cat >"$tmp/bin/curl" <<'STUB'
#!/usr/bin/env bash
[[ "${*: -1}" == https://pypi.org/pypi/phala-pay/1.2.3/json ]] || exit 64
printf '%s' "$STUB_BODY" >"$RUNNER_TEMP/pypi.json"
printf '%s' "$STUB_STATUS"
STUB
chmod +x "$tmp/bin/curl"
echo sdist >"$tmp/dist/phala_pay-1.2.3.tar.gz"
echo wheel >"$tmp/dist/phala_pay-1.2.3-py3-none-any.whl"
# pypi_check EXPECTED_EXIT STATUS BODY
pypi_check() {
    local status=0
    (cd "$tmp/dist" && PATH="$tmp/bin:$PATH" RUNNER_TEMP="$tmp" VERSION=1.2.3 STUB_STATUS=$2 STUB_BODY=$3 \
        bash --noprofile --norc -eo pipefail "$tmp/step.sh") >"$tmp/log" 2>&1 || status=$?
    [[ "$status" == "$1" ]] ||
        { cat "$tmp/log" >&2; echo "the PyPI check exited $status, expected $1, for HTTP $2: $3" >&2; exit 1; }
}
published() { jq -nc --arg name "$1" --arg sha256 "$2" '{urls: [{filename: $name, digests: {sha256: $sha256}}]}'; }
sha256=$(sha256sum "$tmp/dist/phala_pay-1.2.3.tar.gz" | cut -d ' ' -f 1)
pypi_check 0 404 '{"message": "Not Found"}'
pypi_check 0 200 "$(published phala_pay-1.2.3.tar.gz "$sha256")"
pypi_check 1 200 "$(published phala_pay-1.2.3.tar.gz "$(printf '0%.0s' {1..64})")"
pypi_check 1 200 "$(published phala_pay-1.2.3-extra.whl "$sha256")"
pypi_check 1 503 ''
echo "Release refuses a PyPI file that is not this run's"
