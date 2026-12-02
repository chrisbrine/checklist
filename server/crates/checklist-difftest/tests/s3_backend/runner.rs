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
    let status = Command::new(env!("CARGO"))
        .current_dir(workspace)
        .env("CHECKLIST_2C_DATABASE", database)
        .env("CHECKLIST_2C_GARAGE", garage)
        .env("CHECKLIST_2C_EDGE_BIN", edge)
        .env("CHECKLIST_2C_SCRATCH_DIR", scratch)
        .args([
            "test",
            "--locked",
            "-p",
            "checklist-objects",
            "--lib",
            "transfer_edge::qualification::garage_2c",
            "--",
            "--ignored",
            "--exact",
            "--nocapture",
        ])
        .status()
        .expect("launch linked Garage fixture suite");
    assert!(status.success(), "Garage 2.6.0 component gate failed");
    println!(
        "2C linked gate (including incremental build): {:.2}s",
        start.elapsed().as_secs_f64()
    );
}

fn skip(variable: &str) {
    let _ = writeln!(io::stderr(), "s3_backend skipped: {variable} unset");
}
