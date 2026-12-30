//! Regression tests for nullable `tickets.priority` and `tickets.kind` in `my_work`
//! and `work_resume` (CL-764).

use super::harness::{EPIC_A, Pass31Env, TRIAGE_A};
use crate::identity_fixture::PROJECT;
use serde_json::{Value, json};

const NULL_SUGG: &str = "cl764-null-sugg";
const NULL_PLANNED: &str = "cl764-null-planned";
const NULL_ACTIVE: &str = "cl764-null-active";
const NULL_REVIEW: &str = "cl764-null-review";
const NULL_BLOCKED: &str = "cl764-null-blocked";

#[checklist_test_pg::pg_test]
async fn cl_764_my_work_and_work_resume_handle_null_priority_and_kind() {
    let env = Pass31Env::new().await;
    seed_null_tickets(&env).await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);

    let _ = env
        .ok(
            &mut mcp_a,
            "triage_orchestrate",
            json!({"project_id": PROJECT, "action": "start", "triage_id": TRIAGE_A, "expected_revision": 1}),
        )
        .await;
    let _ = env
        .ok(
            &mut mcp_a,
            "work_claim",
            json!({"project_id": PROJECT, "task_id": NULL_ACTIVE, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}),
        )
        .await;

    verify_my_work_reads(&env, &mut mcp_a, &mut mcp_b).await;
    verify_work_resume_reads(&env, &mut mcp_a).await;
}

async fn seed_null_tickets(env: &Pass31Env) {
    for (id, key, status, title) in [
        (NULL_SUGG, "SHARED-901", "queued", "Null suggestion"),
        (NULL_PLANNED, "SHARED-902", "queued", "Null planned"),
        (NULL_ACTIVE, "SHARED-903", "queued", "Null active"),
        (NULL_REVIEW, "SHARED-904", "queued", "Null review"),
        (NULL_BLOCKED, "SHARED-905", "blocked", "Null blocked"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,readiness)
             VALUES($1,$2,$3,1,$4,$5,$6,'Nullable priority and kind','ready')",
        )
        .bind(PROJECT)
        .bind(id)
        .bind(key)
        .bind(EPIC_A)
        .bind(status)
        .bind(title)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "UPDATE checklist.tickets SET assigned_session_id=$3 WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(NULL_PLANNED)
    .bind(&env.worker_a.issuer_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    seed_review_target(env).await;
    seed_blocked_member(env).await;
}

async fn seed_review_target(env: &Pass31Env) {
    let db = &env.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.attempts
         (project_id,id,revision,task_id,session_id,principal,phase,state,started_at)
         VALUES($1,'cl764-prior-att',1,$2,$3,$3,'implementation','submitted',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(NULL_REVIEW)
    .bind(&env.worker_a.issuer_id)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifests
         (project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at)
         VALUES($1,'cl764-manifest',1,$2,'cl764-prior-att',decode(repeat('aa',32),'hex'),1,clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(NULL_REVIEW)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.review_requests
         (project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES($1,'cl764-rev-req',1,$2,'cl764-manifest','review','queued',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(NULL_REVIEW)
    .execute(db)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.tickets SET current_manifest_id='cl764-manifest' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(NULL_REVIEW)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.findings
         (project_id,id,revision,task_id,gate,severity,state,created_at)
         VALUES($1,'cl764-finding',1,$2,'review','blocking','open',clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(NULL_REVIEW)
    .execute(db)
    .await
    .unwrap();
}

async fn seed_blocked_member(env: &Pass31Env) {
    sqlx::query(
        "INSERT INTO checklist.triage_memberships
         (project_id,id,revision,triage_id,task_id,joined_at,actor)
         VALUES($1,'cl764-member',1,$2,$3,clock_timestamp(),$4)",
    )
    .bind(PROJECT)
    .bind(TRIAGE_A)
    .bind(NULL_BLOCKED)
    .bind(&env.worker_a.issuer_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
}

async fn verify_my_work_reads(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    mcp_b: &mut checklist_client::commands::mcp::Mcp,
) {
    let min_a = env
        .ok(mcp_a, "my_work", json!({"include_suggestions": true}))
        .await;
    let lim_a = env
        .ok(
            mcp_a,
            "my_work",
            json!({"limit": 10, "include_suggestions": true}),
        )
        .await;
    let proj_a = env
        .ok(
            mcp_a,
            "my_work",
            json!({"project_id": PROJECT, "include_suggestions": true}),
        )
        .await;
    for reply in [&min_a, &lim_a, &proj_a] {
        assert_has_normal_priority(&reply["eligible_suggestions"]["items"], NULL_SUGG);
        assert_has_normal_priority(&reply["planned_assignments"], NULL_PLANNED);
        assert_has_normal_priority(&reply["active_claims"], NULL_ACTIVE);
        assert_has_normal_priority(&reply["attention"], NULL_REVIEW);
        assert_has_normal_priority(&reply["attention"], NULL_BLOCKED);
    }
    let proj_b = env
        .ok(mcp_b, "my_work", json!({"project_id": PROJECT}))
        .await;
    assert_has_normal_priority(&proj_b["eligible_reviews"], NULL_REVIEW);
}

async fn verify_work_resume_reads(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
) {
    for task_id in [NULL_SUGG, NULL_ACTIVE] {
        let reply = env
            .ok(
                mcp_a,
                "work_resume",
                json!({"project_id": PROJECT, "task_id": task_id}),
            )
            .await;
        assert_eq!(reply["mode"], "ticket", "{reply}");
        assert_eq!(reply["target"]["priority"], "normal", "{reply}");
    }
}

fn assert_has_normal_priority(items: &Value, task_id: &str) {
    let found = items
        .as_array()
        .expect("array")
        .iter()
        .find(|row| row["task_id"] == task_id)
        .unwrap_or_else(|| panic!("missing {task_id} in {items}"));
    assert_eq!(found["priority"], "normal", "{found}");
}
