//! End-to-end disposable PostgreSQL 19 + live loopback edge integration tests
//! for `checklist-integration-runner` (`CL-747`).

mod support;

mod check_runner {
    mod composite_runtime;
    mod diagnostics;
    mod incremental_closed;
    mod regression_generations;
    mod safety_and_faults;
    mod schedule_and_admit;
    mod write_admission;
}
