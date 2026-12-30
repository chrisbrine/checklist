//! Existing machine grant edits through signed HTTP and an unchanged agent bearer.

#[path = "fixture.rs"]
mod fixture;
pub(crate) use checklist_difftest_support::identity as identity_fixture;
#[path = "locking.rs"]
mod locking;

use checklist_store_identity::Credentials;
use fixture::{Fixture, PRIMARY, SECONDARY};
use identity_fixture::{OTHER_PROJECT, PROJECT};
use reqwest::StatusCode;
use serde_json::{Value, json};

const FULL: [&str; 1] = ["full"];
const READ_SETTINGS: [&str; 1] = ["settings_read"];

#[checklist_test_pg::pg_test]
async fn existing_machine_grants_update_the_next_agent_call_without_pairing() {
    let f = Fixture::new().await;
    let original = f.snapshot().await;
    add_full_access(&f, &original).await;
    withdraw_full_access(&f, &original).await;
}

async fn add_full_access(f: &Fixture, original: &Value) {
    let access = &f.worker.access_token;
    f.assert_tickets(access, PROJECT, StatusCode::FORBIDDEN)
        .await;
    let full = f.approve(&FULL).await;
    let receipt = f.replace(PRIMARY, &FULL, &full, f.owner()).await.ok();
    assert_eq!(
        receipt,
        json!({"issuer_id":PRIMARY,"capabilities":["full"],"changed":true,
        "project_count":1,"workspace_count":1,"session_count":1})
    );
    f.assert_tickets(access, PROJECT, StatusCode::OK).await;
    f.assert_tickets(access, OTHER_PROJECT, StatusCode::FORBIDDEN)
        .await;
    check_full_and_replay(f, original, &full).await;
}

async fn withdraw_full_access(f: &Fixture, original: &Value) {
    let access = &f.worker.access_token;
    let narrowed = f.replace_fresh(PRIMARY, &READ_SETTINGS).await.ok();
    assert_eq!(narrowed["capabilities"], json!(["settings_read"]));
    assert_eq!(narrowed["changed"], true);
    f.assert_tickets(access, PROJECT, StatusCode::FORBIDDEN)
        .await;
    assert_eq!(f.snapshot().await["identity"], original["identity"]);
    let history = f.history().await;
    assert_eq!(history.len(), 2);
    assert!(
        history
            .iter()
            .any(|row| row["capabilities"] == json!(["settings_read"])
                && row["previous_capabilities"]["owner_capabilities"] == json!(["full"]))
    );
    let refreshed = f.refresh_worker().await;
    assert_eq!(refreshed.issuer_id, f.worker.issuer_id);
    assert_eq!(refreshed.issuer_generation, f.worker.issuer_generation);
    f.assert_tickets(&refreshed.access_token, PROJECT, StatusCode::FORBIDDEN)
        .await;
}

async fn check_full_and_replay(f: &Fixture, original: &Value, signed: &identity_fixture::Signed) {
    let after = f.snapshot().await;
    assert_effective_full(&after, original);
    assert_eq!(
        f.replace(PRIMARY, &FULL, signed, f.owner()).await.ok()["changed"],
        true
    );
    assert_eq!(f.replace_fresh(PRIMARY, &FULL).await.ok()["changed"], false);
    assert_eq!(f.snapshot().await, after);
    let history = f.history().await;
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0]["previous_capabilities"]["project_grants"][0]["capabilities"],
        original["machine_capabilities"]
    );
    assert!(history[0]["owner_proof_id"].is_string());
}

fn assert_effective_full(after: &Value, original: &Value) {
    assert_eq!(after["identity"], original["identity"]);
    assert_eq!(after["effective"], json!(["full"]));
    assert_eq!(after["machine_capabilities"], json!(["full"]));
    assert_eq!(after["workspace_capabilities"], json!(["full"]));
    assert_eq!(after["agent_capabilities"], json!(["full"]));
    assert_eq!(
        after["project_generation"],
        after["broker_grant_generation"]
    );
    assert!(after["project_generation"].as_i64() > original["project_generation"].as_i64());
    assert!(after["agent_generation"].as_i64() > original["agent_generation"].as_i64());
}

