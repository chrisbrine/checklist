use checklist_quality_compiler::cargo_command;
use std::{
    env,
    ffi::OsStr,
    io::{self, Write},
    path::Path,
    process::Command,
    time::Instant,
};

pub(super) fn verify() {
    let Some(database) = env::var_os("CHECKLIST_TEST_DATABASE_URL") else {
        skip("CHECKLIST_TEST_DATABASE_URL");
        return;
    };
    let Some(garage) = env::var_os("CHECKLIST_TEST_S3_ADDR") else {
        skip("CHECKLIST_TEST_S3_ADDR");
        return;
    };
    // This gate intentionally has no manifest dependency on the production
    // object crate. Its native fixture links the same adapters as the edge.
    assert_eq!(
        env::consts::OS,
        "linux",
        "s3_backend requires Linux; use ./scripts/service-gates.sh",
    );
    let edge = env::var_os("CHECKLIST_TEST_S3_EDGE_BIN").expect("set CHECKLIST_TEST_S3_EDGE_BIN");
    let scratch =
        env::var_os("CHECKLIST_TEST_S3_SCRATCH_DIR").expect("set CHECKLIST_TEST_S3_SCRATCH_DIR");
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let start = Instant::now();
    let mut cmd = if let Some(bin) = env::var_os("CHECKLIST_2C_TEST_BIN") {
        prebuilt_edge_command(Path::new(&bin), &database, &garage, &edge, &scratch)
    } else {
        edge_cargo_command(&workspace, &database, &garage, &edge, &scratch)
    };
    let output = cmd.output().expect("launch linked Garage fixture suite");
    let _ = io::stdout().write_all(&output.stdout);
    let _ = io::stderr().write_all(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success()
            && stdout.lines().any(|line| {
                line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;")
            }),
        "expected exactly one passing Garage 2.6.0 component test"
    );
    println!("2C linked gate: {:.2}s", start.elapsed().as_secs_f64());
}

fn prebuilt_edge_command(
    bin: &Path,
    database: &OsStr,
    garage: &OsStr,
    edge: &OsStr,
    scratch: &OsStr,
) -> Command {
    let mut command = Command::new(bin);
    command
        .env("CHECKLIST_2C_DATABASE", database)
        .env("CHECKLIST_2C_GARAGE", garage)
        .env("CHECKLIST_2C_EDGE_BIN", edge)
        .env("CHECKLIST_2C_SCRATCH_DIR", scratch)
        .args([
            "transfer_edge::qualification::garage_2c",
            "--ignored",
            "--exact",
            "--nocapture",
            "--format",
            "terse",
        ]);
    command
}

const DEV_FEATURES_ARGS: [&str; 4] = [
    "-p",
    "checklist-dev-features",
    "--features",
    "checklist-dev-features/difftest-fixture",
];

fn edge_cargo_command(
    workspace: &Path,
    database: &OsStr,
    garage: &OsStr,
    edge: &OsStr,
    scratch: &OsStr,
) -> Command {
    let mut command = cargo_command(env!("CARGO"));
    command
        .current_dir(workspace)
        .env("CHECKLIST_2C_DATABASE", database)
        .env("CHECKLIST_2C_GARAGE", garage)
        .env("CHECKLIST_2C_EDGE_BIN", edge)
        .env("CHECKLIST_2C_SCRATCH_DIR", scratch)
        .args(["test", "--locked", "-p", "checklist-transfer-edge"])
        .args(DEV_FEATURES_ARGS)
        .args([
            "--lib",
            "transfer_edge::qualification::garage_2c",
            "--",
            "--ignored",
            "--exact",
            "--nocapture",
            "--format",
            "terse",
        ]);
    command
}

fn skip(variable: &str) {
    let _ = writeln!(io::stderr(), "s3_backend skipped: {variable} unset");
}

#[test]
fn s3_backend_cargo_command_strips_package_and_manifest_env() {
    let edge_cmd = edge_cargo_command(
        Path::new("."),
        OsStr::new("db"),
        OsStr::new("garage"),
        OsStr::new("edge"),
        OsStr::new("scratch"),
    );
    assert!(
        edge_cmd
            .get_envs()
            .any(|(k, v)| k == "CARGO_PKG_VERSION_MAJOR" && v.is_none())
    );
    assert!(
        edge_cmd
            .get_envs()
            .any(|(k, v)| k == "CARGO_MANIFEST_PATH" && v.is_none())
    );
    assert!(
        edge_cmd
            .get_envs()
            .all(|(k, v)| v.is_none() || !checklist_quality_compiler::is_package_cargo_env(k))
    );
    let args: Vec<_> = edge_cmd.get_args().collect();
    assert!(args.windows(4).any(|w| w == DEV_FEATURES_ARGS));
}
