//! End-to-end disposable PostgreSQL 19 + live loopback edge integration tests
//! for `checklist-integration-runner` (`CL-747`).

mod support;

mod check_runner {
    mod cl997_regressions;
    mod cl997_storage;
    mod composite_runtime;
    mod diagnostics;
    mod hardening;
    mod incremental_closed;
    mod regression_generations;
    mod safety_and_faults;
    mod schedule_and_admit;
    mod start_mode;
    mod write_admission;
}
