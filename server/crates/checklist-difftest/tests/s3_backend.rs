#[path = "s3_backend/runner.rs"]
mod runner;

#[test]
fn s3_backend_on_garage_2_6() {
    runner::verify();
}
