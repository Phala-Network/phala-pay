//! End-to-end checks for the command-line scaffold.

use std::process::Command;

/// The `topup` command with the RPC keys the fixture configuration names.
fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_topup"));
    command
        .env("TOPUP_RPC_ANKR_KEY", "test-sealed-0123456789")
        .env("TOPUP_RPC_INFURA_KEY", "test-sealed-0123456789")
        .args(args);
    command
}

/// What a command printed.
struct Printed {
    stdout: String,
    stderr: String,
}

/// Runs the command, which must succeed or fail as `success` says.
#[track_caller]
fn run(command: &mut Command, success: bool) -> Printed {
    let output = command.output().expect("topup process should start");
    assert_eq!(output.status.success(), success, "{command:?}: {output:?}");
    Printed {
        stdout: String::from_utf8(output.stdout).expect("UTF-8 output"),
        stderr: String::from_utf8(output.stderr).expect("UTF-8 diagnostics"),
    }
}

/// Runs the command, which must succeed.
#[track_caller]
fn succeeds(command: &mut Command) -> Printed {
    run(command, true)
}

/// Runs the command, which must fail with `message` on stderr.
#[track_caller]
fn fails(command: &mut Command, message: &str) {
    let Printed { stderr, .. } = run(command, false);
    assert!(stderr.contains(message), "{command:?}: {stderr}");
}

/// Runs the command, which must fail with `message` in its log, on stdout.
#[track_caller]
fn logs_failure(command: &mut Command, message: &str) {
    let Printed { stdout, .. } = run(command, false);
    assert!(stdout.contains(message), "{command:?}: {stdout}");
}

/// A service configuration around the route fixture, written to a temporary file removed on drop.
struct ConfigFile(std::path::PathBuf);

impl ConfigFile {
    fn new(origin: &str) -> Self {
        let route = include_str!("../fixtures/phala-cloud-pha.yaml")
            .lines()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let path = std::env::temp_dir().join(format!("topup-cli-{}.yaml", uuid::Uuid::new_v4()));
        std::fs::write(
            &path,
            format!(
                "environment: staging\n\
                 max_attached_pending_refunds: 2\n\
                 max_refund_attachments_per_day: 1\n\
                 public_origin: {origin}\n\
                 admin_key:\n  \
                   id: admin/v1\n  \
                   public_key: 11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=\n\
                 {rpc}\nroutes:\n  -\n{route}\n",
                rpc = include_str!("../fixtures/chain-rpc.yaml")
            ),
        )
        .expect("write the configuration");
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().expect("UTF-8 temporary path")
    }
}

impl Drop for ConfigFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The path of a file of the repository, from this crate's directory.
fn repository(path: &str) -> String {
    format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))
}

fn json(printed: &str) -> serde_json::Value {
    serde_json::from_str(printed).expect("JSON output")
}

const ROUTE: &str = "tests/fixtures/phala-cloud-pha.yaml";
const STAGING: &str = "../../deploy/environments/phala-network/staging/topup-okms/topup.yaml";
const ACCOUNT: &str = "acct_0123456789abcdef0123456789abcdef";

#[test]
fn help_and_version_succeed() {
    for argument in ["--help", "--version"] {
        succeeds(&mut command(&[argument]));
    }
}

#[test]
fn commands_on_the_database_require_its_url() {
    let config = ConfigFile::new("https://topup.example");
    for arguments in [
        ["heartbeat"].as_slice(),
        &["migrate"],
        &["run", "--config", config.path()],
    ] {
        logs_failure(
            command(arguments).env_remove("DATABASE_URL"),
            &format!("DATABASE_URL is required for {}", arguments[0]),
        );
    }
}

