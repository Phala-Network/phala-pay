use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use super::business::AlertState;
use super::reporting::CronMonitor;

/// Independent base-backup and WAL recovery evidence on the shared volume.
const BACKUP_MARKER_DIRECTORY: &str = "/run/topup-observability";
const CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// Sampling, segment switches, and uploads must fit inside the one-minute recovery target.
const BACKUP_MAX_AGE_S: u64 = 60;
const BASE_MAX_AGE_S: u64 = 48 * 3600;
const PROGRESS_MAX_AGE_S: u64 = 45;
const ALERT: &str = "TopupBackupUnhealthy";
const COMPONENT: &str = "backup";
/// Unhealthy this long before the alert, as long as the monitor's three failed check-ins, so a
/// restart (one segment switch, upload and progress sample) stays quiet.
const ALERT_AFTER_S: i64 = 120;

/// Why recovery evidence is unhealthy, the most specific first when several apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    /// A marker is missing, malformed, or in the future.
    InvalidMarker,
    /// The backup job stopped sampling WAL progress.
    ProgressStale,
    /// No current-timeline base backup is verified, or it is too old.
    BaseBackup,
    /// A completed segment has waited too long for its upload.
    ArchiveBacklog,
    /// The newest archived segment is too old: the bound on lost commits.
    WalAge,
}

impl Cause {
    const fn name(self) -> &'static str {
        match self {
            Self::InvalidMarker => "invalid_marker",
            Self::ProgressStale => "progress_stale",
            Self::BaseBackup => "base_backup",
            Self::ArchiveBacklog => "archive_backlog",
            Self::WalAge => "wal_age",
        }
    }
}

/// An unhealthy observation: its cause, the measured value, and the limit it exceeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Failure {
    cause: Cause,
    observed: u64,
    limit: u64,
}

const INVALID_MARKER: Failure = Failure {
    cause: Cause::InvalidMarker,
    observed: 1,
    limit: 0,
};

/// Requires a recent base backup and fresh WAL progress, independently of PostgreSQL.
pub async fn monitor_backup(cancellation: CancellationToken) {
    let directory = Path::new(BACKUP_MARKER_DIRECTORY);
    let monitor = CronMonitor::backup();
    let mut alert = BackupAlert::default();
    loop {
        super::capacity::observe().await;
        let now = unix_now();
        let health = check(directory, now);
        monitor.check_in(health.is_ok());
        if let Some(failure) = alert.observe(i64::try_from(now).unwrap_or(i64::MAX), health) {
            let evidence = |name| std::fs::read_to_string(directory.join(name)).unwrap_or_default();
            // No alert tag: a log line and a breadcrumb of the alert, not an event.
            tracing::warn!(
                cause = failure.cause.name(),
                observed = failure.observed,
                limit = failure.limit,
                now,
                last_backup = evidence("last-backup-unix-seconds").trim(),
                wal_progress = evidence("wal-progress").trim(),
                "backup evidence unhealthy"
            );
        }
        tokio::select! {
            () = cancellation.cancelled() => return,
            () = sleep(CHECK_INTERVAL) => {}
        }
    }
}

/// One alert per continuous failure, whatever its causes. Tags identify an alert in Sentry and in
/// the `alerts` table, so the cause is a field: a restart that finds another cause continues the
/// same alert, and any healthy check resolves it.
#[derive(Default)]
struct BackupAlert {
    since: Option<i64>,
    logged: Option<Cause>,
    state: AlertState,
}

impl BackupAlert {
    /// Returns the failure when its cause is new, for the log.
    fn observe(&mut self, now: i64, health: Result<(), Failure>) -> Option<Failure> {
        let Err(failure) = health else {
            self.since = None;
            self.logged = None;
            self.state.due(now, ALERT, COMPONENT, None);
            return None;
        };
        let since = *self.since.get_or_insert(now);
        if now.saturating_sub(since) >= ALERT_AFTER_S
            && let Some(severity) = self.state.due(now, ALERT, COMPONENT, Some("critical"))
        {
            tracing::warn!(
                tags.alert = ALERT,
                tags.component = COMPONENT,
                tags.severity = severity,
                cause = failure.cause.name(),
                observed = failure.observed,
                threshold = failure.limit,
                "backup health threshold exceeded"
            );
        }
        let changed = self.logged.replace(failure.cause) != Some(failure.cause);
        changed.then_some(failure)
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// The marker's exactly `N` unsigned integers.
fn marker<const N: usize>(path: &Path) -> std::io::Result<[u64; N]> {
    std::fs::read_to_string(path)?
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<Vec<u64>, _>>()
        .map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))?
        .try_into()
        .map_err(|_| ErrorKind::InvalidData.into())
}

