#[path = "store_admission/runner.rs"]
mod runner;

#[test]
fn store_admission_on_postgresql_19() {
    runner::verify();
}
