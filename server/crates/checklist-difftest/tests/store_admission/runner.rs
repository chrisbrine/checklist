use std::{env, path::Path, process::Command};

pub fn verify() {
    if env::var_os("CHECKLIST_STORE_TEST_DATABASE_URL").is_none() {
        eprintln!(
            "store admission database gate skipped (CHECKLIST_STORE_TEST_DATABASE_URL unset)"
        );
        return;
    }
    // This brief does not own the difftest manifest. Run the store's real
    // PostgreSQL suite using the store's dependency graph.
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let status = Command::new(env!("CARGO"))
        .current_dir(workspace)
        .args([
            "test",
            "--locked",
            "-p",
            "checklist-store",
            "--lib",
            "base::tests::",
            "--",
            "--include-ignored",
            "--nocapture",
        ])
        .status()
        .expect("start store integration tests");
    assert!(status.success(), "PostgreSQL store admission gate failed");
}
