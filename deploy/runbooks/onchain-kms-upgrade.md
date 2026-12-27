# Base onchain KMS: prepare, sign, commit

This flow is opt-in. Existing `kms: phala` deployments use `provision` / `upgrade` as before.
The original production/staging `topup` directories retain Phala KMS; the separate staging
`topup-okms` directory records the completed Base rehearsal. Never switch an existing CVM's
KMS in place: a new Base app has new derived keys.

## Release adoption

Repin both the caller's reusable workflow SHA and `version` together. Its modes must include
`[provision, upgrade, prepare, commit]`, with optional string inputs `transaction_hash` and
`gateway_domain` forwarded in `with` (as the current `deploy-phala.yml` does). Every release
changes image digests and therefore compose hashes. **Prepare on the exact release/configuration
that commit will use, then freeze releases through acceptance** (through closeout for migration).
Never sign preparation from an older release; repeat prepare/review/approval after a release
change. Passing new inputs to an older workflow that lacks them fails GitHub validation.

## Reviewed inputs

Commit `kms` (`base`), `dstack-app` (DstackApp address), `dstack-owner` (expected Base Safe),
`os-image-hash`, a full reviewed `app-compose.json` baseline and the ordinary environment settings.
The baseline may instead be the committed `provision.json`'s `compose_file`. Every non-render
field and the exact key set must match that baseline in Cloud and attestation. `init_script`
must be absent or `[]`; no root init commands are accepted. Allowed env names, flags, runner,
manifest, features, storage, provider and any other fields are pinned. Only docker-compose and
pre-launch bytes are replaced by the reviewed render and kit script. A change to another field
requires a reviewed baseline change and explicit operation; never copy unreviewed Cloud fields
into a baseline to make a check pass. Staging and production use the 1/1 code-approval Safe
`0x604384C9053437ebcf8A74EAD80774D5c6653097` as DstackApp owner, with a separate app per
environment. Sign compose and device approvals with this Safe. The payment treasury Safe
`0x8AB55148944F837040bbB887f8A5005f70FF7700` requires 2-of-3 signatures for funds and remains
the merchant treasury and forwarder destination. It transferred both apps to the code-approval
Safe at nonce 12. [Base transfer receipt](https://basescan.org/tx/0x470d48010f4cd3594f912cd6aec1e8a49025e25e23439a2a3f2619f4d411183f#eventlog)

The reference product and template stay on Phala KMS. The Base KmsAuth address and
both implementation pins are in `deploy/onchain-kms.json`. Review upstream source and chain evidence before changing
those pins. No private signing key belongs in GitHub or these files.

### Base KmsAuth implementation evidence

Base block 66,062,742 recorded `Upgraded(address)` on the KmsAuth proxy. The EIP-1967
slot at that block and the latest read both identify `0x109bece37a2da8b3c71be6b8feca6c1db5328c5e`.
Its runtime Keccak-256 is `0x54549c9455effe990b3748de0bc86b0881bc988512c042037db2c36c006e1134`.
Sourcify matches creation and runtime bytecode exactly. All seven dstack sources match
`mkosi-os-v0.6.7` byte for byte. [Upgrade receipt](https://basescan.org/tx/0xb3f9d65ea4ca6a9be40322110001e483014d19a1bc09549ea898ce093f45d3a1#eventlog),
[verified implementation](https://sourcify.dev/server/v2/contract/8453/0x109bece37a2da8b3c71be6b8feca6c1db5328c5e),
[contract sources](https://github.com/Dstack-TEE/dstack/tree/cff41d01d247e0815e1bb81d591cd942e1150d78/dstack/kms/auth-eth/contracts)

Existing staging and production apps use the reviewed DstackApp implementation
`0x257fF5b049c27Cf99037217927daF7BB0802b0D9`. The daily monitor covers the governance topics
listed in [onchain-kms.mjs](../tools/onchain-kms.mjs). Epoch and launch-ticket events are outside that list.

## Initial provisioning

The factory now deploys DstackApp `0x17158f43e1dfa411ff52111eb629d2c00730d394`
([Sourcify exact match](https://sourcify.dev/server/v2/contract/8453/0x17158f43e1dfa411ff52111eb629d2c00730d394), 0.6.7 source).
`provision-prepare` stops before contacting Cloud. New apps require a separate reviewed pin change.

Commit a complete `provision.json` request in the new environment directory. It holds the full
initial `compose_file` (including explicit backend defaults, allowed env **names**, KMS provider
pin, port policy and pre-launch script), `kms: "BASE"`, CVM name, instance type, OS image and a
pinned physical node name in `node` (for example `"prod5"`, from `phala nodes ls --json`).
Catalog numeric ids (`node_id` and `teepod_id`) are no longer accepted for initial provision.
Set `prefer_dev: false`. It must contain no secret values or
`encrypted_env`. Set `init_script` to `[]` or omit it; include the supported secure flags and
exact allowed env-name set. Any backend-injected init command, extra key or changed flag causes
refusal before a batch is produced. Backend defaults must be reviewed in the baseline. Resolve the selected node's gateway before preparing.

The baseline describes the **stored/attested** compose. Pin `manifest_version` to the string
`"3"` for the current backend. SDK 0.8.0's
[compose parser](https://github.com/Phala-Network/phala-cloud/blob/js-v0.8.0/js/src/actions/cvms/provision_cvm.ts)
now preserves this string through its open schema. The raw API path sends the reviewed type
unchanged. Include both `gateway_enabled: true` and `tproxy_enabled: true` in that baseline.
For the creation payload only, `provision-prepare` omits `tproxy_enabled`, following the pinned
SDK's [gateway compatibility handling](https://github.com/Phala-Network/phala-cloud/blob/js-v0.8.0/js/src/actions/cvms/provision_cvm.ts).
Cloud rejects the deprecated alias on create and restores it in the final compose. Local hashing
still includes it: this explicit request projection does not relax any returned hash or baseline
check. Do not strip it from stored compose or upgrade requests. No other normalization is accepted.

With `TOPUP_CVM_ID` unset, dispatch Deploy `prepare` with `gateway_domain` set to that node's
`gateway.dstack-base-<node>.phala.network` (for example `gateway.dstack-base-prod5.phala.network`),
not its Phala KMS `gateway.dstack-pha-<node>` endpoint. Use the same Base gateway in
`provision.json`'s render and all later preparation/commit inputs. The workflow renders the
compose and sets its reviewed pre-launch and
port policy in the request, runs preflight, and calls `provision-prepare`. It recomputes the hash
locally and refuses any backend mutation. If it refuses, stop and investigate the backend mutation against the reviewed baseline and
supported schema. Never copy an unexplained stored field into the baseline or approve its hash.

Import the factory batch into Safe Transaction Builder on **Base (8453)**. Review the Safe,
factory address, pinned device and compose hash. It calls
`deployAndRegisterApp(Safe,false,false,deviceId,composeHash)`: upgrades remain enabled, hardware
pinning remains enabled, `requireTcbUpToDate` stays false. Deploy still requires UpToDate quotes.
Execute it outside GitHub. Record the DstackApp address from the KmsAuth-emitted
`AppDeployedViaFactory` event in `dstack-app` through a reviewed change.

Dispatch `commit` with the executed transaction hash and the same gateway input. The workflow
recomputes the request, matches the receipt's factory and Safe, verifies owner/compose/device and
both implementations, then calls `POST /cvms`. Set `TOPUP_CVM_ID` from the created CVM's
deployment record. **Initial migration-import commit succeeds after creation and bounded
readback:** it checks the created app against the receipt and the stored full compose hash
against the approval, writes `deployment-record.json`, then stops before readiness/attestation.
Acceptance remains pending: unsealed `postgres-walg` requires S3 credentials. Keep that CVM and
follow [migration steps 5 and 6](onchain-kms-migration.md#t-7d-to-t-1-prepare-both-applications):
seal locally, start if stopped, and verify the recipient's own quote. Cloud reports `starting`
and no attested compose while import waits for the manifest. Run full `verify-attestation`
only after import completes and Cloud reports `running`, before revocation/closeout. Do not
retry initial provisioning after creation succeeded, including if a post-creation check failed.

For ordinary service provisioning, pre-seal partial quote verification remains distinct from
acceptance: seal runtime values locally, configure DNS from the verified instance id, then
complete the ordinary Base upgrade acceptance flow. CLI **1.3.1** supports Base
`phala envs update CVM_ID -e .env.ENV`; 1.1.22 lost `kms_info.k256_pubkey` and could not seal.
Environment updates leave stopped CVMs stopped; wait for sealing to settle, then use
`phala cvms start CVM_ID --json`. Backend Safe-deployer acceptance, initial normalization and
node Base availability were exercised in the [staging rehearsal](../environments/phala-network/staging/topup-okms/README.md);
verify them again for the production target.

The shared debugging entry points are:

```sh
deploy/phala-cvm.sh provision-prepare request.json prepare.json "$ENVIRONMENT_DIR"
deploy/phala-cvm.sh provision-commit "$TRANSACTION_HASH" prepare.json "$ENVIRONMENT_DIR"
```

## Base OS image upgrade

**HUMAN-ONLY.** For 0.6.5 → 0.6.7, rehearse on staging before production. Require both Base
implementation slots to match the reviewed kit pins. Complete the OS reboot before preparing or committing a compose release. Use the
same CVM, app, node, and sealed environment. Verify a fresh base backup and WAL archive, then
capture the running CVM's OS, compose hash, app and instance IDs, and device.
Check that `GET /cvms/<id>/available-os-images` enables the target production image and that
Base KmsAuth allows its approved hash. Keep compose deployments idle until OS acceptance.

In the maintenance window, use the target workspace's Cloud CLI profile and the running
service's maintenance key. Acquire a mutation pause before the OS request.

```sh
deploy/instance-pause.sh pause "$PUBLIC_URL" "$PAUSE_OWNER"
deploy/phala api "/cvms/$CVM_ID/os-image" -X PATCH -F os_image_name=dstack-0.6.7
```

Cloud validates the image against `available-os-images`, then shuts down the CVM, updates
the image and restarts it. Expect HTTP 202 with `status: in_progress`. The generic
`PATCH /cvms/<id>` with `X-Prepare-Only: true` returns HTTP 202 with `status: prepared`
and `compose_hash_changed: false` for an unchanged compose hash. It skips the reboot.

Wait for the CVM to settle on `dstack-0.6.7` with `in_progress: false`, compare the compose hash,
app and instance IDs, and device to the pre-upgrade record, then require `/healthz` HTTP 200.
Use the target kit to verify a fresh Cloud quote and public guest Info against the existing
render and approved OS hash. Confirm the pause cleared and WAL archiving resumed
before opening the compose deployment window. If PATCH fails or times out, read back the
CVM and maintenance state before retrying or releasing the pause.

### Return to 0.6.5 on an existing Base app

If 0.6.7 fails to boot or misbehaves, recheck Cloud availability and Base approval for
`dstack-0.6.5` (`4771a29e…`). Keep compose deployments idle. Retain the mutation pause or
reacquire it if the service restarted. Use the same OS image endpoint to reboot.

```sh
deploy/phala api "/cvms/$CVM_ID/os-image" -X PATCH -F os_image_name=dstack-0.6.5
```

Wait for 0.6.5 to settle and repeat the identity, compose, health and WAL checks above.
No current kit can verify this Base app on 0.6.5. The v0.13.15 kit pins the previous
KmsAuth implementation (`0x9dfe8c7e…`), and this kit rejects 0.6.5. Before resuming compose
deployments, land a reviewed PR pinning 0.6.5 with the current KmsAuth implementation and
use that kit to verify a fresh Cloud quote and guest Info. For data recovery, use the
verified backup under the [rollback compatibility policy](../README.md#rollback-compatibility).

### Staging and production on December 16, 2026 PST (0.6.5 → 0.6.7)

| Environment | Pause | PATCH `/os-image` | Running | `/healthz` HTTP 200 |
| --- | --- | --- | --- | --- |
| Staging | 00:36:50 | 00:36:50 | 00:38:17 | 00:39:15 |
| Production | 00:40:11 | 00:40:13 | 00:41:55 | 00:42:08 |

Both CVMs attested to OS hash `e6cd2f2d…` and retained their app and instance IDs, compose
hash and device. Startup or an explicit resume cleared each pause. WAL and backup monitors
resumed within a minute.

### Staging rehearsal on November 24, 2026 PST (0.6.1 → 0.6.5)

On staging, the pause started at 12:45:31 a.m. PST, the CVM reached running at 12:47:05 a.m.
PST, and health recovered at 12:48:04 a.m. PST. The pause-to-health interval was about
2.5 minutes. The compose hash (`b3ef3745…`) and instance ID (`7bac9c32…`) stayed the same.
Startup cleared the pause, and WAL archiving resumed at 12:48:55 a.m. PST.
Phala Cloud had delisted 0.6.1, so the recovery plan used the backup on 0.6.5.

## Upgrades and rollback

1. Commit the new release/configuration, keeping the existing app and node. Dispatch `prepare`
   on that exact release; changing release images invalidates prior preparation.
   Preflight and preparation do not pause admission. Download any batches and the public
   summary artifact. Verify the locally computed compose hash and review the exact rendered
   compose. Base requires `kms_enabled`, `key_provider: kms` and the CA identity from
   `KmsAuth.kmsInfo().caPubkey` in `key_provider_id`. Preparation reads the app's on-chain
   `allowedComposeHashes` immediately before any Cloud PATCH. If already approved, it skips the
   PATCH entirely and marks the summary `already_approved: true`; there is no compose batch.
   A device batch is emitted only when that device is not approved.
2. Import and execute any compose batch on the expected Safe on Base. Execute any device batch
   before committing. Pre-approve one standby
   device using its measured PPID hash, while keeping `allowAnyDevice=false`.
3. Dispatch `commit` with the transaction hash and the same reviewed release/configuration.
   For an already-approved hash use `transaction_hash: already-registered` or the executed
   transaction hash. Commit reproduces the render without a prepare PATCH for approved hashes.
   With a transaction hash, it checks receipt success and waits up to 40 minutes for Base's
   `finalized` block to reach the receipt block **before pausing**. It logs both heights on each
   poll. A timeout stops the run before the maintenance lease or update request. Use
   `already-registered` only for approvals that have already finalized, as it skips this wait.
   Commit separately verifies the owner, approved hash/device and both proxy pins before pausing. It
   re-verifies policy after pausing and applies the update with the supported ordinary PATCH,
   or token commit when preparation produced a token.

   Cloud may wait for the Base head at submission to finalize, even for an already-approved
   hash. Commit polls the returned correlation ID in `GET /cvms/{id}/operations` for up to
   40 minutes, logging the policy block and RPC finalized height. Cloud determines when
   the wait ends. Apply and boot retain their separate 15-minute convergence budgets.
   Topup pauses before submission because Cloud can begin applying between polls. During
   finality and convergence the same run renews its 900-second lease with five minutes left.
   At handoff, commit requests a full lease even if renewal is not yet due. From then on,
   renewal errors produce warnings because the old process can exit and its replacement
   owns a startup pause. Fenced exports skip renewals after handoff.

   If finality times out or renewal fails during the wait, commit rechecks the operation.
   If still awaiting finality, it requests cancellation using the update correlation ID
   with `POST /cvms/{id}/operations/cancel` before failure cleanup releases the lease.
   Cancellation preserves on-chain registration. The endpoint can also cancel an executing
   operation if apply begins between the check and the request. If cancellation is unconfirmed,
   inspect the operation and maintenance status immediately. Cloud may apply unpaused.
   Confirm the stored and attested hashes before retrying.

   A fresh Cloud read immediately before
   applying must report `in_progress: false` and `running` or `stopped`. If it reports exactly
   `stopped`, commit waits up to 900 seconds for the approved apply to settle with the target
   compose hash and `in_progress: false`, requires the settled state to remain `stopped`, then
   starts the CVM using
   `phala cvms start CVM_ID --json` (the supported `POST /cvms/{id}/start` operation), then follows
   the same verification path. An update alone does not start a stopped CVM. The remaining path
   is wait → stored full-compose hash check → attestation/health verification → resume → TLS
   evidence. Read all evidence before declaring acceptance.
4. Keep N-1 approved. Rollback selects its release/configuration, prepares it, and commits with
   `transaction_hash: already-registered`. State checks still run; no Safe signature is needed
   for an approved hash and device. Never run another writer against the same backup prefix.
5. After acceptance, remove hashes older than N-1 with a separately reviewed Safe batch.
   `node deploy/tools/onchain-kms.mjs batch remove.json "$SAFE" "$APP" removeComposeHash "$OLD_HASH"`
   writes that batch offline. Never remove the running hash or the rollback hash.

Execute a Safe approval only after reviewing that prepare run's artifact, and never while a
prepare or commit run for the same app is in progress. Cloud's `X-Prepare-Only` is a request
for a multisig token when registration is required, not an unconditional dry run. A concurrent
approval between our final state read and PATCH can still make Cloud apply the update. The
[Deploy concurrency group](../../.github/workflows/deploy.yml) is
`deploy-${{ inputs.environment }}-${{ inputs.target }}` with `cancel-in-progress: false`, so
workflow runs for each environment/target are serialized; external Safe execution must follow
the same operator rule. Do not run another CLI or workflow against that app concurrently.
An unexpected 2xx prepare response fails with an instruction to stop, inspect the stored compose
and attestation, and run `commit` to verify: the update may already have happened without a pause.

An unchanged service compose (`no_op: true`) still goes through full acceptance. A settled running CVM
keeps the maintenance pause and needs no start. If a fresh read reports exactly `stopped` with
`in_progress: false`, the workflow re-verifies the stored full hash and owner/hash/device/proxy
policy, skips the unreachable maintenance API, and starts only the already-stored approved
compose. The step summary records
`no maintenance lease: CVM was stopped; started the already-stored approved compose`.
Wait, attestation, health and TLS checks still run; there is no lease to resume. Error, starting,
busy or unknown states fail closed. Investigate them before retrying.

A Safe signer is required for every new hash and device. The production Safe is 1/1: arrange
signer availability before a release, with an operator response target of one hour during an
agreed maintenance window. Outside that window agree a response time before preparing. Admin
incident pauses remain available without a Safe signature.

## Migration compose variants

After the migration-tooling release lands, Deploy also accepts `variant: export` or
`variant: migration-import` and a reviewed relative `migration_plan` JSON path. The caller
release-adoption PR must forward these optional inputs together with the new Base inputs.
An export is an upgrade of an existing CVM: preflight checks its exact render/plan and images,
then the normal maintenance pause precedes replacement. Its **verified attestation**, proving
that exact export compose with no topup service, is the fencing evidence in the run artifact.
There is no service health/ingress check or successful maintenance resume on the exporter. A
failure before fencing still attempts the normal lease cleanup.

Export keeps the old service's allowed env names (AWS, Sentry and RPC keys) without re-sealing;
its compose may reference only its declared AWS names. That retained-name exception applies
only to export. Migration import **includes `dstack-ingress` and `topup`**, gated on
`import-verify`; both start after successful import. Before DNS switch, the configured public
origin serves the **old service**. Deploy therefore skips the `PUBLIC_URL` maintenance lease,
availability monitor, origin probes, DNS output and TLS checks for import deployments.
This isolation prevents an import upgrade from pausing the old writer during T-1.

Initial migration-import commit stops successfully before readiness/Cloud attestation.
An existing-CVM import commit still waits for running/Cloud attestation, which cannot accept a
sealed import waiting for its manifest (`starting`, `is_online=false`, no attested compose hash).
Its `--partial` branch/`acceptance-pending.txt` can be reached only if those waits succeed;
they do not replace the migration runbook's two evidence stages. Before export, verify
`recipient.json`'s own quote with `verify_key_evidence import` and retain `import-info.json`.
After import completes, verify full Cloud attestation with that Info, the exact import render
and committed Base environment, as in the [T0 procedure](onchain-kms-migration.md#t0-fence-transfer-verify-and-close-out).
A later service commit retains ordinary service
maintenance, health and TLS checks. An export-to-service rollback skips the unavailable
maintenance API only after verifying the fenced export with its artifact's Info; target
service health, fresh Info and TLS checks still apply.

## Token lifetime and hash format

Prepare tokens/cache entries last **14 days**. Preparing again invalidates the previous token.
The workflow keeps token-bearing JSON private in its temporary directory, never in logs or
artifacts. Commit recomputes the reviewed inputs and checks approval; an approved hash needs
no new token and uses an ordinary PATCH only after pausing. An unapproved prepare may obtain a
token for the supported token-commit path. A delayed signature is safe only if the new prepare
reproduces the signed hash. If any setting, env name, node or
backend default changes, stop and review a new batch. Sealed env values are excluded from the
hash; their allowed names are included. Changing allowed names needs a separately reviewed
prepare operation, followed by sealing; the ordinary upgrade helper preserves the current set.

The hash is SHA-256 over the **exact** sorted compact UTF-8 app-compose JSON, including port policy,
pre-launch script and public/KMS flags. The production v0.13.6 fixture reproduces its attested
`ed7dc915…` hash byte for byte; the staging Base service and restore-check fixtures reproduce
`b3ef3745…` and `b7017913…`. The pinned dstack SDK's `getComposeHash` without normalization matches
our raw hashing. Cloud SDK 0.8.0's public `getComposeHash` now
[normalizes fields before hashing](https://github.com/Phala-Network/phala-cloud/blob/js-v0.8.0/js/src/utils/get_compose_hash.ts):
it adds a missing gateway alias, drops empty/null fields and can rewrite manifest/init-script
fields for an OS version. Never use that normalizing helper for an approval decision.
`attested-compose.sh` continues hashing the attested raw bytes.

The implementation follows the pinned CLI 1.3.1's
[prepare handling](https://github.com/Phala-Network/phala-cloud/blob/cli-v1.3.1/cli/src/commands/deploy/handler.ts)
and [commit handling](https://github.com/Phala-Network/phala-cloud/blob/cli-v1.3.1/cli/src/commands/deploy/handler.ts),
with [SDK PATCH](https://github.com/Phala-Network/phala-cloud/blob/js-v0.8.0/js/src/actions/cvms/patch_cvm.ts)
and [SDK commit](https://github.com/Phala-Network/phala-cloud/blob/js-v0.8.0/js/src/actions/cvms/commit_cvm_update.ts):
`PATCH /cvms/{id}` with `X-Prepare-Only: true` can return 465 with a token when registration is
needed, then `POST /cvms/{id}/commit-update` accepts `token`, `compose_hash`, `transaction_hash`.
The same SDK PATCH omits `X-Prepare-Only` for ordinary updates. A successful response is an
initiated update (`requiresOnChainHash: false`), including when prepare-only was requested;
the [CLI's explicit handling](https://github.com/Phala-Network/phala-cloud/blob/cli-v1.3.1/cli/src/commands/deploy/handler.ts)
confirms that such an update was applied directly. This is why approved hashes must bypass
prepare PATCH and use ordinary PATCH inside the maintenance window. The pinned
[start action](https://github.com/Phala-Network/phala-cloud/blob/js-v0.8.0/js/src/actions/cvms/start_cvm.ts)
uses `POST /cvms/{id}/start` for stopped CVMs, exposed by the
[CLI start command](https://github.com/Phala-Network/phala-cloud/blob/cli-v1.3.1/cli/src/commands/cvms/start/index.ts)
as `phala cvms start CVM_ID --json`. Both changed-compose applies and unchanged approved-compose
commits use this operation only when a fresh pre-apply read reports exactly `stopped` and no
operation in progress. Changed applies must also settle stopped on the target hash before the
start request; another settled state fails closed. Other pre-apply states do not trigger a start.
The kit's initial provision uses `POST /cvms/provision`, then
`POST /cvms` with receipt-derived app/contract and Safe deployer addresses. These are in the
[reviewed current OpenAPI](https://github.com/Phala-Network/phala-docs/blob/e90f9a99bb44f657746fa32c4ed88dff338d8c8c/openapi.json), operationIds
`update_cvm_endpoint_api_v1_cvms__cvm_id__patch`,
`commit_cvm_update_api_v1_cvms__cvm_id__commit_update_post`,
and `handle_create_cvm_api_v1_cvms_post`. The current create endpoint documents a same-path
token flow and explicitly retains the legacy `POST /cvms/provision` → `POST /cvms` pair during
its deprecation window; this kit uses that existing pair. SDK 0.8.0's
[`provisionCvm`](https://github.com/Phala-Network/phala-cloud/blob/js-v0.8.0/js/src/actions/cvms/provision_cvm.ts)
now uses the same-path token flow, while
[`commitCvmProvision`](https://github.com/Phala-Network/phala-cloud/blob/js-v0.8.0/js/src/actions/cvms/commit_cvm_provision.ts)
still accepts the legacy `app_id` + `compose_hash` payload. The legacy prepare response includes an
optional token, which the legacy `app_id` + `compose_hash` commit does not use.
There is no documented `/compose_file/commit`.

At phala-docs commit `c098ff18da4cb66a4691afa0979e210313a1b6c6`, that create operation states:

> The legacy pair (POST /cvms/provision then POST /cvms with app_id + compose_hash) keeps working during the deprecation window.

Upstream gives **no deprecation end date** in that OpenAPI description. Continued support for
this pair is an **open production-cutover risk**. Before production cutover, verify that it
still works; follow up with a reviewed migration to `handle_create_cvm_api_v1_cvms_post`'s
same-path prepare/token-commit flow. That migration is outside this schema-fix change.

The initial `POST /cvms` payload still matches `CreateTappRequest`: receipt-derived `app_id`,
`compose_hash`, `contract_address`, Safe `deployer_address`, reviewed `env_keys` and optional
`kms_id`. Live commit acceptance remains a staging gate after Safe batch #1; prepare creates no CVM.

## OS changes and governance alerts

Base compose commit refuses an implicit OS change. Review the new OS measurements and KmsAuth
OS allowlist, prepare the explicit OS `image` change with the documented unified PATCH token
flow, and verify the resulting exact compose hash before approval. A pure OS-image field change
may retain its compose hash; the OS measurement pin is still a separate acceptance check. This
special operation requires operator rehearsal; do not fall back to the Phala-only OS helper.

Verify contracts scans the real Base KmsAuth and configured apps every day using a keyless RPC.
ComposeHashAdded/Removed, DeviceAdded/Removed, AllowAnyDeviceSet, UpgradesDisabled,
RequireTcbUpToDateSet, owner and implementation events fail the job for review, including expected
changes. KmsAuth monitoring also includes GatewayAppIdSet, OS-image, KMS-MR, KMS-device,
KMS-info and app-implementation events. It omits AppRegistered: the KmsAuth is shared, so every
tenant's new app emits it; the configured apps' own events are monitored directly. Each topic is tested against recorded
bytecode of the pinned deployed implementation; those implementations do not emit the newer
upstream PolicyChanged event.
The report includes transaction hashes and raw topics/data. Its window ends at the finalized block
and starts at least 49 hours earlier by block timestamps, whatever Base's block time is, so one late
or skipped daily run leaves no gap; an event can therefore appear in more than one report. The job
also fails when it cannot read the whole window. If more than 48 hours have passed since the last
complete scan, run the monitor from the last reviewed block:

```sh
node deploy/tools/onchain-kms.mjs monitor "$LAST_REVIEWED_BLOCK" "$APP"
```

Check both implementation slots and review every governance event before updating pins. Phala's
KMS governance can still approve OS/KMS builds or upgrade KmsAuth; our Safe controls only our
DstackApp. See [device drift](device-drift.md) for a device approval incident.
