use std::{
    env,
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
    // This brief does not own the difftest manifest. Run the store's real
    // PostgreSQL suite using the store's dependency graph.
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut command = Command::new(env!("CARGO"));
    command
        .current_dir(workspace)
        .env("CHECKLIST_STORE_TEST_DATABASE_URL", url)
        .args(["test", "--locked", "-p", "checklist-store", "--lib"]);
    if let Some(case) = env::var_os("CHECKLIST_STORE_ADMISSION_CASE") {
        command
            .args(["--", "--include-ignored", "--nocapture", "--exact"])
            .arg(case);
    } else {
        command.args(["base::tests::", "--", "--include-ignored", "--nocapture"]);
    }
    let status = command.status().expect("start store integration tests");
    assert!(status.success(), "PostgreSQL store admission gate failed");
}
