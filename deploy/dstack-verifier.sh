#!/bin/sh
set -eu

# Runs the official dstack verifier of the pinned dstack release on the verification request on
# stdin and prints its JSON result; full mode exits non-zero unless the result is valid. The request is
# `{"quote": null, "attestation": HEX}` for a versioned attestation (the dstack guest agent's
# Attest, as /v1/attestation returns it), or `{"attestation": null, "quote": HEX, "event_log":
# JSON, "vm_config": JSON}`. The verifier checks the TDX quote and its TCB with Intel's collateral,
# replays the event log against RTMR3, and recomputes the OS image measurements from the
# vm_config's os_image_hash. Seed only freshly verified measurement files for the approved image.
#
# dstack-verifier 0.6.7 supports the approved mkosi image's measurement documents. Its one-shot
# request and verified cache pass through stdin; an empty tmpfs is mounted at its cache path,
# including on runners whose daemon cannot bind-mount host files.
# Partial is only for pre-seal provisioning: on dstack TDX quote_verified includes RTMR3
# replay and payload/digest validation, before the separate OS/vm_config check. See dstack
# v0.6.7 dstack-attest::verify_tdx_quote_with_events and verifier::VerificationDetails.
partial=false
if [ "$#" -eq 1 ] && [ "$1" = --partial ]; then partial=true
elif [ "$#" -ne 0 ]; then
    echo "usage: dstack-verifier.sh [--partial] <REQUEST_JSON >RESULT_JSON" >&2
    exit 64
fi

image=ghcr.io/dstack-tee/dstack-verifier:0.6.7@sha256:958fcc04e96d6f0325b53a03a3e7177df5d38c6cf13882b2c7ee60ac64d4d78e
os_hash=e6cd2f2dad00b90830f6e4b647d98056e580590adbf70b3449830c6e69de7ca5
release_url=https://github.com/Dstack-TEE/dstack/releases/download/mkosi-os-v0.6.7/dstack-0.6.7.tar.gz
release_sha256=f76487a9fada25d72c79fdc038001fb17a2e514eda8b14db14bf43938eeb7a65
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cat >"$tmp/request.json"

mkdir -p "$tmp/dstack-verifier"
if [ "$partial" = true ]; then
    jq -e '.attestation == null and .vm_config == null and (.quote | type) == "string"
        and (.event_log | type) == "string"' "$tmp/request.json" >/dev/null || {
        echo "partial verification requires only a raw quote and event log" >&2; exit 64;
    }
else
    mkdir "$tmp/extracted"
    if curl -fsSL --connect-timeout 10 --max-time 300 \
        "https://download.dstack.org/os-images/mr_$os_hash.tar.gz" -o "$tmp/image.tar.gz"; then
        tar -xzf "$tmp/image.tar.gz" -C "$tmp/extracted"
        extracted=$tmp/extracted
    else
        echo "dstack verifier: measurement archive unavailable; using pinned mkosi-os-v0.6.7 release (~638 MiB)" >&2
        curl -fsSL --retry 3 --connect-timeout 10 --max-time 300 "$release_url" -o "$tmp/image.tar.gz"
        printf '%s  %s\n' "$release_sha256" "$tmp/image.tar.gz" | sha256sum -c - >&2
        tar -xzf "$tmp/image.tar.gz" -C "$tmp/extracted"
        extracted=$tmp/extracted/dstack-0.6.7
    fi

    # Authenticate the manifest before interpreting its filenames, then every listed file. A
    # downloaded or pre-existing directory is never a trusted cache; prepare a fresh one each run.
    printf '%s  %s\n' "$os_hash" "$extracted/sha256sum.txt" | sha256sum -c - >&2
    (cd "$extracted" && sha256sum -c sha256sum.txt >&2)
    cache=$tmp/dstack-verifier/cache/images/$os_hash
    mkdir -p "$cache"
    # Keep the authenticated manifest and all nine listed files: verifier 0.6.7 validates the cache
    # against the manifest and reads the platform measurement documents. Exclude unlisted files.
    cp "$extracted/sha256sum.txt" "$extracted/ovmf.fd" "$extracted/bzImage" \
        "$extracted/initramfs.cpio.gz" "$extracted/metadata.json" \
        "$extracted/measurement.tdx.cbor" "$extracted/measurement.snp.cbor" \
        "$extracted/measurement.gcp.cbor" "$extracted/measurement.aws.cbor" \
        "$extracted/measurement.aws.replay.json" "$cache/"
fi

result=$(tar -C "$tmp" -cf - request.json dstack-verifier |
    docker run --rm -i --tmpfs /tmp/dstack-verifier/cache --entrypoint sh "$image" -c '
    tar -xf - -C /tmp &&
        { dstack-verifier --config /etc/dstack/dstack-verifier.toml --verify /tmp/request.json >&2 || :; } &&
        cat /tmp/request.json.verification.json')
printf '%s\n' "$result"
if [ "$partial" = true ]; then
    printf '%s' "$result" | jq -e '.details.quote_verified == true
        and .details.tcb_status == "UpToDate" and .details.tee_variant == "dstack-tdx"' >/dev/null || {
        echo "partial quote/event-log verification failed" >&2; exit 1;
    }
    exit 0
fi
printf '%s' "$result" | jq -e '.is_valid == true' >/dev/null || {
    echo "dstack verifier: $(printf '%s' "$result" | jq -r '.reason // "invalid"')" >&2
    exit 1
}
