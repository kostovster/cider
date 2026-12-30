//! Workspace automation driver — invoked via `cargo xtask <command>`.
//!
//! Commands dispatch into thin wrappers around `cargo test` or shell out
//! to `scripts/*.sh` helpers.

use std::env;
use std::io;
use std::path::Path;
use std::process::{Command, ExitCode};

const CMD_HELP: &str = "help";
const CMD_HELP_LONG: &str = "--help";
const CMD_HELP_SHORT: &str = "-h";
const CMD_TEST_UNIT: &str = "test:unit";
const CMD_TEST_INTEGRATION: &str = "test:integration";
// The contract stage: an alias of `openapi:check` (the spec +
// TS-codegen freshness check).
const CMD_TEST_CONTRACT: &str = "test:contract";
const CMD_TEST_E2E: &str = "test:e2e";
const CMD_TEST_MIGRATION: &str = "test:migration";
// Every `#[ignore]`d `cider-import` lib test — the ones a parallel run cannot measure honestly.
const CMD_TEST_SERIAL: &str = "test:serial";
// The tests that run the real `ffprobe` and `ffmpeg`.
const CMD_TEST_MEDIA: &str = "test:media";
const CMD_TEST_ALL: &str = "test:all";
const CMD_OPENAPI_GEN: &str = "openapi:gen";
const CMD_OPENAPI_CHECK: &str = "openapi:check";
const CMD_LINT_GREP: &str = "lint:grep";
const CMD_DEPS_CHECK: &str = "deps:check";
const CMD_DENY: &str = "deny";
const CMD_COV_PARSER: &str = "cov:parser";

const CARGO: &str = "cargo";
const BASH: &str = "bash";
const PNPM: &str = "pnpm";

// `--test-threads=1` is load-bearing, not tidiness. libtest parallelises within a binary, and every test here is broken by a neighbour rather than by the code it covers.
const SERIAL_ARGS: &[&str] = &[
    "test",
    "-p",
    "cider-import",
    "--lib",
    "--all-features",
    "--",
    "--ignored",
    "--test-threads=1",
    // A test that skips itself passes; only its output says so.
    "--nocapture",
];

// ciderd's serialized `#[ignore]`d tests. Run as a second serial pass so its `#[ignore]` is invoked rather than silently dead.
const SERIAL_ARGS_CIDERD: &[&str] = &[
    "test",
    "-p",
    "ciderd",
    "--bins",
    "--",
    "--ignored",
    "--test-threads=1",
    "--nocapture",
];

const CHECK_ALLOW_ATTRS_SCRIPT: &str = "scripts/check-allow-attrs.sh";
const CHECK_BLOCKING_DISCIPLINE_SCRIPT: &str = "scripts/check-blocking-discipline.sh";
const CHECK_GUARDS_TEST_SCRIPT: &str = "scripts/check-guards.test.sh";

// The guards' own test first: a guard that sees nothing passes on everything.
// Each guard reports every violation it finds before exiting, so one run surfaces the full picture.
const LINT_GREP_SCRIPTS: &[&str] = &[
    CHECK_GUARDS_TEST_SCRIPT,
    CHECK_ALLOW_ATTRS_SCRIPT,
    CHECK_BLOCKING_DISCIPLINE_SCRIPT,
];

