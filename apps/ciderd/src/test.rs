use super::{Cli, CookieExposure, classify_cookie_exposure, finish_boot_pass};
use crate::config::CiderdConfig;
use cider_api::TrustConfig;
use cider_common::config::CookieSecureMode;
use cider_common::tracing as cider_tracing;
use clap::Parser;
use clap::error::ErrorKind;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;

fn parse_cli(args: &[&str]) -> Cli {
    // clap requires the binary name as argv[0].
    let mut owned: Vec<String> = vec![SERVICE_NAME.to_owned()];
    for a in args {
        owned.push((*a).to_owned());
    }
    Cli::try_parse_from(owned).expect("parse cli")
}

const SERVICE_NAME: &str = "ciderd";

const BOUND: Duration = Duration::from_mins(1);
const LOG_FILTER_CHILD_ENV: &str = "CIDERD_TEST_LOG_FILTER_CHILD";
const LOG_FILTER_CHILD_TEST: &str = "test::production_log_filter_child";

// The production subscriber, and the `log` bridge it installs, are
// process-global, so they run in a child copy of this test binary that
// executes only `production_log_filter_child`, never beside the parallel
// suite. Records go through the real `log` -> tracing-log path lofty uses.
#[test]
fn production_log_filter_drops_lofty_warnings_but_no_other_crates() {
    let output = Command::new(std::env::current_exe().expect("test binary path"))
        .args([LOG_FILTER_CHILD_TEST, "--exact", "--ignored", "--nocapture"])
        .env(LOG_FILTER_CHILD_ENV, "1")
        .env_remove("RUST_LOG")
        .output()
        .expect("run the log-filter child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "the log-filter child test must pass; stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        stdout.contains("MARK_lofty_error_bridged"),
        "a lofty ERROR sent through the `log` bridge must reach the production log; \
             stdout:\n{stdout}",
    );
    assert!(
        !stdout.contains("MARK_lofty_warn_bridged"),
        "a lofty WARN sent through the `log` bridge must not reach the production log; \
             stdout:\n{stdout}",
    );
    assert!(
        stdout.contains("MARK_other_crate_warn_bridged"),
        "another crate's WARN sent through the `log` bridge must reach the production \
             log; stdout:\n{stdout}",
    );
}

