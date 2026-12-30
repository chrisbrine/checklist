//! CL-998 regression tests proving `integration_connect` and `integration_connection_edit`
//! validate arguments, admission, and command replay BEFORE consuming single-use staged handles.

use checklist_domain::identity::Audience;
use serde_json::{Value, json};
use uuid::Uuid;

use super::fixture::TestHarness;
use super::fixture_edge::{ROTATED_GH_TOKEN, VALID_GH_TOKEN};

#[checklist_test_pg::integration_test]
async fn connect_and_edit_preserve_staged_handles_on_precheck_failures_and_replay() {
    let h = TestHarness::open().await;
    let conn_id = assert_connect_preserves_handle(&h).await;
    assert_edit_preserves_handle(&h, &conn_id).await;
    h.teardown().await;
}

async fn stage_github_token(h: &TestHarness, token: &str) -> String {
    let (st, _, staged) = h
        .owner_stage(&json!({
            "provider_id": "github",
            "method_kind": "token",
            "secret_payload": token,
            "host": "api.github.com",
        }))
        .await;
    assert_eq!(st, 200);
    staged["data"]["credential_handle"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn assert_connect_preserves_handle(h: &TestHarness) -> String {
    let handle = stage_github_token(h, VALID_GH_TOKEN).await;
    let connect_args = json!({
        "provider_id": "github",
        "setup_method": "token",
        "credential_handle": handle,
    });
    assert_connect_precheck_rejects(h, &handle, &connect_args).await;
    let minted = h
        .service
        .identity
        .mint(&h.owner_token, Audience::Owner)
        .await
        .unwrap();
    let cmd_id = minted.command_id.as_uuid();
    let (st_ok, ok_body) = h
        .owner_command_with_id(
            "integration_connect",
            None,
            cmd_id,
            Some(minted.proof()),
            &connect_args,
        )
        .await;
    assert_eq!(
        st_ok, 200,
        "connect failed after preserved handle: {ok_body}"
    );
    let conn_id = ok_body["data"]["connection"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (st_rep, rep_body) = h
        .owner_command_with_id("integration_connect", None, cmd_id, None, &connect_args)
        .await;
    assert_eq!(st_rep, 200, "replay failed: {rep_body}");
    assert_eq!(
        rep_body["data"]["connection"]["id"].as_str(),
        Some(conn_id.as_str())
    );
    conn_id
}

async fn assert_connect_precheck_rejects(h: &TestHarness, handle: &str, connect_args: &Value) {
    let (st_no_adm, _) = h
        .owner_command_with_id(
            "integration_connect",
            None,
            Uuid::new_v4(),
            None,
            connect_args,
        )
        .await;
    assert_ne!(st_no_adm, 200);
    let bad_host = json!({
        "provider_id": "github",
        "setup_method": "token",
        "credential_handle": handle,
        "host": "evil.example.invalid",
    });
    let (st_bad_host, _) = h
        .owner_command("integration_connect", None, &bad_host)
        .await;
    assert_eq!(st_bad_host, 400);
}

async fn assert_edit_preserves_handle(h: &TestHarness, conn_id: &str) {
    let rot_handle = stage_github_token(h, ROTATED_GH_TOKEN).await;
    let edit_args = json!({
        "connection_id": conn_id,
        "expected_revision": 1,
        "credential_handle": rot_handle,
    });
    let (st_no_adm, _) = h
        .owner_command_with_id(
            "integration_connection_edit",
            None,
            Uuid::new_v4(),
            None,
            &edit_args,
        )
        .await;
    assert_ne!(st_no_adm, 200);
    let (st_ok, edit_body) = h
        .owner_command("integration_connection_edit", None, &edit_args)
        .await;
    assert_eq!(st_ok, 200, "rotation failed: {edit_body}");
    assert_eq!(edit_body["data"]["connection"]["revision"], 2);
}