fn main() -> ExitCode {
    let cmd = env::args().nth(1);
    let cmd = cmd.as_deref().unwrap_or(CMD_HELP);

    let outcome = match cmd {
        CMD_HELP | CMD_HELP_LONG | CMD_HELP_SHORT => {
            print_help();
            Ok(())
        }
        CMD_TEST_UNIT => run(&["test", "--workspace", "--lib"]),
        CMD_TEST_INTEGRATION => run(&["test", "--workspace", "--tests"]),
        CMD_TEST_CONTRACT | CMD_OPENAPI_CHECK => openapi_check(),
        CMD_TEST_E2E => run_e2e(),
        CMD_TEST_MIGRATION => run(&[
            "test",
            "-p",
            "cider-storage",
            "--lib",
            "--",
            "migrate::test",
        ]),
        CMD_TEST_SERIAL => run_serial(),
        CMD_TEST_MEDIA => run(&[
            "test",
            "-p",
            "cider-import",
            "--test",
            "media_tools",
            "--",
            "--ignored",
            "--nocapture",
        ]),
        CMD_TEST_ALL => run_all(),
        CMD_OPENAPI_GEN => openapi_gen(),
        CMD_LINT_GREP => run_scripts(LINT_GREP_SCRIPTS),
        CMD_DEPS_CHECK => check_deps(),
        CMD_DENY => run_deny(),
        CMD_COV_PARSER => run_parser_coverage(),
        other => Err(format!("unknown xtask command: {other}")),
    };

    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("xtask: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    println!("cargo xtask <command>");
    println!();
    println!("Test commands:");
    println!("  {CMD_TEST_UNIT:<18} Run unit tests across the workspace");
    println!("  {CMD_TEST_INTEGRATION:<18} Run integration tests across the workspace");
    println!("  {CMD_TEST_CONTRACT:<18} OpenAPI contract snapshot");
    println!("  {CMD_TEST_E2E:<18} Spawn ciderd against a tmpfs SQLite and exercise flows");
    println!("  {CMD_TEST_MIGRATION:<18} sqlx forward + round-trip against a fresh SQLite");
    println!(
        "  {CMD_TEST_SERIAL:<18} Serialized subscriber-capture + starvation tests: cider-import then ciderd"
    );
    println!(
        "  {CMD_TEST_MEDIA:<18} The media tests over the real ffprobe and ffmpeg; not part of {CMD_TEST_ALL}, which needs neither"
    );
    println!("  {CMD_TEST_ALL:<18} Run all stages in order, fail-fast");
    println!();
    println!("OpenAPI commands:");
    println!("  {CMD_OPENAPI_GEN:<18} Write web/src/types/api.gen.ts from the live spec");
    println!("  {CMD_OPENAPI_CHECK:<18} Verify api.gen.ts is fresh against the live spec");
    println!();
    println!("Lint commands:");
    println!(
        "  {CMD_LINT_GREP:<18} Grep guards: unjustified #[allow(...)] attrs; cider-import's blocking-pool discipline"
    );
    println!("  {CMD_DEPS_CHECK:<18} Enforce the crate dependency-direction rules (DEP_RULES)");
    println!();
    println!("Supply-chain commands:");
    println!("  {CMD_DENY:<18} cargo deny check (advisories + licenses + bans + sources)");
    println!();
    println!("Coverage commands:");
    println!("  {CMD_COV_PARSER:<18} cargo-llvm-cov on cider-parser; fail if <95% line coverage");
}

fn checked_status<F>(command: &mut Command, spawn_err: F, failed: &str) -> Result<(), String>
where
    F: FnOnce(io::Error) -> String,
{
    command.status().map_err(spawn_err).and_then(|status| {
        if status.success() {
            Ok(())
        } else {
            Err(format!("{failed} ({status})"))
        }
    })
}

fn run(args: &[&str]) -> Result<(), String> {
    eprintln!("xtask: {CARGO} {}", args.join(" "));
    checked_status(
        Command::new(CARGO).args(args),
        |e| format!("failed to spawn {CARGO}: {e}"),
        &format!("{CARGO} {} failed", args.join(" ")),
    )
}

fn run_scripts(paths: &[&str]) -> Result<(), String> {
    paths.iter().try_for_each(|path| run_script(path))
}

fn run_script(path: &str) -> Result<(), String> {
    eprintln!("xtask: {BASH} {path}");
    checked_status(
        Command::new(BASH).arg(path),
        |e| format!("failed to spawn {BASH} {path}: {e}"),
        &format!("{BASH} {path} failed"),
    )
}

// The workspace crates each crate may depend on; `None` = unrestricted (composition root or dev-dep-only crates).
const DEP_RULES: &[(&str, Option<&[&str]>)] = &[
    ("cider-core", Some(&[])),
    ("cider-common", Some(&["cider-core"])),
    ("cider-http", Some(&["cider-core", "cider-common"])),
    ("cider-parser", Some(&["cider-core"])),
    ("cider-storage", Some(&["cider-core", "cider-common"])),
    (
        "cider-events",
        Some(&["cider-core", "cider-common", "cider-http"]),
    ),
    (
        "cider-indexers",
        Some(&["cider-core", "cider-common", "cider-http"]),
    ),
    (
        "cider-download",
        Some(&["cider-core", "cider-common", "cider-http"]),
    ),
    (
        "cider-metadata",
        Some(&["cider-core", "cider-common", "cider-http"]),
    ),
    (
        "cider-mediaserver",
        Some(&["cider-core", "cider-common", "cider-http"]),
    ),
    (
        "cider-models",
        Some(&["cider-core", "cider-common", "cider-http"]),
    ),
    (
        "cider-search",
        Some(&[
            "cider-core",
            "cider-common",
            "cider-parser",
            "cider-http",
            "cider-storage",
            "cider-events",
            "cider-indexers",
            "cider-download",
            "cider-metadata",
        ]),
    ),
    (
        "cider-import",
        Some(&[
            "cider-core",
            "cider-common",
            "cider-parser",
            "cider-http",
            "cider-storage",
            "cider-events",
            "cider-indexers",
            "cider-download",
            "cider-metadata",
            "cider-mediaserver",
            "cider-models",
        ]),
    ),
    (
        "cider-requests",
        Some(&[
            "cider-core",
            "cider-common",
            "cider-parser",
            "cider-http",
            "cider-storage",
            "cider-events",
            "cider-indexers",
            "cider-download",
            "cider-metadata",
        ]),
    ),
    (
        "cider-api",
        Some(&[
            "cider-core",
            "cider-common",
            "cider-http",
            "cider-storage",
            "cider-events",
            "cider-search",
            "cider-import",
            "cider-requests",
        ]),
    ),
    ("ciderd", None),
    ("cider-test-support", None),
    ("xtask", None),
];

const CIDERD_MANIFEST: &str = "apps/ciderd/Cargo.toml";
const XTASK_MANIFEST: &str = "xtask/Cargo.toml";
const CRATES_DIR: &str = "crates";
const DEPENDENCIES_KEY: &str = "dependencies";
const TEST_SUPPORT_CRATE: &str = "cider-test-support";

const WORKSPACE_MANIFEST: &str = "Cargo.toml";
const WORKSPACE_KEY: &str = "workspace";
const MEMBERS_KEY: &str = "members";

fn workspace_members() -> Result<Vec<String>, String> {
    let content = std::fs::read_to_string(WORKSPACE_MANIFEST)
        .map_err(|e| format!("failed to read {WORKSPACE_MANIFEST}: {e}"))?;
    let parsed: toml::Value = toml::from_str(&content)
        .map_err(|e| format!("failed to parse {WORKSPACE_MANIFEST}: {e}"))?;
    let members = parsed
        .get(WORKSPACE_KEY)
        .and_then(|w| w.get(MEMBERS_KEY))
        .and_then(toml::Value::as_array)
        .ok_or_else(|| format!("{WORKSPACE_MANIFEST}: missing [workspace].members array"))?;
    members
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .and_then(|path| path.rsplit('/').next())
                .map(str::to_owned)
                .ok_or_else(|| format!("{WORKSPACE_MANIFEST}: non-string member entry {entry:?}"))
        })
        .collect()
}