#[test]
fn run_refuses_an_invalid_configuration_or_origin() {
    let database = "postgres://unused@127.0.0.1:1/unused";
    let config = ConfigFile::new("https://topup.example/v1");
    logs_failure(
        command(&["run", "--config", config.path()]).env("DATABASE_URL", database),
        "public origin must not include a path, query, or fragment",
    );

    let config = ConfigFile::new("https://topup.example");
    let origin = ["--public-origin", "ftp://topup.example"];
    logs_failure(
        command(&["run", "--config", config.path()])
            .args(origin)
            .env("DATABASE_URL", database),
        "invalid --public-origin",
    );
}

/// The restore report is part of the read-only service only.
#[test]
fn restore_report_requires_read_only() {
    let report = ["--restore-report", "/tmp/report.json"];
    fails(
        command(&["run", "--config", "unused.yaml"]).args(report),
        "--read-only",
    );
}

/// A failed check is published to --report too, for the read-only `/healthz`.
#[test]
fn restore_check_reports_failures() {
    let config = ConfigFile::new("https://topup.example");
    let report =
        std::env::temp_dir().join(format!("topup-restore-check-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&report);
    let output = command(&["restore-check", "--config", config.path(), "--report"])
        .arg(&report)
        .args(["--failure-at", "2026-10-06T00:00:00Z"])
        .env_remove("DATABASE_URL")
        .output()
        .expect("topup process should start");
    assert!(!output.status.success());
    let written = json(&std::fs::read_to_string(&report).expect("report written"));
    std::fs::remove_file(&report).expect("report removed");
    assert_eq!(written["status"], "failed");
    assert_eq!(
        written["failures"][0],
        "failed to connect to the restored database"
    );
}

/// A check removes an earlier run's report before it does anything else, so `/healthz` never shows
/// that report while the check runs or after it died. The database here accepts and never answers.
#[test]
fn restore_check_removes_an_earlier_report_first() {
    let config = ConfigFile::new("https://topup.example");
    let database = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    database.set_nonblocking(true).expect("nonblocking");
    let port = database.local_addr().expect("address").port();
    let report =
        std::env::temp_dir().join(format!("topup-restore-stale-{}.json", std::process::id()));
    std::fs::write(&report, r#"{"status":"ok"}"#).expect("earlier report written");
    let mut check = command(&["restore-check", "--config", config.path(), "--report"])
        .arg(&report)
        .env(
            "DATABASE_URL",
            format!("postgres://postgres@127.0.0.1:{port}/topup"),
        )
        .spawn()
        .expect("topup process should start");
    // The check has reached the database, and hangs there.
    let started = std::time::Instant::now();
    let _connection = loop {
        match database.accept() {
            Ok(connection) => break connection,
            Err(error) => assert!(started.elapsed().as_secs() < 30, "no connection: {error}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let stale = report.exists();
    check.kill().expect("check killed");
    check.wait().expect("check exited");
    let _ = std::fs::remove_file(&report);
    assert!(
        !stale,
        "the earlier report outlived the start of a new check"
    );
}

#[test]
fn restore_check_needs_a_failure_instant_for_an_lsn() {
    fails(
        command(&["restore-check", "--expected-lsn", "0/0"]).args(["--config", "unused.yaml"]),
        "--failure-at",
    );
}

/// `config check` and `config show` need no secret; `--secrets` checks each key against its URL
/// and prints no value.
#[test]
fn config_commands_validate_without_secrets_and_check_them_on_request() {
    let sealed = ("TOPUP_RPC_ANKR_KEY", "sealed-key-0123456789");
    let config = ConfigFile::new("https://topup.example");
    succeeds(command(&["config", "check", config.path()]).env_remove(sealed.0));

    let shown = succeeds(command(&["config", "show", config.path()]).env(sealed.0, sealed.1));
    let resolved = json(&shown.stdout);
    assert_eq!(
        resolved["rpc"][0]["read"]["url"],
        "https://rpc.ankr.com/eth/{key}"
    );
    assert_eq!(
        resolved["routes"][0]["merchant"]["quote_ttl_seconds"]["default"],
        900
    );
    assert!(!shown.stdout.contains("sealed-key"));

    let check = ["config", "check", "--secrets", config.path()];
    fails(
        command(&check).env_remove(sealed.0),
        "TOPUP_RPC_ANKR_KEY is required",
    );
    let checked = succeeds(command(&check).env(sealed.0, sealed.1));
    for printed in [checked.stdout, checked.stderr] {
        assert!(!printed.contains("sealed-key"), "{printed}");
    }

    succeeds(&mut command(&["config", "check", &repository(STAGING)]));
}

#[test]
fn config_check_reports_the_configured_twap_sampler_interval() {
    let config = ConfigFile::new("https://topup.example");
    let staging = std::fs::read_to_string(repository(STAGING)).unwrap();
    std::fs::write(
        config.path(),
        format!("twap_sample_interval_s: 120\n{staging}"),
    )
    .unwrap();
    let checked = succeeds(&mut command(&["config", "check", config.path()]));
    assert!(checked.stdout.contains("sample_interval_s=120"));
    for printed in [checked.stdout, checked.stderr] {
        assert!(!printed.contains("sample_interval_s=300"), "{printed}");
    }
    let shown = succeeds(&mut command(&["config", "show", config.path()]));
    assert_eq!(json(&shown.stdout)["twap_sample_interval_s"], 120);
}

#[test]
fn attest_requires_a_hex_nonce_and_an_account() {
    let oversized = "ab".repeat(33);
    for (arguments, message) in [
        (["--account", ACCOUNT].as_slice(), "--nonce"),
        (&["--nonce", "00"], "--account"),
        (
            &["--account", ACCOUNT, "--nonce", "not-hex"],
            "valid hexadecimal",
        ),
        (
            &["--account", ACCOUNT, "--nonce", ""],
            "non-empty hexadecimal",
        ),
        (
            &["--account", ACCOUNT, "--nonce", &oversized],
            "at most 32 bytes",
        ),
        (
            &["--account", "cus_1", "--version", "1", "--nonce", "00"],
            "acct_ id",
        ),
        (
            &["--account", ACCOUNT, "--version", "0", "--nonce", "00"],
            "acct_ id",
        ),
    ] {
        fails(command(&["attest"]).args(arguments), message);
    }
}

#[test]
fn route_validate_accepts_the_valid_fixture() {
    let printed = succeeds(&mut command(&["route", "validate", &repository(ROUTE)])).stdout;
    assert!(printed.contains("valid at schema level"));
    assert!(printed.contains("on-chain deployment and Safe control were not checked"));
}

#[test]
fn route_validate_requires_template_mode_for_placeholders() {
    let template = repository("../../examples/phala-cloud-pha.yaml");
    fails(
        &mut command(&["route", "validate", &template]),
        "forwarder_factory",
    );
    let printed = succeeds(&mut command(&[
        "route",
        "validate",
        "--template",
        &template,
    ]));
    assert!(printed.stdout.contains("route template"));
}

#[test]
fn route_show_prints_the_resolved_route_as_json() {
    let shown = succeeds(&mut command(&["route", "show", &repository(ROUTE)]));
    assert_eq!(
        json(&shown.stdout)["merchant"]["quote_ttl_seconds"]["default"],
        900
    );
}

#[test]
fn route_commands_refuse_invalid_content_and_missing_files() {
    let invalid = repository("../../contracts/test-vectors/create2.json");
    fails(&mut command(&["route", "validate", &invalid]), "is invalid");
    for action in ["validate", "show"] {
        fails(
            &mut command(&["route", action, "/definitely/missing/route.yaml"]),
            "failed to read",
        );
    }
}

#[test]
fn restore_check_help_requires_a_stopped_service() {
    let help = succeeds(&mut command(&["restore-check", "--help"])).stdout;
    assert!(help.contains("--config"));
    assert!(help.contains("processes are stopped"));
}
