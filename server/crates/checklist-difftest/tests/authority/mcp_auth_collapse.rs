#[path = "mcp_auth_collapse/harness.rs"]
mod harness;

use crate::identity_fixture::{OTHER_PROJECT, PROJECT};
use checklist_domain::identity::{BrokerBinding, Permission};
use checklist_store_identity::{Credentials, RefreshFinish};
use checklist_store_runtime::identity::AgentAction;
use harness::McpHarness;
use reqwest::StatusCode;
use serde_json::json;
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn live_agent_actions_pushes_project_filter_down() {
    let harness = McpHarness::start().await;
    let (agent, _) = harness.enroll("pushdown").await;
    let access = &agent.access_token;
    let list = [AgentAction {
        method: "task_list",
        capability: "task_list",
        role: "worker",
        permission: Permission::Read,
    }];
    let svc = &harness.fixture.service;
    let (_, _, g1) = svc
        .authorize_project_actions(access, PROJECT, &list)
        .await
        .unwrap();
    let (_, _, g2) = svc
        .authorize_project_actions(access, OTHER_PROJECT, &list)
        .await
        .unwrap();
    assert!(g1 >= 1 && g2 >= 1);
    assert!(
        svc.authorize_project_actions(access, "missing-project", &list)
            .await
            .is_err()
    );
    let (primary, permitted) = svc
        .agent_catalog_permissions(access, &[list.to_vec()])
        .await
        .unwrap();
    assert_eq!(primary.as_deref(), Some(PROJECT));
    assert_eq!(permitted, vec![true]);

    harness.revoke_project(OTHER_PROJECT).await;
    assert!(
        svc.authorize_project_actions(access, OTHER_PROJECT, &list)
            .await
            .is_err()
    );
    assert!(
        svc.authorize_project_actions(access, PROJECT, &list)
            .await
            .is_ok()
    );
    harness.stop().await;
}

#[checklist_test_pg::pg_test]
async fn mcp_auth_collapse_cuts_checkouts_and_enforces_revocation_and_fences() {
    let harness = McpHarness::start().await;
    let (agent, binding) = harness.enroll("collapse").await;
    let access = &agent.access_token;

    let before = harness.fixture.checkouts();
    let (status, list_reply) = harness.post_rpc(access, "tools/list", json!({})).await;
    let list_checkouts = harness.fixture.checkouts() - before;
    assert_eq!(status, StatusCode::OK, "{list_reply}");
    assert!(list_checkouts <= 2, "tools/list checkouts={list_checkouts}");

    let before = harness.fixture.checkouts();
    let (status, read_reply) = harness
        .call_tool(access, "task_list", json!({"project_id": PROJECT}))
        .await;
    let read_checkouts = harness.fixture.checkouts() - before;
    assert_eq!(status, StatusCode::OK, "{read_reply}");
    assert!(read_checkouts <= 4, "task_list checkouts={read_checkouts}");

    let (status, create_reply, write_checkouts) = harness
        .call_mutation(
            access,
            "task_create",
            json!({"project_id": PROJECT, "epic_id": "epic", "title": "CL-667 collapse probe"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{create_reply}");
    assert!(
        create_reply["result"]["structuredContent"]["data"]["id"].is_string(),
        "{create_reply}"
    );
    assert!(
        write_checkouts <= 5,
        "task_create checkouts={write_checkouts}"
    );

    assert_grant_revocation_and_narrowing(&harness, &agent).await;
    assert_rotation_generation_and_revocation(&harness, &agent, &binding).await;
    harness.stop().await;
}

async fn assert_grant_revocation_and_narrowing(harness: &McpHarness, agent: &Credentials) {
    let access = &agent.access_token;
    harness.revoke_project(OTHER_PROJECT).await;
    let (_, denied_other) = harness
        .call_tool(access, "task_list", json!({"project_id": OTHER_PROJECT}))
        .await;
    assert_eq!(
        denied_other["result"]["structuredContent"]["error"]["code"],
        "FORBIDDEN"
    );

    harness.narrow_to_task_list(&agent.issuer_id).await;
    let (_, denied_write, _) = harness
        .call_mutation(
            access,
            "task_create",
            json!({"project_id": PROJECT, "epic_id": "epic", "title": "must fail"}),
        )
        .await;
    assert_eq!(
        denied_write["result"]["structuredContent"]["error"]["code"],
        "FORBIDDEN"
    );
}

async fn assert_rotation_generation_and_revocation(
    harness: &McpHarness,
    agent: &Credentials,
    binding: &BrokerBinding,
) {
    let mut envelope = harness
        .fixture
        .service
        .refresh_challenge(&agent.refresh_token)
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let rotated = harness
        .fixture
        .service
        .finish_refresh(
            &agent.refresh_token,
            RefreshFinish {
                challenge_id: envelope.challenge_id,
                command_id: envelope.command_id,
                signature: harness.machine_key.sign(&envelope),
                binding: Some(binding.clone()),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        harness.list_status(&agent.access_token).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        harness.list_status(&rotated.access_token).await,
        StatusCode::OK
    );

    sqlx::query("UPDATE checklist.issuer_bindings SET generation = generation + 1 WHERE id=$1")
        .bind(&agent.issuer_id)
        .execute(&harness.fixture.pool)
        .await
        .unwrap();
    assert_eq!(
        harness.list_status(&rotated.access_token).await,
        StatusCode::UNAUTHORIZED
    );

    let (other, _) = harness.enroll("revoked").await;
    sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at = now() WHERE id=$1")
        .bind(&other.issuer_id)
        .execute(&harness.fixture.pool)
        .await
        .unwrap();
    assert_eq!(
        harness.list_status(&other.access_token).await,
        StatusCode::UNAUTHORIZED
    );
}

async fn run_concurrent_pair(
    harness: &McpHarness,
    writer_tok: &str,
    reader_tok: &str,
    idx: usize,
) -> (StatusCode, serde_json::Value, StatusCode, serde_json::Value) {
    let (ws, wb, _) = harness
        .call_mutation(
            writer_tok,
            "task_create",
            json!({"project_id": PROJECT, "epic_id": "epic", "title": format!("concurrent-{idx}")}),
        )
        .await;
    let (rs, rb, _) = harness
        .call_mutation(
            reader_tok,
            "task_create",
            json!({"project_id": PROJECT, "epic_id": "epic", "title": format!("denied-{idx}")}),
        )
        .await;
    (ws, wb, rs, rb)
}

#[checklist_test_pg::pg_test]
async fn mcp_scoped_auth_never_bleeds_across_concurrent_sessions() {
    let harness = McpHarness::start().await;
    let (writer, _) = harness.enroll("concurrent-writer").await;
    let (reader, _) = harness.enroll("concurrent-reader").await;
    harness.narrow_to_task_list(&reader.issuer_id).await;

    let calls = (0..4)
        .map(|idx| run_concurrent_pair(&harness, &writer.access_token, &reader.access_token, idx));
    for (ws, wb, rs, rb) in futures_util::future::join_all(calls).await {
        assert_eq!(ws, StatusCode::OK, "{wb}");
        assert!(wb["result"]["structuredContent"]["data"]["id"].is_string());
        assert_eq!(rs, StatusCode::OK, "{rb}");
        assert_eq!(
            rb["result"]["structuredContent"]["error"]["code"],
            "FORBIDDEN"
        );
    }
    harness.stop().await;
}
