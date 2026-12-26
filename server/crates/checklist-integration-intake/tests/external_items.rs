//! Disposable PostgreSQL 19 + `FakeIssueSource` integration tests for `CL-755`
//! (`external_item_get`, `external_item_link`, `external_item_unlink`, and
//! `task_list` source/state projections).

mod common;

mod external_items {
    mod fixtures;
    mod get_tests;
    mod harness;
    mod link_unlink_tests;
    mod projection_tests;
}
