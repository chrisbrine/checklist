//! Disposable PostgreSQL 19 + `FakeIssueSource` integration tests for `CL-748`
//! (`checklist-integration-intake`).

mod common;

mod intake {
    mod atomicity;
    mod builders;
    mod cl997_regressions;
    mod containers;
    mod draft_intake;
    mod driver;
    mod fixture;
    mod reopen_regression;
    mod rework_proofs;
    mod run_rules;
}
