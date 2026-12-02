use std::{
    env,
    io::{self, Write},
    path::Path,
    process::Command,
};

pub fn verify() {
    let Some(url) = env::var_os("CHECKLIST_TEST_DATABASE_URL") else {
        let _ = writeln!(
            io::stderr(),
            "store_admission skipped: CHECKLIST_TEST_DATABASE_URL unset"
        );
        return;
    };
    // This brief does not own the difftest manifest. Run the store's real
    // PostgreSQL suite using the store's dependency graph.
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let status = Command::new(env!("CARGO"))
        .current_dir(workspace)
        .env("CHECKLIST_STORE_TEST_DATABASE_URL", url)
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
