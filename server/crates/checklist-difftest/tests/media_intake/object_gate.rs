use checklist_quality_compiler::cargo_command;
use std::{env, fs, path::Path, process::Command};

pub(crate) fn run() {
    if env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none()
        && env::var_os("CHECKLIST_TEST_S3_ADDR").is_none()
    {
        eprintln!("selected_file_fence_and_exact_objects skipped: run the disposable service gate");
        return;
    }
    assert!(
        env::var_os("CHECKLIST_TEST_S3_ADDR").is_some(),
        "use the disposable PostgreSQL and Garage gate"
    );
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = workspace.join("target").canonicalize().unwrap();
    let harness = target.join("media-intake-objects");
    fs::create_dir_all(&harness).unwrap();
    let manifest = include_bytes!("Cargo.toml.in");
    let path = harness.join("Cargo.toml");
    if fs::read(&path).as_deref().ok() != Some(manifest) {
        fs::write(&path, manifest).unwrap();
    }
    if !harness.join("Cargo.lock").is_file() {
        fs::copy(workspace.join("Cargo.lock"), harness.join("Cargo.lock")).unwrap();
    }
    // The isolated harness links the 4A component without a root lockfile dependency.
    let started = std::time::Instant::now();
    let status = selected_cargo_command(&workspace, &target, &path)
        .status()
        .unwrap();
    assert!(status.success(), "selected-file gate failed");
    println!(
        "3Gb isolated object gate {:.2}s",
        started.elapsed().as_secs_f64()
    );
}

fn selected_cargo_command(workspace: &Path, target: &Path, manifest: &Path) -> Command {
    let mut command = cargo_command(env!("CARGO"));
    command
        .current_dir(workspace)
        .env("CARGO_TARGET_DIR", target)
        .args(["test", "--offline", "--manifest-path"])
        .arg(manifest)
        .args(["--test", "selected", "--", "--nocapture"]);
    command
}

#[test]
fn object_gate_cargo_command_strips_package_and_manifest_env() {
    let command =
        selected_cargo_command(Path::new("."), Path::new("target"), Path::new("Cargo.toml"));
    let stripped: Vec<_> = command
        .get_envs()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| k)
        .collect();
    assert!(stripped.contains(&std::ffi::OsStr::new("CARGO_PKG_NAME")));
    assert!(stripped.contains(&std::ffi::OsStr::new("CARGO_MANIFEST_DIR")));
    assert!(
        command
            .get_envs()
            .all(|(k, v)| v.is_none() || !checklist_quality_compiler::is_package_cargo_env(k))
    );
}
