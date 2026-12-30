//! End-to-end PostgreSQL 19 verification for CL-632 `task_context` eligibility:
//! terminal work (Acceptance [0]) and Draft/Ready/blocked/parked/human-assigned
//! coverage (Acceptance [1]).

use super::eligibility_harness::{
    EligibilityHarness, assert_empty_actions, assert_role_action, find_action, has_action,
};
use super::*;
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn terminal_tickets_offer_no_claim_or_review_and_keep_history_readable() {
    let h = EligibilityHarness::new().await;
    let prereq = h.create_ticket("queued", "ready", "Open dependency").await;
    for case in [
        ("done", false, false, false),
        ("canceled", false, false, false),
        ("queued", true, false, false),
        ("queued", false, true, false),
        ("queued", false, false, true),
    ] {
        verify_terminal_case(&h, &prereq, case).await;
    }
}

async fn verify_terminal_case(
    h: &EligibilityHarness,
    prereq: &str,
    (status, archived, trashed, superseded): (&str, bool, bool, bool),
) {
    let task = h.create_ticket(status, "ready", "Terminal case").await;
    h.seed_open_manifest_and_review(&task, "historical-author")
        .await;
    add_dependency(h, &task, prereq).await;
    sqlx::query(
        "UPDATE checklist.tickets SET archived=$3,trashed=$4,
          details=CASE WHEN $5 THEN details || '{\"disposition\":\"superseded\"}'::jsonb ELSE details END
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&task)
    .bind(archived)
    .bind(trashed)
    .bind(superseded)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let ctx = h.context(&h.worker_a, &task, "full").await;
    assert_empty_actions(&ctx, "none", "none");
    if !trashed {
        let records = ctx["records"].as_array().expect("historical records");
        assert!(
            records.iter().any(|row| row["record_type"] == "manifest"),
            "historical records must stay readable: {ctx}"
        );
    }
}

#[checklist_test_pg::pg_test]
async fn draft_ready_blocked_parked_and_human_assigned_match_real_guards() {
    let h = EligibilityHarness::new().await;
    let draft = verify_draft_refinement(&h).await;
    verify_ready_pickup(&h, &draft).await;
    verify_blocked(&h).await;
    verify_parked(&h).await;
    verify_human_assigned(&h).await;
}

async fn verify_draft_refinement(h: &EligibilityHarness) -> String {
    let draft = h.create_ticket("queued", "draft", "Refinable brief").await;
    let ro = h.context(&h.read_only, &draft, "summary").await;
    assert_empty_actions(&ro, "implementer", "await_draft_refinement");

    let ctx = h.context(&h.worker_a, &draft, "summary").await;
    assert_role_action(&ctx, "implementer", "refine_draft");
    let edit_args = &find_action(&ctx, "refine_draft")["arguments"];
    h.ok(&h.worker_a, "task_edit", edit_args).await;
    draft
}

async fn verify_ready_pickup(h: &EligibilityHarness, task: &str) {
    let rev_only = h.context(&h.reviewer_only, task, "summary").await;
    assert_empty_actions(&rev_only, "implementer", "await_eligible_implementer");

    let ready_ctx = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&ready_ctx, "implementer", "claim_work");
    let claim_args = &find_action(&ready_ctx, "claim_work")["arguments"];
    let claimed = h.ok(&h.worker_a, "work_claim", claim_args).await;
    assert_eq!(claimed["task"]["status_category"], "active");
}

async fn verify_blocked(h: &EligibilityHarness) {
    let prereq = h.create_ticket("queued", "ready", "Prerequisite").await;
    let dependent = h.create_ticket("queued", "ready", "Dependent").await;
    add_dependency(h, &dependent, &prereq).await;
    let blocked_ctx = h.context(&h.worker_a, &dependent, "summary").await;
    assert_empty_actions(&blocked_ctx, "coordinator", "wait_for_prerequisites");
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "work_claim",
            &json!({"project_id":PROJECT,"task_id":dependent,"expected_revision":1})
        )
        .await,
        "DEPENDENCY_UNSATISFIED"
    );

    let blocked_status = h
        .create_ticket("blocked", "ready", "Claimable blocked")
        .await;
    let blocked_ready = h.context(&h.worker_a, &blocked_status, "summary").await;
    assert_role_action(&blocked_ready, "implementer", "claim_work");
    h.ok(
        &h.worker_a,
        "work_claim",
        &find_action(&blocked_ready, "claim_work")["arguments"],
    )
    .await;
}

async fn verify_parked(h: &EligibilityHarness) {
    let parked = h.create_ticket("parked", "ready", "Parked task").await;
    let parked_ctx = h.context(&h.worker_a, &parked, "summary").await;
    assert_role_action(&parked_ctx, "coordinator", "parked");
    assert!(!has_action(&parked_ctx, "claim_work"));
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "work_claim",
            &json!({"project_id":PROJECT,"task_id":parked,"expected_revision":1})
        )
        .await,
        "INVALID_TRANSITION"
    );
    h.ok(
        &h.worker_a,
        "task_transition",
        &find_action(&parked_ctx, "queue_parked")["arguments"],
    )
    .await;
    let requeued = h.context(&h.worker_a, &parked, "summary").await;
    assert_role_action(&requeued, "implementer", "claim_work");
    assert_eq!(
        find_action(&requeued, "claim_work")["arguments"]["expected_revision"],
        2
    );
}

async fn verify_human_assigned(h: &EligibilityHarness) {
    let human = h.create_ticket("queued", "ready", "Owner work").await;
    sqlx::query(
        "UPDATE checklist.tickets SET assigned_owner=true,
          details=details || '{\"planned_assignee\":{\"kind\":\"human\"}}'
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&human)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let ctx = h.context(&h.worker_a, &human, "summary").await;
    assert_empty_actions(&ctx, "owner", "await_owner_work");
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "work_claim",
            &json!({"project_id":PROJECT,"task_id":human,"expected_revision":1})
        )
        .await,
        "POLICY_DENIED"
    );
}

async fn add_dependency(h: &EligibilityHarness, source: &str, target: &str) {
    sqlx::query(
        "INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
         VALUES($1,$2,1,$3,$4,'depends_on',true,'active')",
    )
    .bind(PROJECT)
    .bind(Uuid::new_v4().to_string())
    .bind(source)
    .bind(target)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}
