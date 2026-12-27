# Staging Base KMS environment

This directory is the active configuration of the **staging Base app** and records its
November 12, 2026 migration rehearsal. It is the default of
[Deploy Phala's instance](../../../../../.github/workflows/deploy-phala.yml). The original
[`../topup`](../topup/compose.yaml) directory retains the old Phala KMS configuration.
Follow the [migration runbook](../../../../runbooks/onchain-kms-migration.md) for all live steps;
these records do not authorize another deployment. The staging reference product keeps Phala KMS.
Staging and production have separate DstackApps owned by the 1/1 code-approval Safe
`0x604384C9053437ebcf8A74EAD80774D5c6653097` on Base (8453).

## Reviewed baseline

`topup.yaml` is copied unchanged from staging: routes, public origin, admin and maintenance
public keys stay the same. `compose.yaml` changes only WAL-G's prefix, for both postgres and
backup, to **`s3://crypto-topup-test/staging-okms1`** on the existing staging R2 endpoint/region.
That prefix was verified empty before provisioning and now contains the new app's backups.
A new attempt requires fresh empty backup/transfer prefixes. Transfer objects used the separate
`s3://crypto-topup-test/staging-okms1-migration-20261108` prefix. Keep the old `staging-v030` prefix.

Recorded old-service metadata and the completed rehearsal (all dates PST):

| Setting | Value |
|---|---|
| Old staging CVM UUID | `1b4460dd-8f32-4851-a1f9-2852c213e4b0` |
| Old app id | `95174fcad739ae76c7510dc1b2bc00a32e25c644` |
| Pinned physical node name | `prod5` (catalog id `26`, US-WEST-1) |
| Current device id | `c4691f9c88f44e05cbc45521678e72b99fcd54fa35d302f13e8f9fa9727f33a6` |
| Old Phala KMS gateway | `gateway.dstack-pha-prod5.phala.network` |
| **New Base gateway** | **`gateway.dstack-base-prod5.phala.network`** |
| New CVM UUID | `e41af627-7ecd-4c50-9e95-992e18390894` |
| New app id / DstackApp | `0x69428Dad275dF0F82BA35Af7c84694E3320Fb7F3` |
| Verified new instance id | `7bac9c320e2cfbe72e7fe9b63ca8590be2557edb` |
| Resources | `tdx.medium`, 2 vCPU, 4 GiB RAM, 20 GiB disk |
| Approved OS | `dstack-0.6.7`, non-dev; measurement in `os-image-hash` |

Re-read node/device/gateway at T-1 with `deploy/phala cvms get "$OLD_CVM_ID" --json`,
`deploy/phala nodes ls --json` and `deploy/phala-cvm.sh gateway-domain "$EVIDENCE/old-cvm.json"`.
The provision response and verified quote must establish the new device; do not substitute the
recorded old device for that check. The read-only `/teepods/available` response advertised
`support_onchain_kms: true` for node 26 and offered the production 0.6.5 image. The new app booted
on 0.6.1 in the migration rehearsal and moved to 0.6.5 on November 24, 2026 PST in the
[OS-only rehearsal](../../../../runbooks/onchain-kms-upgrade.md#base-os-image-upgrade).
A measured standby device remains a separate gate.

`provision.json` is the full reviewed request, pinned with `node: "prod5"`, the approved OS and existing resources,
`prefer_dev: false`, `kms: BASE`, and non-public listing. Its `compose_file` is also the sole
app-compose baseline. Its seed render uses v0.13.7 images, with the gateway corrected to
**`gateway.dstack-base-prod5.phala.network`**, and the kit's exact pre-launch script. Deploy
replaces those render fields with the selected release's compose/pre-launch bytes for import,
service and restore-check; the seed render is not the rehearsed v0.13.11 approval.
It retains the reviewed PROXY-on 443 port policy, secure flags, empty `init_script`, storage,
runner, features and the **exact current staging sealed-name set**. Base's `key_provider: kms`
and `key_provider_id` were read using `node deploy/tools/onchain-kms.mjs identity`, which checks
the pinned KmsAuth implementation before reading its public CA identity.

The baseline pins the stored `manifest_version: "3"` string; the current OpenAPI accepts both
strings and integers, and the staging prepare response serializes it as a string. The raw API
call preserves that type; SDK 0.8.0 also preserves it through its open compose schema.
Node selection uses the physical name `node`; `node_id` and `teepod_id` are rejected.

The stored/attested baseline includes both `gateway_enabled: true` and its legacy
`tproxy_enabled: true` alias. Initial provisioning omits **only** `tproxy_enabled` on the wire,
matching the pinned SDK's `provisionCvm` compatibility handling: Cloud rejects that alias on
create but includes it in the final compose. Local hashing still includes the alias, so the
entire returned hash must match the reviewed stored shape **before a Safe batch is produced**.
No other field or type normalization is accepted. Never hand-edit the request during rehearsal
or accept an unexplained backend field/default. See the [upstream provisioning schema](https://github.com/Phala-Network/phala-docs/blob/c098ff18da4cb66a4691afa0979e210313a1b6c6/openapi.json)
and the [Base provisioning rules](../../../../runbooks/onchain-kms-upgrade.md#initial-provisioning).

To reproduce the baseline's render fields, use verified v0.13.7 `images.json` and kit scripts:

```sh
NEW_ENV=deploy/environments/phala-network/staging/topup-okms
deploy/render.sh --images images.json --gateway-domain gateway.dstack-base-prod5.phala.network \
  "$NEW_ENV" >"$EVIDENCE/service.yml"
jq --rawfile compose "$EVIDENCE/service.yml" \
  --rawfile pre_launch deploy/phala-cloud-pre-launch.sh \
  '.compose_file.docker_compose_file=$compose | .compose_file.pre_launch_script=$pre_launch' \
  "$NEW_ENV/provision.json" >"$EVIDENCE/provision.json"
cmp "$NEW_ENV/provision.json" "$EVIDENCE/provision.json"
```

For new approvals, use the **exact target release's** verified `images.json` and kit instead of
this seed-render reproduction. Freeze that release through closeout. Every release changes the
image digests and therefore the approved full app-compose hashes.

## Rehearsed provisioning and closeout

| Workflow run | Recorded result |
|---|---|
| [42509556733](https://github.com/Phala-Network/phala-pay/actions/runs/42509556733) | Initial v0.13.9 prepare used the old Phala gateway and import hash `a0d0477f…`; this was corrected for later Base renders. |
| [42854718606](https://github.com/Phala-Network/phala-pay/actions/runs/42854718606) | Initial commit created the CVM above via `POST /cvms`; readback failed after a holder-memory boot failure. Successful creation did not establish acceptance. |
| [42909874062](https://github.com/Phala-Network/phala-pay/actions/runs/42909874062) | v0.13.10 prepare used the actual Base gateway and hash `fb2a1ed7…`. |
| [43165320070](https://github.com/Phala-Network/phala-pay/actions/runs/43165320070) | v0.13.11 commit failed closed before pausing: its preparation produced a new import hash, which the older release's approval did not cover. |
| [43165955281](https://github.com/Phala-Network/phala-pay/actions/runs/43165955281) | Commit applied the final import hash but timed out on a stopped CVM; local sealing/start and recipient-quote verification followed. |
| [43206975626](https://github.com/Phala-Network/phala-pay/actions/runs/43206975626) | November 12 export completed at 03:15 after mandatory old-service upgrade [43206317742](https://github.com/Phala-Network/phala-pay/actions/runs/43206317742); full migration-import attestation passed at 03:20. |
| [43337188731](https://github.com/Phala-Network/phala-pay/actions/runs/43337188731) | Final v0.13.11 service closeout, 16:27–16:32; reference product restart/re-pin and route resume at 16:35. |

Final approved v0.13.11 full app-compose hashes used the Base gateway:

| Variant | Hash / render input |
|---|---|
| Migration import | `546fdc2c6c6501163b46282e2c9ac2a8f11f237e4da66bebec013379af3d2261` (revoked after verification) |
| Service | `b3ef37455a3013885942ad946b8e2962933ffeb9078ce516dc8ca5102be0bfbc` |
| Restore-check | `b7017913bf5dc97fe7b899af91d66e4180865c0e7624b4864cf2dcd25a977f4f` |
| `gateway_domain` | `gateway.dstack-base-prod5.phala.network` |
| `RESTORE_URL` | `https://69428dad275df0f82ba35af7c84694e3320fb7f3-8081.dstack-base-prod5.phala.network` |

These hashes record the frozen rehearsal release; prepare new approvals from the exact target
release rather than copying historical hashes. Current initial migration-import commit succeeds
after creation and receipt/app/stored-hash checks, writes `deployment-record.json` with the CVM,
app, approved hash, device and gateway, and skips readiness/attestation. Follow its step summary
to seal/start and complete the two evidence stages below; the failed waits above are historical.
Before DNS switch, the public origin was the old service. The new import included ingress/topup gated on
`import-verify`; Cloud reported `starting`/`is_online=false` and no attested compose while the
manifest was pending. The recipient's own quote was verified before export, then full Cloud
attestation after import. Unsealed boot was impossible without S3 credentials. Use CLI 1.3.1
for local `envs update -e`, followed by `cvms start` when stopped, with the runbook's full
plan-aware preflight. CLI 1.1.22 could not seal Base CVMs because it lost `kms_info.k256_pubkey`.

Custom-domain routing on this Base gateway required a Phala front-proxy fix on November 12.
See the [pre-T0 SNI/passthrough probes](../../../../runbooks/onchain-kms-migration.md#base-gateway-routing-precheck)
and [measured timeline](../../../../runbooks/onchain-kms-migration.md#staging-timeline-november-12-2026-pst).

## T-1 public plan values

The committed import/export JSON files contain **completed rehearsal values**. Do not dispatch
a new migration with them. Verify the old source app and generate fresh per-attempt values
using the migration runbook's evidence helper and exact target release, then review/commit both
plans and their rendered composes. No secret values belong in these files.

| File / field | Current value | How it is filled |
|---|---|---|
| `migration-import.json` / `source_app_id` | Recorded old app id | Read old CVM metadata; verify old service attestation at T-1 |
| `migration-import.json` / `export_public_key` | Filled November 7, 2026 (PST), verified | Nonce-challenged old admin export-key endpoint, verified by `verify_key_evidence export` |
| Both plans / `object` | Import: `s3://crypto-topup-test/staging-okms1-migration-20261108` (verified empty); export: same prefix | New unique `s3://crypto-topup-test/...` prefix for this attempt |
| `../topup/migration-export.json` / `recipient` | Filled November 12, 2026 (PST): `age1tfa5…7cm6la`, verified | New import's public `recipient.json`, verified by `verify_key_evidence import` |
| `dstack-app` | `0x69428Dad275dF0F82BA35Af7c84694E3320Fb7F3` (batch #1, November 10, 2026 PST) | Commit the new address from KmsAuth's verified `AppDeployedViaFactory` receipt |

For a new attempt, after the old app has been upgraded to the **same release as export** and verified, use the
runbook's `admin` and `verify_key_evidence` helpers, `OLD_COMPOSE_HASH`, `OLD_OS_HASH` and private
`EVIDENCE` directory. Set `OLD_CVM_ID` from the reviewed source record: the active staging
`TOPUP_CVM_ID` now names the new Base app. These commands fill import fields with public evidence:

```sh
OLD_ENV=deploy/environments/phala-network/staging/topup
NEW_ENV=deploy/environments/phala-network/staging/topup-okms
deploy/phala cvms get "$OLD_CVM_ID" --json >"$EVIDENCE/old-cvm.json"
OLD_APP_ID=$(jq -er '.app_id | ascii_downcase | ltrimstr("0x")' "$EVIDENCE/old-cvm.json")
test "$OLD_APP_ID" = 95174fcad739ae76c7510dc1b2bc00a32e25c644
NONCE=$(openssl rand -hex 32)
admin GET "/v1/admin/migration/export-key?nonce=$NONCE" >"$EVIDENCE/export-key.json"
verify_key_evidence export "$EVIDENCE/export-key.json" "$OLD_APP_ID" \
  "$OLD_COMPOSE_HASH" "$OLD_OS_HASH" "$NONCE"
MIGRATION_OBJECT="s3://crypto-topup-test/kms-migration/staging-$(openssl rand -hex 16)"
jq -n --arg source "$OLD_APP_ID" \
  --arg key "$(jq -er .public_key "$EVIDENCE/export-key.json")" --arg object "$MIGRATION_OBJECT" \
  '{migration_import:{source_app_id:$source,export_public_key:$key,object:$object}}' \
  >"$NEW_ENV/migration-import.json"
```

Record `MIGRATION_OBJECT` in the evidence for this attempt. After the new import is provisioned,
sealed and its public recipient verified, the export plan is filled as follows. `NEW_APP_ID` is
lowercase without `0x`; `IMPORT_HASH` comes from preparation, as in the runbook:

```sh
aws --endpoint-url "$AWS_ENDPOINT" s3 cp \
  "${MIGRATION_OBJECT%/}/recipient.json" "$EVIDENCE/recipient.json"
verify_key_evidence import "$EVIDENCE/recipient.json" "$NEW_APP_ID" \
  "$IMPORT_HASH" "$(cat "$NEW_ENV/os-image-hash")"
jq -n --arg recipient "$(jq -er .public_key "$EVIDENCE/recipient.json")" \
  --arg object "$MIGRATION_OBJECT" \
  '{migration_export:{recipient:$recipient,object:$object}}' >"$OLD_ENV/migration-export.json"
deploy/render.sh --export --migration-export "$OLD_ENV/migration-export.json" \
  --images images.json "$OLD_ENV" >"$EVIDENCE/export.yml"
```

The export plan is inert during ordinary old-service renders/upgrades: only the explicit
`--export --migration-export` path reads it. An abandoned attempt after old writes resumed needs
fresh public plans, a fresh object prefix and reviewed approvals/revocations; follow the
[retry rules](../../../../runbooks/onchain-kms-migration.md#retry-and-rollback).
