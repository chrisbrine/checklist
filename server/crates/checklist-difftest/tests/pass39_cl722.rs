//! Pass 39 (CL-722): Distinguish callable `next_read`s from incomplete command
//! `action_template`s, validate suggested reads against live caller schemas,
//! preserve original delivery routes, exclude secrets, and keep reads side-effect free.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass32/server.rs"]
mod server;

#[path = "pass39_cl722/env.rs"]
mod env;
#[path = "pass39_cl722/grant_revision.rs"]
mod grant_revision;
#[path = "pass39_cl722/offline.rs"]
mod offline;
#[path = "pass39_cl722/scenarios.rs"]
mod scenarios;
#[path = "pass39_cl722/schema.rs"]
mod schema;

#[test]
fn cl_722_offline_contract_and_secret_hygiene() {
    offline::run();
}

#[tokio::test]
async fn cl_722_linked_reply_and_owner_direction_preserve_route_and_open_before_ack() {
    scenarios::run_linked_reply_and_owner_direction().await;
}

#[tokio::test]
async fn cl_722_pending_policy_missing_credentials_and_returned_review() {
    scenarios::run_policy_credentials_and_returned_review().await;
}

#[tokio::test]
async fn cl_722_changed_grant_narrowed_capabilities_and_stale_revision() {
    grant_revision::run().await;
}
