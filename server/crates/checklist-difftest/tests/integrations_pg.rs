//! Service-gate runner for the 6 external-integration PostgreSQL 19 test suites (CL-1017).

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

const INTEGRATION_SUITES: &[(&str, &str)] = &[
    ("checklist-store-integrations", "integration_store"),
    ("checklist-integration-intake", "external_items"),
    ("checklist-integration-intake", "intake"),
    ("checklist-integration-activity", "activity_suite"),
    ("checklist-integration-writeback", "writeback_suite"),
    ("checklist-integration-runner", "check_runner"),
    ("checklist-api-integrations", "setup_routes_and_mcp"),
];

const DEV_FEATURES_ARGS: [&str; 4] = [
    "-p",
    "checklist-dev-features",
    "--features",
    "checklist-dev-features/difftest-fixture",
];

#[test]
fn external_integrations_on_postgresql_19() {
    let Some(url) = env::var_os("CHECKLIST_TEST_DATABASE_URL") else {
        let _ = writeln!(
            io::stderr(),
            "integrations_pg skipped: CHECKLIST_TEST_DATABASE_URL unset"
        );
        return;
    };
    if let Some(manifest) = env::var_os("CHECKLIST_INTEGRATIONS_PG_BINS") {
        run_prebuilt_suites(Path::new(&manifest), &url);
    } else {
        run_cargo_suites(&url);
    }
}

fn run_prebuilt_suites(manifest: &Path, url: &OsStr) {
    let list = fs::read_to_string(manifest).unwrap_or_else(|e| {
        panic!(
            "read prebuilt integration manifest {}: {e}",
            manifest.display()
        )
    });
    let binaries: Vec<PathBuf> = list
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    assert_eq!(
        binaries.len(),
        INTEGRATION_SUITES.len(),
        "expected {} prebuilt integration PG binaries, got {}",
        INTEGRATION_SUITES.len(),
        binaries.len()
    );
    for binary in binaries {
        let status = Command::new(&binary)
            .env("CHECKLIST_STORE_TEST_DATABASE_URL", url)
            .args(["--test-threads=4", "--nocapture"])
            .status()
            .unwrap_or_else(|e| panic!("start {}: {e}", binary.display()));
        assert!(
            status.success(),
            "integration PG suite {} failed",
            binary.display()
        );
    }
}

fn run_cargo_suites(url: &OsStr) {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for &(package, target) in INTEGRATION_SUITES {
        let status = integration_cargo_command(&workspace, package, target)
            .env("CHECKLIST_STORE_TEST_DATABASE_URL", url)
            .status()
            .unwrap_or_else(|e| panic!("start {package}::{target}: {e}"));
        assert!(
            status.success(),
            "integration PG suite {package}::{target} failed"
        );
    }
}

fn integration_cargo_command(workspace: &Path, package: &str, target: &str) -> Command {
    let mut command = checklist_quality_compiler::cargo_command(env!("CARGO"));
    command
        .current_dir(workspace)
        .args(["test", "--locked", "-p", package, "--test", target])
        .args(DEV_FEATURES_ARGS)
        .args(["--", "--test-threads=4", "--nocapture"]);
    command
}

#[test]
fn integration_cargo_command_strips_package_and_manifest_env() {
    let cmd = integration_cargo_command(
        Path::new("."),
        "checklist-store-integrations",
        "integration_store",
    );
    assert!(
        cmd.get_envs()
            .all(|(k, v)| v.is_none() || !checklist_quality_compiler::is_package_cargo_env(k))
    );
    let args: Vec<_> = cmd.get_args().collect();
    assert!(args.windows(4).any(|w| w == DEV_FEATURES_ARGS));
}
