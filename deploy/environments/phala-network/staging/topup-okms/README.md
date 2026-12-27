# Staging Base KMS environment

This directory is the active configuration of the **staging Base app** and the default of
[Deploy Phala's instance](../../../../../.github/workflows/deploy-phala.yml). The old Phala KMS app
is recorded in [Phala's instance](../../../../phala.md#backups-from-before-the-base-migration).
Follow the [upgrade runbook](../../../../runbooks/onchain-kms-upgrade.md) for live steps. The staging
reference product keeps Phala KMS.
Staging and production have separate DstackApps owned by the 1/1 code-approval Safe
`0x604384C9053437ebcf8A74EAD80774D5c6653097` on Base (8453).

## Reviewed baseline

`topup.yaml` is copied unchanged from staging: routes, public origin, admin and maintenance
public keys stay the same. `compose.yaml` changes only WAL-G's prefix, for both postgres and
backup, to **`s3://crypto-topup-test/staging-okms1`** on the existing staging R2 endpoint/region.
It contains this app's backups. Keep the old `staging-v030` prefix: only the old app can read it.

The app and the service it replaced:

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

The app booted on dstack 0.6.1 and moved to 0.6.5 on November 24, 2026 PST in the
[OS-only rehearsal](../../../../runbooks/onchain-kms-upgrade.md#base-os-image-upgrade).
A measured standby device remains a separate gate.

`provision.json` is the full reviewed request, pinned with `node: "prod5"`, the approved OS and existing resources,
`prefer_dev: false`, `kms: BASE`, and non-public listing. Its `compose_file` is also the sole
app-compose baseline. Its seed render uses v0.13.7 images, with the gateway corrected to
**`gateway.dstack-base-prod5.phala.network`**, and the kit's exact pre-launch script. Deploy
replaces those render fields with the selected release's compose/pre-launch bytes for service and
restore-check; the seed render is not an approval.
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
No other field or type normalization is accepted. Never hand-edit the request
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
this seed-render reproduction. Every release changes the image digests and therefore the approved
full app-compose hashes.

## Move from Phala KMS

Staging moved from the old Phala KMS app to this one on November 12, 2026 (PST), with v0.13.11, by
an encrypted logical copy of the database:

| Time (PST) | Step |
|---|---|
| 02:02–03:04 | Paused quotes for their one-hour maximum lifetime, then settlement and refunds |
| 03:15 | [Export run](https://github.com/Phala-Network/phala-pay/actions/runs/43206975626) fenced the old service; the new app imported the copy and started |
| 03:17–03:20 | Switched DNS; the new app's full attestation verified |
| Until about 05:56 | Custom domains did not reach the Base gateway until Phala fixed its shared front proxy |
| 16:27–16:35 | [Final service](https://github.com/Phala-Network/phala-pay/actions/runs/43337188731) deployed; payments resumed |

The import's compose hash, `546fdc2c6c6501163b46282e2c9ac2a8f11f237e4da66bebec013379af3d2261`, was
revoked on Base after verification and must stay revoked. The database keeps the
[import's record](../../../../../docs/architecture.md#kms-application-change).

The migration tool was removed after v0.16.0. That release is the last with the tool, its
[runbook](https://github.com/Phala-Network/phala-pay/blob/v0.16.0/deploy/runbooks/onchain-kms-migration.md)
and the [full record of this move](https://github.com/Phala-Network/phala-pay/blob/v0.16.0/deploy/environments/phala-network/staging/topup-okms/README.md).
