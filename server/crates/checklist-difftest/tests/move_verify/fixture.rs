use std::{
    env,
    fs::DirBuilder,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

pub(super) fn python(case: &str) -> Command {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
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