#[checklist_test_pg::pg_test]
async fn existing_machine_grants_refuse_untrusted_or_invalid_replacement() {
    let f = Fixture::new().await;
    let original = f.snapshot().await;
    let proof = f.approve(&FULL).await;
    f.replace(SECONDARY, &FULL, &proof, f.owner())
        .await
        .refused(StatusCode::FORBIDDEN, "OWNER_PROOF_REFUSED");
    f.replace(PRIMARY, &FULL, &proof, &f.worker.access_token)
        .await
        .refused_status(StatusCode::FORBIDDEN);
    for invalid in [
        &["full", "settings_read"][..],
        &["unknown_future_capability"],
        &["settings_read", "settings_read"],
    ] {
        f.replace(PRIMARY, invalid, &proof, f.owner())
            .await
            .refused(StatusCode::BAD_REQUEST, "INVALID_INPUT");
    }
    assert_eq!(f.snapshot().await, original);
    assert!(f.history().await.is_empty());
    f.revoke_secondary().await;
    f.replace_fresh(SECONDARY, &FULL)
        .await
        .refused_status(StatusCode::FORBIDDEN);
    assert!(f.history().await.is_empty());
}

#[checklist_test_pg::pg_test]
async fn existing_machine_grants_leave_a_stale_broker_fenced() {
    let f = Fixture::new().await;
    sqlx::query(
        "UPDATE checklist.identity_broker_sessions SET workspace_revision=workspace_revision+1
         WHERE session_id=$1",
    )
    .bind(&f.worker.issuer_id)
    .execute(f.pool())
    .await
    .unwrap();
    let before = f.snapshot().await;
    let result = f.replace_fresh(PRIMARY, &FULL).await.ok();
    assert_eq!(result["project_count"], 1);
    assert_eq!(result["session_count"], 0);
    let after = f.snapshot().await;
    assert_eq!(
        after["broker_grant_generation"],
        before["broker_grant_generation"]
    );
    assert_eq!(after["agent_generation"], before["agent_generation"]);
    assert_eq!(after["effective"], Value::Null);
    f.assert_object_authority(&f.worker.issuer_id, "attachment_add", false)
        .await;
}

#[checklist_test_pg::pg_test]
async fn existing_machine_full_grant_preserves_delegated_and_native_action_limits() {
    let f = Fixture::with_extra_capabilities(&["epic_list"]).await;
    let child = f.enroll_child().await;
    let before = f.session_snapshot(&child.issuer_id).await;
    f.assert_epics(&child.access_token, PROJECT, StatusCode::OK)
        .await;
    let full = f.replace_fresh(PRIMARY, &FULL).await.ok();
    assert_eq!(full["session_count"], 2);
    f.assert_tickets(&f.worker.access_token, PROJECT, StatusCode::OK)
        .await;
    check_child_limits(&f, &child, &before).await;
    f.assert_object_authority(&f.worker.issuer_id, "attachment_add", true)
        .await;
    f.assert_object_authority(&f.worker.issuer_id, "codex_handoff_report", false)
        .await;
    withdraw_from_child(&f, &child, &before).await;
}

async fn withdraw_from_child(f: &Fixture, child: &Credentials, before: &Value) {
    f.replace_fresh(PRIMARY, &READ_SETTINGS).await.ok();
    f.assert_authenticated(child).await;
    f.assert_epics(&child.access_token, PROJECT, StatusCode::FORBIDDEN)
        .await;
    let narrowed = f.session_snapshot(&child.issuer_id).await;
    assert_eq!(narrowed["identity"], before["identity"]);
    assert_eq!(narrowed["agent_capabilities"], json!([]));
}

async fn check_child_limits(f: &Fixture, child: &Credentials, before: &Value) {
    f.assert_epics(&child.access_token, PROJECT, StatusCode::OK)
        .await;
    f.assert_epics(&child.access_token, OTHER_PROJECT, StatusCode::FORBIDDEN)
        .await;
    f.assert_tickets(&child.access_token, PROJECT, StatusCode::FORBIDDEN)
        .await;
    let after = f.session_snapshot(&child.issuer_id).await;
    assert_eq!(after["identity"], before["identity"]);
    assert_eq!(after["effective"], Value::Null);
    assert_eq!(after["agent_capabilities"], json!(["epic_list"]));
}

#[checklist_test_pg::pg_test]
async fn object_authority_locks_broker_before_agent_project_grant() {
    let f = Fixture::new().await;
    locking::assert_grant_write_order(f.pool(), &f.worker.issuer_id).await;
}