// A member with no rule silently escapes the layering check; a rule with no member is stale.
fn member_coverage_violations(declared: &[String], rule_names: &[&str]) -> Vec<String> {
    let mut violations = Vec::new();
    for member in declared {
        if !rule_names.contains(&member.as_str()) {
            violations.push(format!(
                "{member}: workspace member has no DEP_RULES entry (add it so its dependencies are checked)"
            ));
        }
    }
    for rule in rule_names {
        if !declared.iter().any(|m| m == rule) {
            violations.push(format!(
                "{rule}: DEP_RULES entry has no matching workspace member (stale rule)"
            ));
        }
    }
    violations
}

fn manifest_path(name: &str) -> String {
    match name {
        "ciderd" => CIDERD_MANIFEST.to_string(),
        "xtask" => XTASK_MANIFEST.to_string(),
        other => format!("{CRATES_DIR}/{other}/Cargo.toml"),
    }
}

fn workspace_dep_names(manifest: &toml::Value, members: &[&str]) -> Vec<String> {
    let Some(deps) = manifest.get(DEPENDENCIES_KEY).and_then(|d| d.as_table()) else {
        return Vec::new();
    };
    deps.keys()
        .filter(|k| members.contains(&k.as_str()))
        .cloned()
        .collect()
}

fn check_deps() -> Result<(), String> {
    let members: Vec<&str> = DEP_RULES.iter().map(|(n, _)| *n).collect();
    let mut violations: Vec<String> = Vec::new();

    let declared = workspace_members()?;
    violations.extend(member_coverage_violations(&declared, &members));

    for (name, allowed_opt) in DEP_RULES {
        let path = manifest_path(name);
        let content =
            std::fs::read_to_string(&path).map_err(|e| format!("failed to read {path}: {e}"))?;
        let parsed: toml::Value =
            toml::from_str(&content).map_err(|e| format!("failed to parse {path}: {e}"))?;

        let deps = workspace_dep_names(&parsed, &members);

        for dep in &deps {
            if dep == TEST_SUPPORT_CRATE {
                violations.push(format!(
                    "{name}: {TEST_SUPPORT_CRATE} is dev-dep only (move to [dev-dependencies])"
                ));
            }
        }

        if let Some(allowed) = allowed_opt {
            for dep in &deps {
                if dep == TEST_SUPPORT_CRATE {
                    continue;
                }
                if !allowed.contains(&dep.as_str()) {
                    let allowed_str = if allowed.is_empty() {
                        "none (this crate must have zero workspace deps)".to_string()
                    } else {
                        allowed.join(", ")
                    };
                    violations.push(format!(
                        "{name}: depends on {dep} (forbidden — allowed: [{allowed_str}])"
                    ));
                }
            }
        }
    }

    if violations.is_empty() {
        eprintln!("xtask deps:check: clean ({} crates)", DEP_RULES.len());
        Ok(())
    } else {
        Err(format!(
            "dep-direction violations (DEP_RULES):\n  {}",
            violations.join("\n  ")
        ))
    }
}

