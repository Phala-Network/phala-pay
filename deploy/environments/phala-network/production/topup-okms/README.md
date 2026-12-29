# Production Base KMS environment

This directory is the active configuration of the **production Base app** and the default
of [Deploy Phala's instance](../../../../../.github/workflows/deploy-phala.yml). The old Phala KMS app
is recorded in [Phala's instance](../../../../phala.md#backups-from-before-the-base-migration).
Follow the [upgrade runbook](../../../../runbooks/onchain-kms-upgrade.md)
for live steps and approval gates. Production and staging use separate DstackApps owned by
the 1/1 code-approval Safe `0x604384C9053437ebcf8A74EAD80774D5c6653097` on Base (8453).

## Reviewed values and sources

The read-only production snapshot was taken on November 13, 2026 (PST), using the locked
Phala Cloud CLI 1.3.1 and the `phala` workspace profile in `~/.phala-cloud/credentials.json`.
No credentials or sealed values are recorded here. The source CVM UUID was read from the
repository's production `TOPUP_CVM_ID` Environment variable. The live metadata was read with
`deploy/phala cvms get "$OLD_CVM_ID" --profile phala --json`, its app-compose with
`deploy/phala api "/cvms/$OLD_CVM_ID/compose_file" --profile phala`, and its quote with
`deploy/phala cvms attestation "$OLD_CVM_ID" --profile phala --json`.

| Setting | Reviewed value | Source |
|---|---|---|
| Source production CVM UUID | `58cd45f5-da5c-42c9-80ca-6e825b5e8a94` | Production `TOPUP_CVM_ID`, confirmed by live `vm_uuid` |
| Source app id | `2ed68f31bdcc5a914afaefbfb33e8fbbf7c4dcc1` | Live CVM metadata and verified attestation |
| Source instance id | `09c091860b1885296c455c2c4c1d4f6cf27216de` | Live CVM metadata and verified attestation |
| Source full compose hash | `3b919f9bbceecab4548f7c629735a558f89f7049be14551f318d21d69d51c017` | Live CVM metadata and verified attestation, before the source's last upgrade |
| Physical node | `prod5`, catalog id `26`, `US-WEST-1` | Live CVM `node_info` and node catalog |
| Current device id | `c4691f9c88f44e05cbc45521678e72b99fcd54fa35d302f13e8f9fa9727f33a6` | Live node metadata and verified attestation |
| Instance/resources | `tdx.medium`, 2 vCPU, 4 GiB RAM, 20 GiB disk | Live CVM `resource`; request pins instance type and disk size |
| Source OS at migration | `dstack-0.6.1`, non-dev | Source CVM `os`, verified at the time |
| Source OS measurement at migration | `ec43cb8c5e04b6bb6c53b33b16076a01d83d01f7f4b703f2f78a0d947d6247e6` | Source quote and guest Info |
| Approved OS | `dstack-0.6.7`, non-dev | `provision.json` pins `image` and `prefer_dev: false`; `os-image-hash` pins the measurement |
| Source Phala gateway | `gateway.dstack-pha-prod5.phala.network` | Live CVM `gateway.cname` |
| New Base gateway | `gateway.dstack-base-prod5.phala.network` | The successful staging Base rehearsal on prod5 |
| New request name | `phala-pay-production-okms1` | This migration's reserved production attempt name |
| KMS / listing | `BASE`, `listed: false` | Explicit Base migration selection; listing matches production |
| Owner | `0x604384C9053437ebcf8A74EAD80774D5c6653097` | Current code-approval Safe (1/1) |
| Base KmsAuth | `0x2f83172A49584C017F2B256F0FB2Dca14126Ba9C` | `deploy/onchain-kms.json`, checked against the live Base KMS catalog |

The source quote and public `https://pay-api.phala.com/v1/attestation/info` were checked with
`deploy/verify-attestation.sh` in full mode: official dstack verifier 0.6.1, TCB `UpToDate`,
RTMR3 replay, OS measurement, app id, full app-compose, sealed-name and service policies passed.
The public Info's OS claim alone is not verification. The source's sealed-name set is exactly:

```text
AWS_ACCESS_KEY_ID
AWS_SECRET_ACCESS_KEY
TOPUP_RPC_ANKR_KEY
TOPUP_RPC_BLOCKPI_BASE_KEY
TOPUP_RPC_BLOCKPI_ETHEREUM_KEY
SENTRY_DSN
```

The proposed seven-chain configuration adds these names to the source set in
`compose.yaml` and the provisioning allowlist:

```text
TOPUP_RPC_BLOCKPI_ARBITRUM_KEY
TOPUP_RPC_BLOCKPI_AVALANCHE_KEY
TOPUP_RPC_BLOCKPI_BSC_KEY
TOPUP_RPC_BLOCKPI_OPTIMISM_KEY
TOPUP_RPC_BLOCKPI_POLYGON_KEY
```

Before activation, confirm all names are allowed on the target app, verify BlockPI network
access and the Ankr PAYG budget, and check the factory, implementation and treasury Safe on
every chain. See [RPC operations](../../../../RPC.md#configuration-and-preflight).
The migration changed WAL-G's prefix, for postgres
and backup, from `s3://phala-pay-production/production-v1` to
**`s3://phala-pay-production/production-okms1`**. The R2 endpoint and `auto` region are unchanged.
Preserve `production-v1`: only the old app can read it, and this app must never point at it.

`provision.json` is the full reviewed request and sole app-compose baseline. Its non-render
fields come from the source's verified app-compose: the source `allowed_envs` plus the five additions above,
`features: [kms, tproxy-net]`, `manifest_version: "3"`, empty `name`, empty `init_script`,
`runner: docker-compose`, `storage_fs: ext4`, `kms_enabled`, `secure_time`, `gateway_enabled`,
`tproxy_enabled` and `public_tcbinfo` true, with `local_key_provider_enabled`, `no_instance_id`,
`public_logs` and `public_sysinfo` false. It retains the production PROXY-on 443 port policy
(`ports: [{port: 443, pp: true}]`, `restrict_mode: false`). Base adds `key_provider: kms` and
this public `key_provider_id`, read with `node deploy/tools/onchain-kms.mjs identity` after
checking the pinned KmsAuth implementation:

```text
3059301306072a8648ce3d020106082a8648ce3d030107034200048bf84f52911056474c207cb50b4e8010d984f8975ea57b8f0c8b17502181c283e93a68a9864ad19f629508cc699f125be3871ec2e26ab0597e5bca4e29b7425f
```

The read-only `/teepods/available` response confirms prod5 offers the approved image and
Base KmsAuth allows its hash. See the [Base OS upgrade procedure](../../../../runbooks/onchain-kms-upgrade.md#base-os-image-upgrade)
for an existing CVM. A measured standby device remains a separate approval gate. `dstack-app` is
`0x44E5dc567AcC435D1e5a70e7A0d4C81c15e91514`, from the verified receipt of the Safe batch that
deployed it on November 14, 2026 (PST).

The baseline retains both gateway aliases because that is the stored/attested shape. Initial
provisioning omits **only** `tproxy_enabled` on the wire, matching SDK 0.8.0's compatibility
handling. Keep the string manifest version and all other fields/types unchanged; an unexplained
backend normalization must fail before producing a Safe batch. See the
[upstream schema](https://github.com/Phala-Network/phala-docs/blob/c098ff18da4cb66a4691afa0979e210313a1b6c6/openapi.json)
and [Base provisioning rules](../../../../runbooks/onchain-kms-upgrade.md#initial-provisioning).

## Reproduce the seed render

The baseline's two render fields use the **v0.13.13** release's verified `images.json` and
kit `deploy/phala-cloud-pre-launch.sh`, with the Base gateway above. Verify the downloaded
release assets against its `SHA256SUMS`. Use the historical configuration and compose from
the migration for the seed render. Deploy replaces those render fields for each release:

```sh
NEW_ENV=deploy/environments/phala-network/production/topup-okms
deploy/render.sh --images images.json --gateway-domain gateway.dstack-base-prod5.phala.network \
  "$NEW_ENV" >"$EVIDENCE/service.yml"
jq --rawfile compose "$EVIDENCE/service.yml" \
  --rawfile pre_launch deploy/phala-cloud-pre-launch.sh \
  '.compose_file.docker_compose_file=$compose | .compose_file.pre_launch_script=$pre_launch' \
  "$NEW_ENV/provision.json" >"$EVIDENCE/provision.json"
cmp "$NEW_ENV/provision.json" "$EVIDENCE/provision.json"
```

This seed render is not a Safe approval. Deploy replaces these fields with the selected release's
service and restore-check bytes.
Every changed release or render input changes the approved full app-compose hashes.

## Move from Phala KMS

Production moved from the source app above to this one on November 14, 2026 (PST), with v0.13.14, by
the encrypted logical copy of the database rehearsed on
[staging](../../staging/topup-okms/README.md#move-from-phala-kms). The
[export run](https://github.com/Phala-Network/phala-pay/actions/runs/43613072669) at 07:59 fenced the
source, and the [final service](https://github.com/Phala-Network/phala-pay/actions/runs/43618161927)
was deployed from 08:54 to 08:58. The transfer used the separate prefix
`s3://phala-pay-production/production-okms1-migration`. The import's compose hash (`47ff45f7…`) must
not be allowed on the DstackApp. The database keeps the
[import's record](../../../../../docs/architecture.md#kms-application-change).

The migration tool was removed after v0.16.0. That release is the last with the tool, its
[runbook](https://github.com/Phala-Network/phala-pay/blob/v0.16.0/deploy/runbooks/onchain-kms-migration.md)
and the [full record of this move](https://github.com/Phala-Network/phala-pay/blob/v0.16.0/deploy/environments/phala-network/production/topup-okms/README.md).
