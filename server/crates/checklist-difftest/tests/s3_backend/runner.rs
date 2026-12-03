use std::{
    env,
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
    let output = Command::new(env!("CARGO"))
        .current_dir(workspace)
        .env("CHECKLIST_2C_DATABASE", database)
        .env("CHECKLIST_2C_GARAGE", garage)
        .env("CHECKLIST_2C_EDGE_BIN", edge)
        .env("CHECKLIST_2C_SCRATCH_DIR", scratch)
        .args([
            "test",
            "--locked",
            "-p",
            "checklist-transfer-edge",
            "--lib",
            "transfer_edge::qualification::garage_2c",
            "--",
            "--ignored",
            "--exact",
            "--nocapture",
            "--format",
            "terse",
        ])
        .output()
        .expect("launch linked Garage fixture suite");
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
    println!(
        "2C linked gate (including incremental build): {:.2}s",
        start.elapsed().as_secs_f64()
    );
}

fn skip(variable: &str) {
    let _ = writeln!(io::stderr(), "s3_backend skipped: {variable} unset");
}
