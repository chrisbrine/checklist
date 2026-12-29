use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    path::Path,
    process::Command,
};

pub(super) fn verify() {
    let Some(url) = env::var_os("CHECKLIST_TEST_DATABASE_URL") else {
        let _ = writeln!(
            io::stderr(),
            "store_admission skipped: CHECKLIST_TEST_DATABASE_URL unset"
        );
        return;
    };
    let case = env::var_os("CHECKLIST_STORE_ADMISSION_CASE");
    let mut command = match env::var_os("CHECKLIST_STORE_ADMISSION_BIN") {
        Some(binary) => prebuilt_command(binary, case.as_ref()),
        None => cargo_command(case.as_ref()),
    };
    let status = command
        .env("CHECKLIST_STORE_TEST_DATABASE_URL", url)
        .status()
        .expect("start store integration tests");
    assert!(status.success(), "PostgreSQL store admission gate failed");
}

fn prebuilt_command(binary: OsString, case: Option<&OsString>) -> Command {
    let mut command = Command::new(binary);
    if let Some(case) = case {
        command
            .args(["--include-ignored", "--nocapture", "--exact"])
            .arg(case);
    } else {
        command.args(["base::tests::", "--include-ignored", "--nocapture"]);
    }
    command
}

const DEV_FEATURES_ARGS: [&str; 4] = [
    "-p",
    "checklist-dev-features",
    "--features",
    "checklist-dev-features/difftest-fixture",
];

fn cargo_command(case: Option<&OsString>) -> Command {
    // Run the PostgreSQL tests with the runtime package that owns them.
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut command = checklist_quality_compiler::cargo_command(env!("CARGO"));
    command
        .current_dir(workspace)
        .args(["test", "--locked", "-p", "checklist-store-runtime"])
        .args(DEV_FEATURES_ARGS)
        .arg("--lib");
    if let Some(case) = case {
        command
            .args(["--", "--include-ignored", "--nocapture", "--exact"])
            .arg(case);
    } else {
        command.args(["base::tests::", "--", "--include-ignored", "--nocapture"]);
    }
    command
}

#[test]
fn store_admission_cargo_command_strips_package_and_manifest_env() {
    let store_cmd = cargo_command(None);
    assert!(
        store_cmd
            .get_envs()
            .any(|(k, v)| k == "CARGO_PKG_NAME" && v.is_none())
    );
    assert!(
        store_cmd
            .get_envs()
            .any(|(k, v)| k == "CARGO_MANIFEST_LINKS" && v.is_none())
    );
    assert!(
        store_cmd
            .get_envs()
            .all(|(k, v)| v.is_none() || !checklist_quality_compiler::is_package_cargo_env(k))
    );
    let store_args: Vec<_> = store_cmd.get_args().collect();
    assert!(store_args.windows(4).any(|w| w == DEV_FEATURES_ARGS));
}