#[test]
fn production_log_filter_shows_file_delete_records_but_no_other_api_info() {
    let output = Command::new(std::env::current_exe().expect("test binary path"))
        .args([LOG_FILTER_CHILD_TEST, "--exact", "--ignored", "--nocapture"])
        .env(LOG_FILTER_CHILD_ENV, "1")
        .env_remove("RUST_LOG")
        .output()
        .expect("run the log-filter child test");
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert_eq!(
        (true, true, false),
        (
            output.status.success(),
            stdout.contains("MARK_file_delete_info"),
            stdout.contains("MARK_cider_api_info"),
        ),
        "an INFO line from cider_api::file_delete must reach the production log and \
             one from elsewhere in cider_api must not; stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore = "runs only as the child process of the production_log_filter_* tests"]
fn production_log_filter_child() {
    if std::env::var_os(LOG_FILTER_CHILD_ENV).is_some() {
        assert!(
            cider_tracing::init(SERVICE_NAME, cider_tracing::CIDERD_FILTER_DIRECTIVES),
            "the child process installs its first and only subscriber",
        );
        log::warn!(target: "lofty::id3::v2::read", "MARK_lofty_warn_bridged");
        log::error!(target: "lofty::id3::v2::read", "MARK_lofty_error_bridged");
        log::warn!(target: "rustls::common_state", "MARK_other_crate_warn_bridged");
        tracing::info!(target: "cider_api::file_delete", "MARK_file_delete_info");
        tracing::info!(target: "cider_api::router", "MARK_cider_api_info");
    }
}

#[test]
fn missing_config_falls_back_to_defaults() {
    let cli = parse_cli(&["--config", "/nonexistent/path/cfg.toml"]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!("127.0.0.1", cfg.server.host);
    assert_eq!(8080, cfg.server.port);
}

#[test]
fn cli_host_and_port_override_config_file() {
    let mut file = NamedTempFile::new().expect("temp");
    writeln!(
        file,
        "host = \"10.0.0.1\"\nport = 1111\n\n[storage]\npath = \"/tmp/db.sqlite\"",
    )
    .expect("write");
    let path = file.path().to_str().expect("utf8 path").to_owned();
    let cli = parse_cli(&["--config", &path, "--host", "0.0.0.0", "--port", "9090"]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!("0.0.0.0", cfg.server.host);
    assert_eq!(9090, cfg.server.port);
    assert_eq!(PathBuf::from("/tmp/db.sqlite"), cfg.storage.path);
}

#[test]
fn apikey_create_refuses_a_read_only_flag() {
    let refused = Cli::try_parse_from([
        SERVICE_NAME,
        "apikey",
        "create",
        "--name",
        "ci",
        "--read-only",
    ])
    .map(|_cli| ())
    .map_err(|error| error.kind());

    assert_eq!(
        Err(ErrorKind::UnknownArgument),
        refused,
        "`apikey create` takes no `--read-only`: every key it mints is an admin key",
    );
}

#[test]
fn malformed_config_returns_error() {
    let mut file = NamedTempFile::new().expect("temp");
    writeln!(file, "this is not [valid toml = oops").expect("write");
    let path = file.path().to_str().expect("utf8 path").to_owned();
    let cli = parse_cli(&["--config", &path]);
    let result = cli.load_config();
    assert!(result.is_err(), "malformed config must be a hard error");
}

#[test]
fn data_dir_sets_storage_path_and_anchors_secrets() {
    let cli = parse_cli(&[
        "--config",
        "/nonexistent/path/cfg.toml",
        "--data-dir",
        "/var/lib/cider",
    ]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!(PathBuf::from("/var/lib/cider/cider.db"), cfg.storage.path);
    // instance_key, the api-key pepper, and the artwork cache all anchor to
    // storage.path.parent(); with --data-dir that parent is the flag value,
    // so the DB and both secret files colocate under it.
    assert_eq!(
        Some(std::path::Path::new("/var/lib/cider")),
        cfg.storage.path.parent(),
    );
}

#[test]
fn data_dir_configures_storage_with_no_config_file() {
    let cli = parse_cli(&[
        "--config",
        "/nonexistent/path/cfg.toml",
        "--data-dir",
        "/srv/cider-data",
    ]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!(PathBuf::from("/srv/cider-data/cider.db"), cfg.storage.path);
}

#[test]
fn data_dir_flag_overrides_toml_storage_path() {
    let mut file = NamedTempFile::new().expect("temp");
    writeln!(file, "[storage]\npath = \"/tmp/toml-configured.db\"").expect("write");
    let path = file.path().to_str().expect("utf8 path").to_owned();
    let cli = parse_cli(&["--config", &path, "--data-dir", "/var/lib/cider"]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!(
        PathBuf::from("/var/lib/cider/cider.db"),
        cfg.storage.path,
        "the flag wins over an explicit TOML [storage] path (flag > TOML > default)",
    );
}

#[test]
fn no_data_dir_flag_preserves_toml_storage_path() {
    let mut file = NamedTempFile::new().expect("temp");
    writeln!(file, "[storage]\npath = \"/tmp/toml-configured.db\"").expect("write");
    let path = file.path().to_str().expect("utf8 path").to_owned();
    let cli = parse_cli(&["--config", &path]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!(PathBuf::from("/tmp/toml-configured.db"), cfg.storage.path);
}

#[test]
fn relative_data_dir_is_preserved_as_given() {
    let cli = parse_cli(&[
        "--config",
        "/nonexistent/path/cfg.toml",
        "--data-dir",
        "data",
    ]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!(PathBuf::from("data/cider.db"), cfg.storage.path);
    assert_eq!(
        Some(std::path::Path::new("data")),
        cfg.storage.path.parent(),
    );
}

#[test]
fn cli_trusted_proxies_replace_the_config_file_list() {
    let mut file = NamedTempFile::new().expect("temp");
    writeln!(
        file,
        "trusted_proxies = [\"10.0.0.0/8\"]\n\n[storage]\npath = \"/tmp/db.sqlite\"",
    )
    .expect("write");
    let path = file.path().to_str().expect("utf8 path").to_owned();
    let cli = parse_cli(&[
        "--config",
        &path,
        "--trusted-proxy",
        "192.168.0.0/16",
        "--trusted-proxy",
        "172.16.0.0/12",
    ]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!(
        vec!["192.168.0.0/16".to_owned(), "172.16.0.0/12".to_owned()],
        cfg.server.trusted_proxies,
        "a non-empty CLI list replaces the TOML list wholesale",
    );
}

#[test]
fn no_cli_trusted_proxy_flags_preserve_the_config_file_list() {
    let mut file = NamedTempFile::new().expect("temp");
    writeln!(
        file,
        "trusted_proxies = [\"10.0.0.0/8\"]\n\n[storage]\npath = \"/tmp/db.sqlite\"",
    )
    .expect("write");
    let path = file.path().to_str().expect("utf8 path").to_owned();
    let cli = parse_cli(&["--config", &path]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!(
        vec!["10.0.0.0/8".to_owned()],
        cfg.server.trusted_proxies,
        "an empty CLI list leaves the TOML list untouched",
    );
}

#[test]
fn an_invalid_cli_trusted_proxy_is_a_hard_error() {
    let cli = parse_cli(&[
        "--config",
        "/nonexistent/path/cfg.toml",
        "--trusted-proxy",
        "not-a-cidr",
    ]);
    let result = cli.load_config();
    assert!(
        result.is_err(),
        "an unparseable trusted-proxy value must be a visible startup error, not a silent skip",
    );
}

#[test]
fn cli_cookie_secure_overrides_the_default() {
    let cli = parse_cli(&[
        "--config",
        "/nonexistent/path/cfg.toml",
        "--cookie-secure",
        "always",
    ]);
    let (cfg, _trust) = cli.load_config().expect("load");
    assert_eq!(CookieSecureMode::Always, cfg.server.cookie_secure);
}

fn config_with_host(host: &str) -> CiderdConfig {
    let mut cfg = CiderdConfig::default();
    cfg.server.host = host.to_owned();
    cfg
}

#[test]
fn cookie_exposure_flags_loopback_bind_as_reverse_proxy_footgun() {
    let cfg = config_with_host("127.0.0.1");
    assert_eq!(
        Some(CookieExposure::Loopback),
        classify_cookie_exposure(&cfg, &TrustConfig::default()),
        "auto + no trusted proxies on a loopback bind still warns (colocated proxy case)",
    );
}

#[test]
fn cookie_exposure_flags_non_loopback_bind() {
    let cfg = config_with_host("0.0.0.0");
    assert_eq!(
        Some(CookieExposure::NonLoopback),
        classify_cookie_exposure(&cfg, &TrustConfig::default()),
        "auto + no trusted proxies on a routable bind warns with the direct-exposure wording",
    );
}

#[test]
fn cookie_exposure_silent_when_scheme_is_pinned() {
    let cfg = config_with_host("0.0.0.0");
    let trust = TrustConfig::new(Vec::new(), CookieSecureMode::Always).expect("valid trust");
    assert_eq!(
        None,
        classify_cookie_exposure(&cfg, &trust),
        "a pinned cookie_secure leaves the Secure decision explicit — nothing to warn about",
    );
}

#[tokio::test(start_paused = true)]
async fn the_shutdown_waits_for_a_boot_pass_that_still_runs() {
    let ended = Arc::new(AtomicBool::new(false));
    let pass = tokio::spawn({
        let ended = Arc::clone(&ended);
        async move {
            tokio::time::sleep(BOUND / 2).await;
            ended.store(true, Ordering::Release);
        }
    });

    finish_boot_pass(pass, "a pass", Instant::now() + BOUND).await;

    assert!(
        ended.load(Ordering::Acquire),
        "the pass ran to its end before the shutdown went on",
    );
}

#[tokio::test(start_paused = true)]
async fn the_shutdown_leaves_a_boot_pass_at_the_deadline() {
    let pass = tokio::spawn(std::future::pending());
    let running = pass.abort_handle();

    finish_boot_pass(pass, "a pass", Instant::now() + BOUND).await;

    assert!(
        !running.is_finished(),
        "the shutdown went on while the pass still ran",
    );
}
