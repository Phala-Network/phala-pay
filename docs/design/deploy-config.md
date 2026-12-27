# Design: a lean, standard deployment configuration

Status: implemented in v0.3.0. This record keeps the decisions and their evidence; the current
settings, files, and commands are in [Attested settings](../../deploy/README.md#attested-settings),
[service configuration](../configuration.md), and the headers of the scripts it names.

Owner's rules: "精简优雅重构compose和各种配置项"; use a standard mechanism wherever one exists; don't
abuse env.

Claims about third-party behaviour were checked on 2026-09-30 and the OS-image pin updated on
2026-12-15 against upstream source. The **dstack-0.6.7 guest runs Docker Compose v2.26.1**
from the [Debian trixie snapshot pinned by the mkosi build](https://github.com/Dstack-TEE/dstack/blob/cff41d01d247e0815e1bb81d591cd942e1150d78/os/mkosi/versions.env).
Rendering stays pinned to v2.26.0 to preserve attested bytes; the rendered artifacts also load
with the guest's v2.26.1. The guest runs `docker compose -f "$COMPOSE_FILE" up --remove-orphans -d --build` in
`/dstack`, with the sealed env as its process environment
([`os/common/rootfs/app-compose.sh`](https://github.com/Dstack-TEE/dstack/blob/cff41d01d247e0815e1bb81d591cd942e1150d78/os/common/rootfs/app-compose.sh));
`ExecStop` stops the whole stack.

## 1. Decisions

1. **One typed config file for topup** per environment: `topup.yaml`, holding the origin, the
   admin key, the RPC provider URLs, and the routes. It is committed, reviewed by PR, and inlined
   into the attested compose as a Compose `config`. topup reads it with `--config`; no setting is
   an environment variable. `topup config check|show` validate and print it with
   no secret present: a `{key}` stays literal. The service and a preflight that holds the secrets
   resolve the keys through the same code path.
2. **Env only where env is the interface.** That covers the sealed secrets (still `${NAME}`
   references), libpq's `DATABASE_URL`/`PGPASSFILE`, and the env interfaces of third-party images:
   WAL-G's `WALG_*`/`AWS_*` and dstack-ingress's `DOMAIN`. These are written as literals in the
   environment's compose overlay, never taken from the environment at render time.
3. **Variants are standard Compose overrides.**
   - `compose.yaml` holds every service of the topup CVM.
   - Each variant is an override that removes what it does not run with `!reset null`:
     `compose.service.yaml` removes `restore-check`, and `compose.restore-check.yaml` removes
     `dstack-ingress`, `smokescreen`, `heartbeat`, and `backup`.
   - (An inert `profiles:` entry would not do: Compose v2.26 keeps inactive-profile services in
     `config` output, still carrying `profiles:`.)
4. **Public settings live in reviewed files, not GitHub.** The GitHub Environment holds only 3
   deployment-state variables.
5. **Rendering uses Compose itself**, pinned by sha256 to v2.26.0 for stable attested bytes (the CVM runs v2.26.1):
   `config --no-interpolate`, plus three bounded deploy-time inputs. Those inputs are image
   digests, the gateway domain (service only), and the restore instance's origin (restore-check
   only). Each has a restricted format and there is no general `--set`. The output is Compose's
   canonical YAML.
6. **One artifact policy** (`deploy/compose-policy.jq`) judges the *merged* artifact wherever it
   is checked: `validate-compose.sh`, `preflight.sh`, and `verify-attestation.sh`. It rules on
   the service set, the ports, credential mounts, the egress, restore isolation, and where each
   secret reference may appear.
7. **Services:** `heartbeat`, `keys`, and `migrate` are services of their own (§4). Config names
   carry their content digest. `restore` is in the local drill overlay only.
8. **Fork-free deployment from versioned releases.** `render.sh` and preflight accept any
   environment directory, and the example environment has no Phala value. A `v<version>` tag
   publishes the images, the deploy kit, and the Phala Cloud template's compose; Deploy is a reusable
   workflow run at a release against the caller's committed environment directory, so an operator
   keeps only its environment in its own repository.
9. **A `{key}` may only fill a whole path segment or a whole query value**, and substitution must
   leave the URL's authority unchanged.
10. **Inline config consumers require a writable root filesystem.** Compose v2.26.0's
    [injectConfigs](https://github.com/docker/compose/blob/v2.26.0/pkg/compose/secrets.go)
    copies a tar archive to `/` through `CopyToContainer` before starting the container. Docker's
    [archive extraction](https://github.com/moby/moby/blob/v26.0.0/daemon/archive_unix.go)
    rejects that extraction point when the root filesystem is read-only, even with tmpfs at the
    config target's parent. topup therefore uses `read_only: false` in every variant; uid/gid 999,
    root-owned `0444` configs in root-owned directories, dropped capabilities, no-new-privileges, finite
    resource limits and read-only credential mounts remain. The root filesystem can now be
    written wherever Unix permissions allow uid 999; `/tmp` remains tmpfs. smokescreen and
    heartbeat consume no configs and retain read-only root filesystems. The reference product
    already uses a writable root filesystem and runs as uid/gid 10001 in its image.
    The rehearsal inherits these same policies. `deploy/tests/compose-startup.sh` exercises
    injection, byte equality, topup config permissions and recreation on real rendered service,
    restore-check, template and product definitions, substituting bounded probes for application
    processes and removing external connections. Application health remains the rehearsal's job.

## 2. Principle: four kinds of input, each with one home

Topology, the environment's public settings, deploy-time facts, and secrets;
[Attested settings](../../deploy/README.md#attested-settings) has the table. The first three are
attested. Of the secrets, only the names are: the sealed names are the `${…}` references of the
rendered artifact. The base compose declares the common ones, and the environment overlay its keyed
providers' keys, so there is no separate list to keep in sync: `allowed_envs`, the unsealed env file
Deploy sends, and preflight all read the names from the artifact.

## 3. Rendering

Rendering runs in three steps:

1. The pinned Compose merges the files: `-p dstack --project-directory deploy -f STACK -f ENV/compose.yaml
   -f VARIANT config --no-interpolate --format json`. Here `STACK` is `compose.yaml`, or
   `product/compose.yaml` (with no variant) when the directory has a `config.json`. This keeps the
   secret references and `$$` escapes. Merged environments come out as `KEY=VALUE` lists, and
   render.sh turns them back into maps.
2. `jq` applies the inputs:
   - pins each `phala-pay`, `postgres-walg`, and `phala-pay-reference-product` image to the
     release's `repository@sha256`, and fails on any unpinned image;
   - sets dstack-ingress's `GATEWAY_DOMAIN`, or appends `--public-origin` to the read-only topup;
   - inlines each `file:` config as `content`, with `$` escaped, named `<name>_<sha256[:12]>`, and
     renames every service's `configs[].source` to match.
3. `config --no-interpolate` produces canonical YAML, and `compose-policy.jq` checks the result
   before it is printed.

Formats: `--images` is a JSON object of image name to `repository@sha256:<64 hex>`. `--gateway-domain`
is a lowercase host name. `--origin` is an `https://` origin, restore-check only.
`--project-name` is for local rehearsals only; the CVM's project is `dstack`.

Verified on v2.26.0 and v5.5.1:

- `--no-interpolate` keeps `${S:-}` and `$$`;
- `!reset null` removes a service;
- an inactive-profile service stays in the output, with its `profiles:`;
- both versions produce byte-identical output, which v2.26.0 loads.

The output bakes the project name into resource names (`name: dstack`, `dstack_pgdata`), and these
are exactly the names the CVM derives from `/dstack`.

**Where a secret may appear.** `compose-policy.jq` allows a `${NAME:-}` reference only as the whole
value of an environment key it names:

| Secret | Allowed positions |
|---|---|
| `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | `postgres`/`backup` env of the same key (service/template); `postgres` only (restore-check) |
| `SENTRY_DSN` | `topup` `SENTRY_DSN` |
| `TOPUP_RPC_<ID>_KEY` | `topup`/`restore-check` env of the same key |
| `PRODUCT_API_KEY` | `product` `PRODUCT_API_KEY` |

Once every `$$` is removed, no other `$` may remain anywhere: not in a config's content, a command,
or another key. A sealed value therefore cannot fill the admin key, the origin, or an RPC host.

## 4. Services

| Service | Decision | Evidence |
|---|---|---|
| `keys` | a service | See the paragraph below the table. |
| `migrate` | a service | A one-shot init job gated by `service_completed_successfully` is the Compose idiom. Folding it into topup would hand topup the owner login. |
| `heartbeat` | service variant only | Its row is the RPO anchor (`restored_heartbeat_at` within 120 s of the failure point) and the steady commit that keeps WAL flowing. `topup run` checks the contracts over RPC before it touches the database, waits for the lease-owner lock, and exits on any task failure. Folded into it, an RPC outage or a crash loop would stop the heartbeat and produce false RPO findings. |
| `smokescreen`, `backup` | service variant only | They would idle in restore-check. |
| `restore` | `local/restore-drill.compose.yml` only | Only the local [restore drill](../../deploy/RESTORE.md#local-and-ci-drills) runs it; it is never started on a CVM. |
| Config names | carry their content digest | See the paragraph below the table. |

**`keys`.** The Postgres and WAL-G images cannot call dstack, so something must derive their
passwords and backup key into tmpfs. The separation this buys is by mount and by database role:
`postgres`, `backup`, and `migrate` see only the credential files they mount, and topup logs in as
`topup_service`, never as the owner. It is not KMS isolation. `keys`, `topup`, `restore-check`,
and dstack-ingress mount the dstack socket, and any socket holder can derive any path, so a
compromised `topup` could derive the owner password.

**Digest-named configs.** Compose v2.26.0 hashes only the service definition
(`pkg/compose/hash.go`) and copies config content only at container creation
(`createMobyContainer` → `injectConfigs`). A content-only change would therefore keep the old file,
and some trigger is still needed. Naming each config after its digest is Compose's documented
config rotation practice (kustomize hashes ConfigMap names the same way). The services'
`configs[].source` references change with the name, so exactly the services that mount a changed
config have a new definition. v2.26.0 also force-recreates every service that `depends_on` a
recreated one (`convergence.go:538`, `setDependentLifecycle`). The goal is therefore scoped: a
route change recreates `topup` and its dependent dstack-ingress, but not the Postgres container.
On a CVM an upgrade restarts the whole stack anyway, since `app-compose.service` stops it, so
recreation is about container identity, not uptime. `make cvm-rehearsal` checks the lifecycle.

## 5. Alternatives rejected, with evidence

- **`profiles` as the variant switch.** The switch is runtime state (`--profile`/`COMPOSE_PROFILES`)
  outside the attested file, and dstack passes neither. Compose v2.26 also keeps an inactive
  profile's service in `config` output, so the artifact would still carry it.
- **`include`.** It imports whole projects and cannot modify an existing service.
- **Compose `secrets:` with `environment:` sources.** v2.26.0 writes a secret only when it creates
  the container. After `phala envs update` (a restart, with an unchanged hash) every container would
  keep the old secret. Tested.
- **`env_file:` with dstack's decrypted env.** It would hand every sealed secret to every service
  that lists it.
- **Interpolating public settings at render time.** `config` would resolve the secret references
  too, and `$${…}` escapes survive as literals. Verified.
- **Two complete compose files.** They duplicate ~200 lines that must then be proved equal.
- **Routes as separate files next to `topup.yaml`.** That keeps 4 configs and mounts, and makes the
  renderer discover files.

## 6. Risks

- **The artifact is canonical YAML** (no comments, explicit resource names). Merchants pin only
  the compose hash (`docs/integration.md`, "Pin what you trust").
- **A pinned tool.** `render.sh` refuses any Compose but v2.26.0 by sha256.
- **Volume identity.** Rendering under any project name but `dstack` would move the CVM onto new
  empty volumes. `render.sh` fixes `-p dstack`, and the policy asserts the volume names.
- **Restore credentials.** `instances add` inherits the source app-compose's `allowed_envs`, so
  restore-check uses the allowed `AWS_*` names. Always pass its own read-only env file; omitting
  it inherits live read-write values. Preflight requires both storage values even with
  `--unsealed`, but cannot prove token permissions; the operator must issue **Object Read only**
  as [RESTORE.md](../../deploy/RESTORE.md#render-it-and-its-env-file) requires.
- **Inherited app-compose.** The backend copies every source field except `docker_compose_file`
  and `pre_launch_script`, including the service's PROXY-on 443 `port_policy`. Restore-check's
  exact expected policy must match it, even though only 8081 is published. Gateway/KMS flags,
  public flags, `secure_time`, and legacy `features` retain their source settings; current
  restore checks have no different expectation for them. The full app-compose is hash-bound by
  attestation. Preflight and the local Docker drill inspect the Docker compose, without an
  app-compose; the attestation regression tests the inherited fields against both environments.
