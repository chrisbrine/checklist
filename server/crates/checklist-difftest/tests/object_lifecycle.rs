//! Runs the real object crate, edge and Garage against the disposable 2F stack.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

#[test]
fn object_lifecycle_on_postgres_19_and_garage_2_6() {
    let (database, garage) = match (
        env::var_os("CHECKLIST_TEST_DATABASE_URL"),
        env::var_os("CHECKLIST_TEST_S3_ADDR"),
    ) {
        (Some(database), Some(garage)) => (database, garage),
        (None, None) if env::var_os("CHECKLIST_REQUIRE_4A_SERVICES").is_none() => {
            eprintln!("object_lifecycle skipped: disposable PostgreSQL and Garage are unset");
            return;
        }
        _ => panic!("set both disposable PostgreSQL and Garage service-gate endpoints"),
    };
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // The manifest's relative paths assume this harness location.
    let harness = workspace.join("target/object-lifecycle-admission");
    // Reuse the caller's warm target directory when one is set.
    let target = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace.join("target"));
    fs::create_dir_all(&harness).expect("create the fixed 4A harness workspace");
    fs::write(
        harness.join("Cargo.toml"),
        include_str!("object_lifecycle/Cargo.toml.in"),
    )
    .expect("write the isolated 4A harness manifest");
    fs::copy(workspace.join("Cargo.lock"), harness.join("Cargo.lock"))
        .expect("seed the harness with the workspace's pinned dependencies");
    let start = Instant::now();
    let status = Command::new(env!("CARGO"))
        .current_dir(workspace)
        .env("CARGO_TARGET_DIR", target.canonicalize().unwrap())
        .env("CHECKLIST_TEST_DATABASE_URL", database)
        .env("CHECKLIST_TEST_S3_ADDR", garage)
        .args(["test", "--offline", "--manifest-path"])
        .arg(harness.join("Cargo.toml").canonicalize().unwrap())
        .args(["--test", "lifecycle", "--", "--nocapture"])
        .status()
        .expect("launch the 4A lifecycle suite");
    assert!(status.success(), "4A lifecycle suite failed");
    println!(
        "4A gate (including harness build): {:.2}s",
        start.elapsed().as_secs_f64()
    );
}
