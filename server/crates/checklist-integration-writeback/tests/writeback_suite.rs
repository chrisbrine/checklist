//! Disposable PostgreSQL 19 + `FakeIssueSource` integration suite for `CL-749` write-back.

mod writeback_suite {
    mod cl997_regressions;
    pub(crate) mod fake_edge;
    pub(crate) mod fixture;
    mod hooks;
    mod outbox_delivery;
    mod transitions;
}
