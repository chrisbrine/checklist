//! Pass 39 (CL-722): Distinguish callable `next_read`s from incomplete command
//! `action_template`s, validate suggested reads against live caller schemas,
//! preserve original delivery routes, exclude secrets, and keep reads side-effect free.

pub(crate) use checklist_difftest_support::identity as identity_fixture;
mod server {
    pub(crate) use checklist_difftest_support::https::start_minimal_https as start;
}

#[path = "env.rs"]
mod env;
#[path = "grant_revision.rs"]
mod grant_revision;
#[path = "offline.rs"]
mod offline;
#[path = "scenarios.rs"]
mod scenarios;
#[path = "schema.rs"]
mod schema;

#[checklist_test_pg::pg_test]
fn cl_722_offline_contract_and_secret_hygiene() {
    offline::run();
}

#[tokio::test]
async fn cl_722_linked_reply_and_owner_direction_preserve_route_and_open_before_ack() {
    scenarios::run_linked_reply_and_owner_direction().await;
}

#[checklist_test_pg::pg_test]
async fn cl_722_pending_policy_missing_credentials_and_returned_review() {
    scenarios::run_policy_credentials_and_returned_review().await;
}

#[checklist_test_pg::pg_test]
async fn cl_722_changed_grant_narrowed_capabilities_and_stale_revision() {
    grant_revision::run().await;
}
