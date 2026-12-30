//! Scopes, dry-run preview, link create/edit/remove & tombstone preservation tests.

use checklist_integration_core::LinkCursorState;
use serde_json::json;

use super::fixture::TestHarness;
use super::mcp_helper::seed_imported_ticket_and_action;

#[checklist_test_pg::integration_test]
async fn scopes_preview_link_edit_and_remove_preserve_tickets_and_tombstones() {
    let h = TestHarness::open().await;
    let conn_id = h.connect_github_vault().await;

    verify_scopes_and_dry_run_preview(&h, &conn_id).await;
    let link_id = verify_link_create_and_edit_guards(&h, &conn_id).await;
    verify_remove_preserves_ticket_and_tombstone(&h, &conn_id, &link_id).await;

    h.teardown().await;
}

async fn verify_scopes_and_dry_run_preview(h: &TestHarness, conn_id: &str) {
    let (st, scopes) = h
        .call_mcp(
            &h.orch_token,
            "integration_scopes_list",
            json!({
                "connection_id": conn_id,
                "project_id": "proj-a",
                "git_remotes": ["origin=https://github.com/acme/checklist.git"],
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(
        scopes["data"]["suggestions"][0]["canonical_id"],
        "acme/checklist"
    );

    let (st, prev) = h
        .call_mcp(
            &h.orch_token,
            "integration_link_preview",
            json!({
                "project_id": "proj-a",
                "connection_id": conn_id,
                "external_scope": "acme/checklist",
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(prev["data"]["matching_count"], 2);
    assert_eq!(prev["data"]["already_imported"], 0);
    let tickets: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.tickets")
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert_eq!(tickets, 0);
}

async fn verify_link_create_and_edit_guards(h: &TestHarness, conn_id: &str) -> String {
    let (st, bad_wb) = h
        .call_mcp(
            &h.orch_token,
            "integration_link_create",
            json!({
                "project_id": "proj-a",
                "connection_id": conn_id,
                "external_scope": "acme/checklist",
                "write_back_config": { "resolve_on_done": true },
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 400);
    assert_eq!(bad_wb["error"]["code"], "INTEGRATION_ACTION_UNSUPPORTED");

    let (st, created) = h.create_github_link(&h.orch_token, conn_id).await;
    assert_eq!(st, 200);
    let link_id = created["data"]["link"]["id"].as_str().unwrap().to_owned();

    let (st, dup) = h.create_github_link(&h.orch_token, conn_id).await;
    assert_eq!(st, 409);
    assert_eq!(dup["error"]["code"], "INTEGRATION_SCOPE_ALREADY_LINKED");
    assert_eq!(dup["error"]["details"]["existing_project_name"], "Alpha");

    verify_cross_project_scope_conflict(h, conn_id).await;
    verify_link_edit_guards(h, &link_id).await;
    link_id
}

async fn verify_cross_project_scope_conflict(h: &TestHarness, conn_id: &str) {
    let (st, proj_b_link) = h
        .owner_command(
            "integration_link_create",
            Some("proj-b"),
            &json!({ "connection_id": conn_id, "external_scope": "acme/public-site" }),
        )
        .await;
    assert_eq!(st, 200, "proj-b link failed: {proj_b_link}");
    let (st, unauth_dup) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_link_create",
            json!({ "project_id": "proj-a", "connection_id": conn_id, "external_scope": "acme/public-site" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 409);
    assert_eq!(
        unauth_dup["error"]["code"],
        "INTEGRATION_SCOPE_ALREADY_LINKED"
    );
    assert!(
        unauth_dup["error"]["details"]
            .get("existing_project_name")
            .is_none(),
        "unauthorized agent must not learn hidden project name"
    );
    let (st, owner_dup) = h
        .owner_command(
            "integration_link_create",
            Some("proj-a"),
            &json!({ "connection_id": conn_id, "external_scope": "acme/public-site" }),
        )
        .await;
    assert_eq!(st, 409);
    assert_eq!(
        owner_dup["error"]["code"],
        "INTEGRATION_SCOPE_ALREADY_LINKED"
    );
    assert_eq!(
        owner_dup["error"]["details"]["existing_project_name"],
        "Beta"
    );
}

async fn verify_link_edit_guards(h: &TestHarness, link_id: &str) {
    h.service
        .store
        .integrations()
        .update_link_cursor(link_id, &LinkCursorState::default(), None, true)
        .await
        .unwrap();
    let (st, locked) = h
        .call_mcp(
            &h.orch_token,
            "integration_link_edit",
            json!({ "project_id": "proj-a", "link_id": link_id, "expected_revision": 1, "start_mode": "only_new" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 400);
    assert_eq!(locked["error"]["code"], "INVALID_INPUT");

    let (st, edited) = h
        .call_mcp(
            &h.orch_token,
            "integration_link_edit",
            json!({ "project_id": "proj-a", "link_id": link_id, "expected_revision": 1, "per_run_cap": 40 }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(edited["data"]["link"]["per_run_cap"], 40);
}

async fn verify_remove_preserves_ticket_and_tombstone(
    h: &TestHarness,
    conn_id: &str,
    link_id: &str,
) {
    let (task_id, item_id) =
        seed_imported_ticket_and_action(h, conn_id, link_id, "101", "marker-001").await;
    let (st, removed) = h
        .call_mcp(
            &h.orch_token,
            "integration_link_remove",
            json!({ "project_id": "proj-a", "link_id": link_id, "expected_revision": 2 }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(removed["data"]["actions_canceled"], 1);

    let ticket_alive: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.tickets WHERE id = $1)")
            .bind(&task_id)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    let item_alive: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.external_items WHERE id = $1)")
            .bind(&item_id)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert!(ticket_alive, "removing link must keep tickets");
    assert!(
        item_alive,
        "removing link must keep external_items tombstones"
    );

    let (st, listed) = h
        .call_mcp(
            &h.orch_token,
            "integration_list",
            json!({ "project_id": "proj-a" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(listed["data"]["links"].as_array().unwrap().len(), 0);
}
