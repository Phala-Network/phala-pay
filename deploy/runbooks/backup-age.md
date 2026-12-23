# Backup age

**Trigger:** the `topup-backup` monitor (three `error` check-ins in a row, or missed check-ins), or
`TopupBackupUnhealthy` after two unhealthy minutes. One continuous failure is one alert with hourly
reminders, and it resolves on the first healthy check. Its `component` is the cause when it fired;
the log line `backup evidence unhealthy`, a breadcrumb of the event, records each later cause with
the markers' contents.

| `component` | Meaning | Look first at |
|---|---|---|
| `archive_backlog` | a completed segment has waited over 60 seconds: uploads fail or hang | object storage, credentials |
| `wal_age` | the newest archived segment is over 60 seconds old and nothing older waits: segments are not switching | the heartbeat, PostgreSQL |
| `base_backup` | no base backup on the current timeline is verified, or it is over 48 hours old | the `backup` service, storage listing |
| `progress_stale` | the last WAL progress sample is over 45 seconds old | the `backup` service |
| `invalid_marker` | a WAL marker is missing, or any marker is malformed or in the future | the `backup` and `postgres` services, the shared volume, the clock |

**Impact:** the service continues, but the recoverable point falls behind the one-minute RPO; a
database failure now would lose more data, on every route.

## First steps

1. During a restore the replacement archives nothing and runs no loop: expected, see
   [RESTORE.md](../RESTORE.md#the-restore-check-variant). A staging drill never affects this
   monitor.
2. List the newest archived segment with the owner's storage credentials:

   ```sh
   aws s3 ls "${WALG_S3_PREFIX%/}/wal_005/" --endpoint-url "$AWS_ENDPOINT" | tail -1
   ```

3. Check object storage health and the sealed credentials' permissions (R2 dashboard).

Inspect these shared-volume markers separately:

- `last-base-backup-unix-seconds`: a verified current-timeline base backup, at most 48 hours old.
  Missing means no restorable base backup has been verified. First-backup failures keep retrying
  with capped backoff; WAL uploads alone cannot make health green.
- `last-backup-unix-seconds`: the uploaded segment's data mtime, not upload completion time.
  Old backlog uploads retain their old age.
- `wal-progress`: observation Unix time, oldest `.ready` backlog age in seconds, and bytes from
  the last archived segment end to the current insert LSN. Health requires observation ≤45 seconds
  and backlog ≤60 seconds. The gap is a diagnostic: just over 16 MiB (one segment) is normal while
  a segment uploads, and several segments mean archiving falls behind the write rate. Missing,
  malformed or future values fail closed.

Check `wal-g backup-list --json` through `walg-cron run base`, compare names with the current
PostgreSQL timeline, and inspect `pg_stat_archiver` and `pg_wal/archive_status`. Object arrival
time alone cannot prove recovery freshness. See [operation deadlines](../RESTORE.md#bounded-backup-and-recovery-operations).

## Decide

- New segments keep arriving but the monitor is stale: the marker is not refreshed, or `topup`
  cannot read it; escalate to Engineering.
- No new segments and storage reachable: archiving or the heartbeat that forces one segment a
  minute has stopped, or the credentials lost write access. Fix the credentials and re-seal them
  ([deploy/README.md, "Sealing the secrets"](../README.md#sealing-the-secrets)); otherwise
  **HUMAN-ONLY:** restart the CVM (`deploy/phala cvms restart "$TOPUP_CVM_ID"`).
- Storage unavailable: a provider outage; escalate and never delete WAL or backups.

## Done when

A current-timeline base backup and WAL data younger than one minute are verified, `topup-backup` checks in `ok`, and a later
[restore drill](../RESTORE.md#staging-restore-drill) passes within RPO and RTO. Never take an
unencrypted backup as a substitute.
