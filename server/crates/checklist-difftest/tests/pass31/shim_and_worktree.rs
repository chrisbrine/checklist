//! Isolated PostgreSQL 19 + MCP tests for CL-563 (multi-release host reconnect continuity
//! & lost-reply command_status reconciliation) and CL-572 (cross-project same-key isolation).

use super::harness::{EPIC_A, Pass31Env, SEED_TASK_A, SEED_TASK_B};
use crate::identity_fixture::{OTHER_PROJECT, PROJECT};
use serde_json::json;

#[checklist_test_pg::pg_test]
async fn cl_563_session_and_claim_survive_two_host_releases_with_lost_reply_reconciliation() {
    let mut env = Pass31Env::new().await;

    // Release 1: verify service_info, scope, catalog, and acquire an active claim.
    let mut mcp1 = env.mcp(&env.worker_a);
    assert_catalog_has_pass31(&mut mcp1).await;
    let info1 = env.ok(&mut mcp1, "service_info", json!({})).await;
    assert_eq!(info1["caller"]["session_id"], env.worker_a.issuer_id);
    let claim = env
        .ok(&mut mcp1, "work_claim", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    let att = claim["data"]["id"].as_str().unwrap().to_owned();
    let tok = claim["data"]["claim_token"].as_str().unwrap().to_owned();

    // Release 2 transition: restart server over the same durable PG store; verify session, catalog & claim survive.
    env.restart_server().await;
    let mut mcp2 = env.mcp(&env.worker_a);
    assert_catalog_has_pass31(&mut mcp2).await;
    let info2 = env.ok(&mut mcp2, "service_info", json!({})).await;
    assert_eq!(info2["caller"]["session_id"], env.worker_a.issuer_id);
    let cp2 = env
        .ok(&mut mcp2, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "expected_revision": 1, "progress": "Survived release 1 -> 2"}))
        .await;
    assert_eq!(cp2["data"]["attempt_revision"], 2);

    // Release 3 transition: restart server a second time; verify lost reply during reconnect reconciles via command_status with exactly one effect!
    env.restart_server().await;
    let (cmd_id, proof) = env.mint_admission(&env.worker_a).await;
    let before_tickets: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.tickets WHERE project_id=$1")
        .bind(PROJECT).fetch_one(&env.fixture.pool).await.unwrap();

    // Inject transport drop AFTER server commits in PG 19.
    env.drop_next_reply();
    let create_args = json!({
        "command_id": cmd_id, "project_id": PROJECT, "title": "Lost Reply Reconciled Ticket",
        "brief": "Must commit exactly once across reconnect", "readiness": "ready", "epic_id": EPIC_A
    });
    let dropped = env
        .direct_call(&env.worker_a, "task_create", create_args.clone(), json!({"checklist/command-admission": proof}))
        .await;
    assert!(dropped.is_err(), "transport must drop reply after commit");

    // Reconnect on release 3, refresh catalog, and reconcile via command_status BEFORE any retry.
    let mut mcp3 = env.mcp(&env.worker_a);
    assert_catalog_has_pass31(&mut mcp3).await;
    let status = env
        .ok(&mut mcp3, "command_status", json!({"project_id": PROJECT, "command_id": cmd_id}))
        .await;
    assert_eq!(status["command_outcome"], "succeeded", "{status}");
    let created_id = status["data"]["id"].as_str().unwrap().to_owned();

    // Verify exactly ONE ticket was created in PostgreSQL, and existing claim still checkpoints cleanly on release 3.
    let after_tickets: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.tickets WHERE project_id=$1")
        .bind(PROJECT).fetch_one(&env.fixture.pool).await.unwrap();
    assert_eq!(after_tickets, before_tickets + 1);
    assert!(!created_id.is_empty());

    let cp3 = env
        .ok(&mut mcp3, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "expected_revision": 2, "progress": "Survived release 2 -> 3"}))
        .await;
    assert_eq!(cp3["data"]["attempt_revision"], 3);
}

#[checklist_test_pg::pg_test]
async fn cl_572_cross_project_same_key_isolation_for_scoped_worktree_session() {
    let env = Pass31Env::new().await;
    // single_project_worker is enrolled ONLY on PROJECT, while both PROJECT and OTHER_PROJECT have SHARED-1.
    let mut mcp = env.mcp(&env.single_project_worker);

    let got_a = env
        .ok(&mut mcp, "task_get", json!({"project_id": PROJECT, "key": "SHARED-1"}))
        .await;
    assert_eq!(got_a["id"], SEED_TASK_A);
    assert_eq!(got_a["title"], "Project A Seed Task");

    // Calling task_get or work_resume on OTHER_PROJECT is denied cleanly without leaking OTHER_PROJECT data.
    let denied_other = env
        .err(&mut mcp, "task_get", json!({"project_id": OTHER_PROJECT, "key": "SHARED-1"}))
        .await;
    assert!(matches!(denied_other["error"]["code"].as_str(), Some("FORBIDDEN" | "NOT_AUTHORIZED")), "{denied_other}");
    assert!(!denied_other.to_string().contains("Project B Seed Task"));

    // Passing OTHER_PROJECT's task UUID under PROJECT refuses with NOT_FOUND.
    let foreign_uuid = env
        .err(&mut mcp, "task_get", json!({"project_id": PROJECT, "task_id": SEED_TASK_B}))
        .await;
    assert_eq!(foreign_uuid["error"]["code"], "NOT_FOUND", "{foreign_uuid}");
    assert!(!foreign_uuid.to_string().contains("Project B Seed Task"));
}

async fn assert_catalog_has_pass31(mcp: &mut checklist_client::commands::mcp::Mcp) {
    let reply = mcp
        .exchange(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
        .await;
    let names: Vec<&str> = reply["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    for expected in ["my_work", "changes_list", "work_resume", "work_checkpoint"] {
        assert!(names.contains(&expected), "catalog missing {expected}: {names:?}");
    }
}