const OPENAPI_SNAPSHOT_PATH: &str = "docs/openapi.snapshot.json";
const OPENAPI_TS_PATH: &str = "web/src/types/api.gen.ts";
const WEB_DIR: &str = "web";
const OPENAPI_TMP_PREFIX: &str = "cider-openapi-check";
const OPENAPI_TS_BASENAME: &str = "api.gen.ts";
const ERR_TEMP_PATH_NOT_UTF8: &str = "temp path not utf-8";

fn openapi_gen() -> Result<(), String> {
    let spec_json = capture_openapi_spec()?;
    eprintln!("xtask: writing {OPENAPI_SNAPSHOT_PATH}");
    std::fs::write(OPENAPI_SNAPSHOT_PATH, &spec_json)
        .map_err(|e| format!("write {OPENAPI_SNAPSHOT_PATH}: {e}"))?;
    eprintln!("xtask: {PNPM} openapi:gen (writes {OPENAPI_TS_PATH})");
    checked_status(
        Command::new(PNPM)
            .args(["run", "openapi:gen"])
            .current_dir(WEB_DIR),
        |e| format!("failed to spawn {PNPM} (install pnpm 10+): {e}"),
        &format!("{PNPM} openapi:gen failed"),
    )
}

fn openapi_check() -> Result<(), String> {
    let live_spec = capture_openapi_spec()?;
    let committed_spec = std::fs::read_to_string(OPENAPI_SNAPSHOT_PATH)
        .map_err(|e| format!("read {OPENAPI_SNAPSHOT_PATH}: {e}"))?;
    if live_spec.trim_end() != committed_spec.trim_end() {
        return Err(format!(
            "{OPENAPI_SNAPSHOT_PATH} is stale — run `cargo xtask openapi:gen` and commit the result"
        ));
    }

    let tempdir = std::env::temp_dir().join(OPENAPI_TMP_PREFIX);
    std::fs::create_dir_all(&tempdir).map_err(|e| format!("mkdir {}: {e}", tempdir.display()))?;
    let temp_ts = tempdir.join(OPENAPI_TS_BASENAME);
    checked_status(
        Command::new(PNPM)
            .args([
                "exec",
                "openapi-typescript",
                &format!("../{OPENAPI_SNAPSHOT_PATH}"),
                "-o",
                temp_ts.to_str().ok_or(ERR_TEMP_PATH_NOT_UTF8)?,
            ])
            .current_dir(WEB_DIR),
        |e| format!("failed to spawn {PNPM}: {e}"),
        &format!("{PNPM} exec openapi-typescript failed"),
    )?;
    let committed_ts = std::fs::read_to_string(OPENAPI_TS_PATH)
        .map_err(|e| format!("read {OPENAPI_TS_PATH}: {e}"))?;
    let fresh_ts = std::fs::read_to_string(&temp_ts)
        .map_err(|e| format!("read {}: {e}", temp_ts.display()))?;
    if committed_ts.trim_end() != fresh_ts.trim_end() {
        return Err(format!(
            "{OPENAPI_TS_PATH} is stale — run `cargo xtask openapi:gen` and commit the result"
        ));
    }
    eprintln!("xtask openapi:check: clean");
    Ok(())
}

