use std::{env, fs::DirBuilder, os::unix::fs::DirBuilderExt, path::PathBuf, process::Command};
use uuid::Uuid;

pub(super) fn manifest_dir() -> PathBuf {
    let compiled = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if compiled.is_dir() {
        return compiled;
    }
    if let Ok(exe) = env::current_exe()
        && let Some(server) = exe.ancestors().nth(4)
    {
        let candidate = server.join("crates/checklist-difftest");
        if candidate.is_dir() {
            return candidate;
        }
    }
    compiled
}

pub(super) fn python(case: &str) -> Command {
    let root = manifest_dir();
    let mut command = Command::new("python3");
    command
        .args(["-B", "-m", "unittest", case])
        .env("PYTHONPATH", root.join("src/move_verify"))
        .current_dir(root.join("fixtures/7Ac"));
    command
}

pub(super) fn workspace() -> PathBuf {
    let root = PathBuf::from(env::var_os("CHECKLIST_TEST_S3_SCRATCH_DIR").unwrap())
        .canonicalize()
        .unwrap()
        .join(format!("7Ac-destination-{}", Uuid::new_v4()));
    DirBuilder::new().mode(0o700).create(&root).unwrap();
    root
}

pub(crate) fn run(case: &str) {
    let result = python(case)
        .status()
        .expect("run synthetic move verifier fixture");
    assert!(result.success(), "move verifier fixture {case} failed");
}
