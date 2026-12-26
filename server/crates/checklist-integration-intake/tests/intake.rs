//! Disposable PostgreSQL 19 + `FakeIssueSource` integration tests for `CL-748`
//! (`checklist-integration-intake`).

mod common;

mod intake {
    mod atomicity;
    mod builders;
    mod containers;
    mod draft_intake;
    mod driver;
    mod fixture;
    mod reopen_regression;
    mod run_rules;
}