fn capture_openapi_spec() -> Result<String, String> {
    let out = Command::new("cargo")
        .args([
            "run",
            "--quiet",
            "--example",
            "openapi_dump",
            "-p",
            "cider-api",
        ])
        .output()
        .map_err(|e| format!("failed to spawn cargo: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "openapi_dump example failed ({}): {stderr}",
            out.status
        ));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("openapi_dump stdout not utf-8: {e}"))
}

fn run_parser_coverage() -> Result<(), String> {
    const MIN_LINES_PCT: &str = "95";
    eprintln!(
        "xtask: cargo llvm-cov --package cider-parser --summary-only --fail-under-lines {MIN_LINES_PCT}"
    );
    checked_status(
        Command::new("cargo").args([
            "llvm-cov",
            "--package",
            "cider-parser",
            "--summary-only",
            "--fail-under-lines",
            MIN_LINES_PCT,
        ]),
        |e| {
            format!(
                "failed to spawn cargo llvm-cov: {e} (install with `cargo install cargo-llvm-cov --locked`)"
            )
        },
        "cider-parser coverage gate failed",
    )
}

fn run_deny() -> Result<(), String> {
    eprintln!("xtask: cargo deny check");
    checked_status(
        Command::new("cargo").args(["deny", "check"]),
        |e| {
            format!(
                "failed to spawn cargo deny: {e} (install with `cargo install cargo-deny --locked`)"
            )
        },
        "cargo deny check failed",
    )
}

fn run_all() -> Result<(), String> {
    run(&["test", "--workspace", "--lib"])?;
    run(&["test", "--workspace", "--tests"])?;
    openapi_check()?;
    run_e2e()?;
    run(&[
        "test",
        "-p",
        "cider-storage",
        "--lib",
        "--",
        "migrate::test",
    ])?;
    run_serial()
}

const CIDERD_TESTS_DIR: &str = "apps/ciderd/tests";
const E2E_PREFIX: &str = "e2e_";
const RUST_EXTENSION: &str = ".rs";

fn run_e2e() -> Result<(), String> {
    let tests = e2e_tests(Path::new(CIDERD_TESTS_DIR))?;
    let mut args = vec!["test", "-p", "ciderd"];
    for test in &tests {
        args.extend(["--test", test.as_str()]);
    }
    run(&args)
}

fn e2e_tests(dir: &Path) -> Result<Vec<String>, String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to read {}: {e}", dir.display()))?;
        let is_file = entry
            .file_type()
            .map_err(|e| format!("failed to read {}: {e}", entry.path().display()))?
            .is_file();
        if is_file {
            files.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    let targets = e2e_targets(files);
    if targets.is_empty() {
        Err(format!(
            "{}: no {E2E_PREFIX}*{RUST_EXTENSION} test file",
            dir.display()
        ))
    } else {
        Ok(targets)
    }
}

