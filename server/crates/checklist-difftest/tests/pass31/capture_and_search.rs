//! End-to-end PostgreSQL 19 MCP tests for CL-705 (`task_list` text length & cursor recovery)
//! and CL-641 (one-call Ready `task_create` with atomic Epic, Triage, and links).

use super::harness::{EPIC_A, Pass31Env, SEED_TASK_A, SEED_TASK_B, TRIAGE_A};
use crate::identity_fixture::{OTHER_PROJECT, PROJECT};
use serde_json::json;

#[checklist_test_pg::pg_test]
async fn cl_705_multibyte_text_limit_and_filtered_cursor_reset_recovery() {
    let env = Pass31Env::new().await;
    let mut mcp = env.mcp(&env.worker_a);

    // 3,951 multibyte chars (>4,000 UTF-8 bytes) and exact 4,000 multibyte chars succeed.
    let multibyte_3951 = "é".repeat(3951);
    assert!(multibyte_3951.len() > 4000);
    let ok_3951 = env
        .ok(&mut mcp, "task_list", json!({"project_id": PROJECT, "text": multibyte_3951}))
        .await;
    assert_eq!(ok_3951["tasks"].as_array().unwrap().len(), 0);

    let multibyte_4000 = "😀".repeat(4000);
    assert_eq!(multibyte_4000.len(), 16_000);
    let _ = env
        .ok(&mut mcp, "task_list", json!({"project_id": PROJECT, "text": multibyte_4000}))
        .await;

    // 4,001 chars refuses naming details.field="text" and limit=4000.
    let too_long = "é".repeat(4001);
    let refused = env
        .err(&mut mcp, "task_list", json!({"project_id": PROJECT, "text": too_long}))
        .await;
    assert_eq!(refused["error"]["code"], "INVALID_INPUT", "{refused}");
    assert_eq!(refused["error"]["details"]["field"], "text", "{refused}");
    assert_eq!(refused["error"]["details"]["limit"], 4000, "{refused}");

    // Filtered task_list CURSOR_RESET preserves every active filter and strips cursor.
    let filtered_args = json!({
        "project_id": PROJECT,
        "text": "Seed",
        "keys": ["SHARED-1"],
        "status_ids": ["queued"],
        "fields": ["title", "readiness"],
        "epic_id": EPIC_A,
        "archived": false,
        "limit": 10
    });
    let fresh = env.ok(&mut mcp, "task_list", filtered_args.clone()).await;
    let mut stale = filtered_args.clone();
    stale["cursor"] = json!("tampered-expired-cursor");
    let reset = env.err(&mut mcp, "task_list", stale).await;
    assert_eq!(reset["error"]["code"], "CURSOR_RESET", "{reset}");
    let next = &reset["recovery"]["next_action"];
    assert_eq!(next["tool"], "task_list", "{reset}");
    let next_args = &next["arguments"];
    assert!(next_args.get("cursor").is_none(), "{next_args}");
    assert_eq!(next_args["text"], "Seed");
    assert_eq!(next_args["keys"], json!(["SHARED-1"]));
    assert_eq!(next_args["status_ids"], json!(["queued"]));
    assert_eq!(next_args["fields"], json!(["title", "readiness"]));
    assert_eq!(next_args["epic_id"], EPIC_A);
    assert_eq!(next_args["archived"], false);
    assert_eq!(next_args["limit"], 10);

    // Following recovery.next_action verbatim produces the exact same first page.
    let recovered = env.ok(&mut mcp, "task_list", next_args.clone()).await;
    assert_eq!(recovered["tasks"], fresh["tasks"]);
}

#[checklist_test_pg::pg_test]
async fn cl_641_one_call_ready_ticket_with_epic_triage_and_atomic_links() {
    let env = Pass31Env::new().await;
    let mut mcp = env.mcp(&env.worker_a);

    // Create Ready ticket with brief, acceptance, Epic guard, Triage guard, required + ordering-only links.
    let created = env
        .ok(
            &mut mcp,
            "task_create",
            json!({
                "project_id": PROJECT,
                "title": "One-call Ready Ticket",
                "brief": "Concrete outcome ready for immediate implementation.",
                "acceptance": ["First verifiable outcome", "Second verifiable outcome"],
                "readiness": "ready",
                "priority": "high",
                "epic_id": "SHARED-E1",
                "expected_epic_revision": 1,
                "triage_id": "SHARED-T1",
                "expected_triage_revision": 1,
                "links": [
                    {"relation": "depends_on", "target_task_id": "SHARED-1", "required": true},
                    {"relation": "related_to", "target_task_id": SEED_TASK_A}
                ]
            }),
        )
        .await;
    let data = &created["data"];
    assert_eq!(data["readiness"], "ready", "{created}");
    assert_eq!(data["status_category"], "queued", "{created}");
    assert_eq!(data["priority"], "high", "{created}");
    // Open required prerequisite affects pickup_eligible only, never Ready.
    assert_eq!(data["pickup_eligible"], false, "{created}");
    assert_eq!(data["epic_membership"]["epic_id"], EPIC_A, "{created}");
    assert_eq!(data["epic_membership"]["revision"], 2, "{created}");
    assert_eq!(data["triage_membership"]["state"], "member", "{created}");
    assert_eq!(data["triage_membership"]["triage_id"], TRIAGE_A, "{created}");
    assert_eq!(data["links"].as_array().unwrap().len(), 2, "{created}");

    // Ordering-only depends_on link keeps Ready AND pickup_eligible=true.
    let ordering = env
        .ok(
            &mut mcp,
            "task_create",
            json!({
                "project_id": PROJECT,
                "title": "Ordering-only Ready Ticket",
                "brief": "Can be claimed independently while ordering-only prereq is open.",
                "readiness": "ready",
                "epic_id": EPIC_A,
                "expected_epic_revision": 2,
                "links": [{"relation": "depends_on", "target_task_id": "SHARED-1", "required": false}]
            }),
        )
        .await;
    assert_eq!(ordering["data"]["readiness"], "ready");
    assert_eq!(ordering["data"]["pickup_eligible"], true);
    assert_eq!(ordering["data"]["epic_membership"]["revision"], 3, "{ordering}");
}