fn check(directory: &Path, now: u64) -> Result<(), Failure> {
    let age = |timestamp: u64| {
        now.checked_sub(timestamp)
            .filter(|_| timestamp > 0)
            .ok_or(INVALID_MARKER)
    };
    let within = |cause, observed, limit| {
        if observed <= limit {
            Ok(())
        } else {
            Err(Failure {
                cause,
                observed,
                limit,
            })
        }
    };
    // The WAL gap in bytes is required but only a diagnostic. A sample taken while a completed
    // segment uploads is over one segment (16 MiB) behind, and it repeats for minutes because
    // sampling and archive_timeout both run every 30 seconds. The age of the newest archived
    // segment already bounds the loss: a commit in a later segment is newer than that segment's
    // last write.
    let [checked_at, backlog_age, _gap] =
        marker(&directory.join("wal-progress")).map_err(|_| INVALID_MARKER)?;
    let [wal] = marker(&directory.join("last-backup-unix-seconds")).map_err(|_| INVALID_MARKER)?;
    let base = match marker(&directory.join("last-base-backup-unix-seconds")) {
        Ok([base]) => Some(age(base)?),
        // The backup job removes it until a base backup on the current timeline is verified.
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(_) => return Err(INVALID_MARKER),
    };
    let wal_age = age(wal)?;
    within(Cause::ProgressStale, age(checked_at)?, PROGRESS_MAX_AGE_S)?;
    within(Cause::BaseBackup, base.unwrap_or(u64::MAX), BASE_MAX_AGE_S)?;
    within(Cause::ArchiveBacklog, backlog_age, BACKUP_MAX_AGE_S)?;
    within(Cause::WalAge, wal_age, BACKUP_MAX_AGE_S)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 200_000;

    /// Health of a directory holding the base, WAL and progress markers (`None`: no file).
    fn health(base: Option<&str>, wal: Option<&str>, progress: Option<&str>) -> Result<(), Cause> {
        let directory = std::env::temp_dir().join(format!("backup-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        for (name, value) in [
            ("last-base-backup-unix-seconds", base),
            ("last-backup-unix-seconds", wal),
            ("wal-progress", progress),
        ] {
            if let Some(value) = value {
                std::fs::write(directory.join(name), format!("{value}\n")).unwrap();
            }
        }
        let health = check(&directory, NOW);
        std::fs::remove_dir_all(directory).unwrap();
        health.map_err(|failure| failure.cause)
    }

    #[test]
    fn a_sample_taken_while_a_segment_uploads_is_healthy() {
        // Right after a switch the insert position is one segment plus its 40-byte page header
        // past the last archived segment. deploy/tests/walg-archive-switch.sh takes this sample.
        let base = Some("199900");
        assert_eq!(
            health(base, Some("199970"), Some("200000 0 16777256")),
            Ok(())
        );
        // The same gap never hides an upload that is really late.
        assert_eq!(
            health(base, Some("199939"), Some("200000 0 16777256")),
            Err(Cause::WalAge)
        );
        assert_eq!(
            health(base, Some("199939"), Some("200000 61 16777256")),
            Err(Cause::ArchiveBacklog)
        );
    }

    #[test]
    fn every_time_limit_holds_at_its_boundary() {
        let (base, wal, progress) = (Some("27200"), Some("199940"), Some("199955 60 0"));
        assert_eq!(health(base, wal, progress), Ok(()));
        for (base, wal, progress, cause) in [
            (Some("27199"), wal, progress, Cause::BaseBackup),
            (None, wal, progress, Cause::BaseBackup),
            (base, Some("199939"), progress, Cause::WalAge),
            (base, wal, Some("199954 60 0"), Cause::ProgressStale),
            (base, wal, Some("199955 61 0"), Cause::ArchiveBacklog),
        ] {
            assert_eq!(health(base, wal, progress), Err(cause));
        }
    }

    #[test]
    fn missing_malformed_and_future_markers_fail_closed() {
        let (base, wal, progress) = (Some("199900"), Some("200000"), Some("200000 0 0"));
        assert_eq!(health(base, wal, progress), Ok(()));
        for progress in [
            None,
            Some(""),
            Some("200000 0"),
            Some("200000 0 x"),
            Some("200000 0 -1"),
            Some("200000 -2 0"),
            Some("200000 0 0 0"),
            Some("200001 0 0"),
        ] {
            assert_eq!(health(base, wal, progress), Err(Cause::InvalidMarker));
        }
        for wal in [None, Some(""), Some("x"), Some("0"), Some("200001")] {
            assert_eq!(health(base, wal, progress), Err(Cause::InvalidMarker));
        }
        for base in [Some(""), Some("x"), Some("0"), Some("200001")] {
            assert_eq!(health(base, wal, progress), Err(Cause::InvalidMarker));
        }
    }

    const fn failure(cause: Cause) -> Result<(), Failure> {
        Err(Failure {
            cause,
            observed: 61,
            limit: 60,
        })
    }

    /// The cause of each Sentry event sent by detectors that each start afresh, as after a
    /// restart. Every event must continue the one alert that a healthy check resolves.
    fn alerts(detectors: &[&[(i64, Result<(), Failure>)]]) -> Vec<String> {
        let events = sentry::test::with_captured_events(|| {
            tracing::subscriber::with_default(super::super::log_subscriber(std::io::sink), || {
                for observations in detectors {
                    let mut alert = BackupAlert::default();
                    for (now, health) in *observations {
                        alert.observe(*now, *health);
                    }
                }
            });
        });
        let resolved = std::collections::BTreeMap::from([("component".into(), COMPONENT.into())]);
        events
            .into_iter()
            .map(|event| {
                assert_eq!(event.tags["alert"], ALERT);
                assert_eq!(event.tags["severity"], "critical");
                assert_eq!(
                    crate::alerts::grouping_key(&event.tags),
                    crate::alerts::grouping_key(&resolved)
                );
                let sentry::protocol::Context::Other(fields) =
                    &event.contexts["Rust Tracing Fields"]
                else {
                    panic!("tracing fields missing");
                };
                fields["cause"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn a_continuous_failure_alerts_once_even_when_its_cause_changes() {
        assert_eq!(
            alerts(&[&[
                (0, failure(Cause::WalAge)),
                (119, failure(Cause::ArchiveBacklog)),
                (120, failure(Cause::ArchiveBacklog)),
                (135, failure(Cause::WalAge)),
                (3_000, failure(Cause::InvalidMarker)),
            ]]),
            ["archive_backlog"]
        );
    }

    #[test]
    fn a_restart_that_finds_another_cause_continues_the_same_alert() {
        assert_eq!(
            alerts(&[
                &[(0, failure(Cause::WalAge)), (120, failure(Cause::WalAge))],
                &[
                    (200, failure(Cause::ProgressStale)),
                    (320, failure(Cause::ProgressStale)),
                ],
                &[(400, Ok(()))],
            ]),
            ["wal_age", "progress_stale"]
        );
    }

    #[test]
    fn recovery_ends_the_alert_and_restarts_its_clock() {
        assert_eq!(
            alerts(&[&[
                // A restart: unhealthy until the first segment switch, upload and sample.
                (0, failure(Cause::ProgressStale)),
                (105, failure(Cause::BaseBackup)),
                (119, Ok(())),
                (120, failure(Cause::WalAge)),
                (239, failure(Cause::WalAge)),
                (240, failure(Cause::WalAge)),
                (255, Ok(())),
                (270, failure(Cause::BaseBackup)),
                (390, failure(Cause::BaseBackup)),
            ]]),
            ["wal_age", "base_backup"]
        );
    }

    #[test]
    #[tracing_test::traced_test]
    fn recovery_resolves_the_alert_once() {
        let mut alert = BackupAlert::default();
        alert.observe(0, failure(Cause::WalAge));
        alert.observe(120, failure(Cause::WalAge));
        alert.observe(135, failure(Cause::ArchiveBacklog));
        alert.observe(150, Ok(()));
        alert.observe(165, Ok(()));
        logs_assert(|lines: &[&str]| {
            let resolved: Vec<_> = lines
                .iter()
                .filter(|line| line.contains("business health alert resolved"))
                .collect();
            if resolved.len() == 1 && resolved[0].contains(ALERT) {
                Ok(())
            } else {
                Err(format!("expected one recovery: {resolved:?}"))
            }
        });
    }
}