fn e2e_targets<I>(files: I) -> Vec<String>
where
    I: IntoIterator<Item = String>,
{
    let mut targets: Vec<String> = files
        .into_iter()
        .filter(|name| name.starts_with(E2E_PREFIX))
        .filter_map(|name| name.strip_suffix(RUST_EXTENSION).map(str::to_owned))
        .collect();
    targets.sort_unstable();
    targets
}

// Both crates install thread-local subscribers against globally-cached callsites, so they must run alone (`--test-threads=1`), never beside the parallel suite.
fn run_serial() -> Result<(), String> {
    run(SERIAL_ARGS)?;
    run(SERIAL_ARGS_CIDERD)
}

#[cfg(test)]
mod test {
    use std::path::Path;

    use super::{DEP_RULES, e2e_targets, e2e_tests, member_coverage_violations, run_script};

    fn rule_names() -> Vec<&'static str> {
        DEP_RULES.iter().map(|(n, _)| *n).collect()
    }

    #[test]
    fn the_e2e_targets_are_every_e2e_rust_file_sorted() {
        let files = [
            "e2e_tv_import.rs",
            "common.rs",
            "e2e_movie_import.rs",
            "e2e_notes.md",
            "e2e_smoke.rs",
        ];
        assert_eq!(
            vec!["e2e_movie_import", "e2e_smoke", "e2e_tv_import"],
            e2e_targets(files.map(str::to_owned)),
        );
    }

    #[test]
    fn the_e2e_stage_finds_every_ciderd_e2e_test_file() {
        let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("../apps/ciderd/tests");
        let mut expected: Vec<String> = std::fs::read_dir(&tests)
            .expect("read ciderd's tests dir")
            .map(|entry| entry.expect("read a dir entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .filter_map(|path| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .filter(|stem| stem.starts_with("e2e_"))
            .collect();
        expected.sort_unstable();
        assert!(
            expected.contains(&"e2e_usenet_import".to_owned()),
            "the tests dir holds the Usenet e2e file: {expected:?}",
        );
        assert_eq!(Ok(expected), e2e_tests(&tests));
    }

    #[test]
    fn a_missing_tests_dir_is_an_error() {
        assert!(
            e2e_tests(Path::new("/nonexistent/cider/apps/ciderd/tests")).is_err(),
            "a missing tests dir fails the stage rather than running nothing",
        );
    }

    #[test]
    fn a_tests_dir_without_e2e_files_is_an_error() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        assert_eq!(
            Err(format!("{}: no e2e_*.rs test file", dir.display())),
            e2e_tests(&dir),
        );
    }

    #[test]
    fn a_failing_script_names_itself_and_its_status() {
        let path = "/nonexistent/cider/xtask-script.sh";
        assert_eq!(
            Err(format!("bash {path} failed (exit status: 127)")),
            run_script(path),
        );
    }

    #[test]
    fn fully_covered_member_set_has_no_violations() {
        let declared: Vec<String> = rule_names().iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(
            Vec::<String>::new(),
            member_coverage_violations(&declared, &rule_names()),
        );
    }

    #[test]
    fn member_without_rule_is_flagged() {
        let mut declared: Vec<String> = rule_names().iter().map(|s| (*s).to_owned()).collect();
        declared.push("cider-newcomer".to_owned());
        let violations = member_coverage_violations(&declared, &rule_names());
        assert_eq!(1, violations.len());
        assert!(violations[0].starts_with("cider-newcomer: workspace member has no DEP_RULES"));
    }

    #[test]
    fn stale_rule_without_member_is_flagged() {
        let names = rule_names();
        let declared: Vec<String> = names
            .iter()
            .filter(|n| **n != "cider-core")
            .map(|s| (*s).to_owned())
            .collect();
        let violations = member_coverage_violations(&declared, &names);
        assert_eq!(1, violations.len());
        assert!(violations[0].starts_with("cider-core: DEP_RULES entry has no matching"));
    }
}