#[checklist_test_pg::pg_test]
async fn cl_641_atomic_rollback_idempotency_duplicates_and_cross_project_isolation() {
    let env = Pass31Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);

    // Have worker_b orchestrate TRIAGE_A so worker_a is denied TRIAGE_ORCHESTRATED.
    let _ = env
        .ok(
            &mut mcp_b,
            "triage_orchestrate",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": 1}),
        )
        .await;

    let before_count = ticket_count(&env, PROJECT).await;
    let before_next = next_number(&env, PROJECT).await;

    // 1) Empty brief on readiness="ready" -> NOT_READY, zero partial write.
    let e1 = env
        .err(&mut mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Bad Ready", "brief": "   ", "readiness": "ready", "epic_id": EPIC_A}))
        .await;
    assert_eq!(e1["error"]["code"], "NOT_READY", "{e1}");
    assert_eq!(e1["error"]["details"]["field"], "brief", "{e1}");

    // 2) Stale expected_epic_revision -> REVISION_CONFLICT.
    let e2 = env
        .err(&mut mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Stale Epic", "brief": "Ok", "readiness": "ready", "epic_id": EPIC_A, "expected_epic_revision": 99}))
        .await;
    assert_eq!(e2["error"]["code"], "REVISION_CONFLICT", "{e2}");

    // 3) Stale expected_triage_revision -> REVISION_CONFLICT.
    let e3 = env
        .err(&mut mcp_b, "task_create", json!({"project_id": PROJECT, "title": "Stale Triage", "brief": "Ok", "readiness": "ready", "epic_id": EPIC_A, "triage_id": TRIAGE_A, "expected_triage_revision": 99}))
        .await;
    assert_eq!(e3["error"]["code"], "REVISION_CONFLICT", "{e3}");

    // 4) Foreign project UUID in links -> NOT_FOUND, rolls back ticket creation.
    let e4 = env
        .err(&mut mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Foreign Link", "brief": "Ok", "readiness": "ready", "epic_id": EPIC_A, "links": [{"relation": "depends_on", "target_task_id": SEED_TASK_B}]}))
        .await;
    assert_eq!(e4["error"]["code"], "NOT_FOUND", "{e4}");

    // 5) Orchestrated Triage denied to non-orchestrator -> TRIAGE_ORCHESTRATED, rolls back ticket.
    let e5 = env
        .err(&mut mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Denied Triage", "brief": "Ok", "readiness": "ready", "epic_id": EPIC_A, "triage_id": TRIAGE_A}))
        .await;
    assert_eq!(e5["error"]["code"], "TRIAGE_ORCHESTRATED", "{e5}");

    // Zero partial tickets and next_ticket_number completely untouched!
    assert_eq!(ticket_count(&env, PROJECT).await, before_count);
    assert_eq!(next_number(&env, PROJECT).await, before_next);
    verify_idempotency_and_cross_project(&env, &mut mcp_a, before_count).await;
}

async fn verify_idempotency_and_cross_project(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    before_count: i64,
) {
    // Idempotent retry with identical command_id + input creates only one ticket.
    let (cmd_id, proof) = env.mint_admission(&env.worker_a).await;
    let args = json!({
        "command_id": cmd_id, "project_id": PROJECT, "title": "Idempotent Ticket",
        "brief": "Concrete", "readiness": "ready", "epic_id": "SHARED-E1",
        "links": [{"relation": "depends_on", "target_task_id": "SHARED-1", "required": false}]
    });
    let r1 = env
        .direct_call(&env.worker_a, "task_create", args.clone(), json!({"checklist/command-admission": proof}))
        .await
        .unwrap();
    let r2 = env
        .direct_call(&env.worker_a, "task_create", args, json!({"checklist/command-admission": proof}))
        .await
        .unwrap();
    assert_eq!(r1["structuredContent"]["data"]["id"], r2["structuredContent"]["data"]["id"]);
    assert_eq!(ticket_count(env, PROJECT).await, before_count + 1);

    // Duplicate title with a distinct intent creates a distinct second ticket; same-key in OTHER_PROJECT stays isolated.
    let dup = env
        .ok(mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Idempotent Ticket", "brief": "Second distinct intent", "readiness": "ready", "epic_id": "SHARED-E1"}))
        .await;
    assert_ne!(dup["data"]["id"], r1["structuredContent"]["data"]["id"]);
    let other = env
        .ok(mcp_a, "task_create", json!({"project_id": OTHER_PROJECT, "title": "Other Project Ticket", "brief": "In other project", "readiness": "ready", "epic_id": "SHARED-E1", "links": [{"relation": "related_to", "target_task_id": "SHARED-1"}]}))
        .await;
    assert_eq!(other["data"]["project_id"], OTHER_PROJECT);
    assert_eq!(other["data"]["links"][0]["target_task_id"], SEED_TASK_B);
}

async fn ticket_count(env: &Pass31Env, project: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM checklist.tickets WHERE project_id=$1")
        .bind(project)
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap()
}

async fn next_number(env: &Pass31Env, project: &str) -> i64 {
    sqlx::query_scalar("SELECT next_ticket_number::bigint FROM checklist.projects WHERE id=$1")
        .bind(project)
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap()
}
