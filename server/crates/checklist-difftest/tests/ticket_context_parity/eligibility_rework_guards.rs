//! End-to-end PostgreSQL 19 verification for CL-632 Wave 1 rework findings F1
//! (returned/tokenless claim `token_verifier` guards), F4 (`review_draft_submit`
//! and `work_release` guards), and cross-workspace `work_takeover` `file_scopes`.

use super::eligibility_harness::{EligibilityHarness, assert_role_action, find_action, has_action};
use super::eligibility_membership::{claim_and_submit_decision, start_triage_with_saved_draft};
use super::eligibility_rework::{
    apply_checkpoint_active_policy, claim_new_ticket, enroll_workspace_worker,
};
use super::*;
use checklist_domain::identity::Digest;
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn returned_and_tokenless_claims_enforce_token_verifier_guards() {
    let h = EligibilityHarness::new().await;
    verify_returned_claim_before_and_after_resume(&h).await;
    verify_returned_tokenless_pending_policy_recovery(&h).await;
    verify_tokenless_non_returned_claim_recovery(&h).await;
}

async fn verify_returned_tokenless_pending_policy_recovery(h: &EligibilityHarness) {
    let task = h
        .create_ticket_kind("queued", "ready", "Returned pending policy", "question")
        .await;
    return_claim_via_evidence_missing(h, &task).await;
    apply_checkpoint_active_policy(h).await;

    let ctx = h.context(&h.worker_a, &task, "summary").await;
    assert_role_action(&ctx, "holder", "recover_claim");
    assert!(has_action(&ctx, "takeover_claim") && !has_action(&ctx, "resume_returned_claim"));
    let mut takeover = find_action(&ctx, "takeover_claim")["arguments"].clone();
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "work_claim",
            &json!({"project_id":PROJECT,"task_id":task,"expected_revision":takeover["expected_revision"]}),
        )
        .await,
        "POLICY_ACK_REQUIRED"
    );
    takeover["reason"] = json!("Recover returned claim after checkpoint_active policy");
    h.ok(&h.worker_a, "work_takeover", &takeover).await;
    assert_role_action(
        &h.context(&h.worker_a, &task, "summary").await,
        "holder",
        "checkpoint_work",
    );
}

async fn return_claim_via_evidence_missing(h: &EligibilityHarness, task: &str) -> String {
    claim_and_submit_decision(h, &h.worker_a, task).await;
    let rev_ctx = h.context(&h.worker_b, task, "summary").await;
    let rev_claim = h
        .ok(
            &h.worker_b,
            "work_claim",
            &find_action(&rev_ctx, "claim_pending_review")["arguments"],
        )
        .await;
    let mut record = find_action(
        &h.context(&h.worker_b, task, "summary").await,
        "record_review",
    )["arguments"]
        .clone();
    record["claim_token"] = rev_claim["claim_token"].clone();
    record["verdict"] = json!("evidence_missing");
    record["reason"] = json!("Need extra verification evidence");
    record["checks"] = json!([]);
    record["findings"] = json!([]);
    record["finding_resolutions"] = json!([]);
    let recorded = h.ok(&h.worker_b, "review_record", &record).await;
    recorded["implementation_return"]["attempt_id"]
        .as_str()
        .expect("returned attempt id")
        .to_owned()
}

async fn verify_returned_claim_before_and_after_resume(h: &EligibilityHarness) {
    let task = h
        .create_ticket_kind("queued", "ready", "Returned claim flow", "question")
        .await;
    let returned_id = return_claim_via_evidence_missing(h, &task).await;

    let before = h.context(&h.worker_a, &task, "summary").await;
    assert_role_action(&before, "holder", "resume_returned_claim");
    assert!(has_action(&before, "resume_returned_claim"));
    for refused in [
        "checkpoint_work",
        "submit_work",
        "release_claim",
        "takeover_claim",
    ] {
        assert!(
            !has_action(&before, refused),
            "unexpected {refused}: {before}"
        );
    }
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "work_checkpoint",
            &json!({"project_id":PROJECT,"attempt_id":returned_id,"claim_token":"a".repeat(64),"progress":"x"}),
        )
        .await,
        "STALE_CLAIM"
    );
    let resumed = h
        .ok(
            &h.worker_a,
            "work_claim",
            &find_action(&before, "resume_returned_claim")["arguments"],
        )
        .await;
    let after = h.context(&h.worker_a, &task, "summary").await;
    assert_role_action(&after, "holder", "continue_implementation");
    assert!(!has_action(&after, "resume_returned_claim"));
    assert!(has_action(&after, "checkpoint_work") && has_action(&after, "submit_work"));
    let mut cp = find_action(&after, "checkpoint_work")["arguments"].clone();
    cp["claim_token"] = resumed["claim_token"].clone();
    cp["progress"] = json!("Resumed returned implementation claim");
    h.ok(&h.worker_a, "work_checkpoint", &cp).await;
}

async fn verify_tokenless_non_returned_claim_recovery(h: &EligibilityHarness) {
    let (task, claim) = claim_new_ticket(h, &h.worker_a, "Tokenless bound").await;
    let attempt_id = claim["id"].as_str().unwrap();
    sqlx::query(
        "UPDATE checklist.attempts SET token_verifier=NULL, token_epoch=token_epoch+1
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(attempt_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();

    let ctx = h.context(&h.worker_a, &task, "summary").await;
    assert_role_action(&ctx, "holder", "recover_claim");
    assert!(has_action(&ctx, "takeover_claim"));
    assert!(!has_action(&ctx, "checkpoint_work") && !has_action(&ctx, "submit_work"));
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "work_checkpoint",
            &json!({"project_id":PROJECT,"attempt_id":attempt_id,"claim_token":claim["claim_token"],"progress":"x"}),
        )
        .await,
        "STALE_CLAIM"
    );
    let mut takeover = find_action(&ctx, "takeover_claim")["arguments"].clone();
    takeover["reason"] = json!("Recover tokenless claim");
    h.ok(&h.worker_a, "work_takeover", &takeover).await;
    assert_role_action(
        &h.context(&h.worker_a, &task, "summary").await,
        "holder",
        "continue_implementation",
    );
}

#[checklist_test_pg::pg_test]
async fn review_draft_submit_work_release_and_cross_workspace_takeover_guards() {
    let h = EligibilityHarness::new().await;
    verify_review_draft_submit_blockers(&h).await;
    verify_work_release_status_guards(&h).await;
    verify_cross_workspace_takeover_file_scopes(&h).await;
}

async fn verify_review_draft_submit_blockers(h: &EligibilityHarness) {
    let (_, task, submit_args) = start_triage_with_saved_draft(h).await;
    let attempt_id = submit_args["attempt_id"].as_str().unwrap();
    let child_id = seed_writable_child(h, &task, attempt_id).await;
    assert_draft_submit_blocked(h, &task, &submit_args, "CHILD_WRITERS_ACTIVE").await;

    sqlx::query(
        "UPDATE checklist.reservations SET released_at=clock_timestamp()
         WHERE project_id=$1 AND attempt_id=$2",
    )
    .bind(PROJECT)
    .bind(&child_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    assert!(has_action(
        &h.context(&h.worker_a, &task, "summary").await,
        "submit_review_draft"
    ));

    let exec_id = h.seed_source_execution(&task, attempt_id, "running").await;
    assert_draft_submit_blocked(h, &task, &submit_args, "SOURCE_EXECUTION_ACTIVE").await;

    sqlx::query(
        "UPDATE checklist.workflow_records SET state='finished' WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&exec_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let fresh = find_action(
        &h.context(&h.worker_a, &task, "summary").await,
        "submit_review_draft",
    )["arguments"]
        .clone();
    h.ok(&h.worker_a, "review_draft_submit", &fresh).await;
}

async fn assert_draft_submit_blocked(
    h: &EligibilityHarness,
    task: &str,
    submit_args: &Value,
    expected: &str,
) {
    assert!(!has_action(
        &h.context(&h.worker_a, task, "summary").await,
        "submit_review_draft"
    ));
    assert_eq!(
        h.error_code(&h.worker_a, "review_draft_submit", submit_args)
            .await,
        expected
    );
}

async fn seed_writable_child(h: &EligibilityHarness, task: &str, parent_id: &str) -> String {
    let child_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.attempts
           (project_id,id,revision,task_id,phase,state,parent_attempt_id,started_at,health_progress_at)
         VALUES($1,$2,1,$3,'review','active',$4,clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(&child_id)
    .bind(task)
    .bind(parent_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    seed_file_reservation(
        h,
        &child_id,
        "fleet-workspace:draft-child-storage",
        "/src/lib.rs",
    )
    .await;
    child_id
}

async fn seed_file_reservation(
    h: &EligibilityHarness,
    attempt_id: &str,
    storage: &str,
    path: &str,
) {
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(storage)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let path_hash = Digest::hash(path.as_bytes());
    sqlx::query(
        "INSERT INTO checklist.reservations
           (project_id,attempt_id,ordinal,scope_kind,permission,storage_id,canonical_path,declared_path,path_digest)
         VALUES($1,$2,0,'file','write',$3,$4,$4,$5)",
    )
    .bind(PROJECT)
    .bind(attempt_id)
    .bind(storage)
    .bind(path)
    .bind(path_hash.as_bytes())
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

async fn verify_work_release_status_guards(h: &EligibilityHarness) {
    let (impl_task, impl_claim) = claim_new_ticket(h, &h.worker_a, "Release impl").await;
    verify_release_requires_category(
        h,
        &h.worker_a,
        &impl_task,
        &impl_claim["claim_token"],
        "queued",
    )
    .await;

    let rev_task = h
        .create_ticket_kind("queued", "ready", "Release rev", "question")
        .await;
    claim_and_submit_decision(h, &h.worker_a, &rev_task).await;
    let rev_claim = h
        .ok(
            &h.worker_b,
            "work_claim",
            &find_action(
                &h.context(&h.worker_b, &rev_task, "summary").await,
                "claim_pending_review",
            )["arguments"],
        )
        .await;
    verify_release_requires_category(
        h,
        &h.worker_b,
        &rev_task,
        &rev_claim["claim_token"],
        "review",
    )
    .await;
}

async fn verify_release_requires_category(
    h: &EligibilityHarness,
    caller: &checklist_store_identity::Credentials,
    task: &str,
    token: &Value,
    category: &str,
) {
    let mut rel =
        find_action(&h.context(caller, task, "summary").await, "release_claim")["arguments"]
            .clone();
    rel["claim_token"] = token.clone();
    rel["reason"] = json!(format!("Releasing {category} claim"));
    set_status_retired(h, category, true).await;
    assert!(!has_action(
        &h.context(caller, task, "summary").await,
        "release_claim"
    ));
    assert_eq!(
        h.error_code(caller, "work_release", &rel).await,
        "INVALID_TRANSITION"
    );
    set_status_retired(h, category, false).await;
    assert!(has_action(
        &h.context(caller, task, "summary").await,
        "release_claim"
    ));
    h.ok(caller, "work_release", &rel).await;
}

async fn verify_cross_workspace_takeover_file_scopes(h: &EligibilityHarness) {
    let (task, claim) = claim_new_ticket(h, &h.worker_a, "Cross workspace").await;
    seed_file_reservation(
        h,
        claim["id"].as_str().unwrap(),
        "fleet-workspace:cross-ws-storage",
        "/src/main.rs",
    )
    .await;

    let other_ws_worker = enroll_workspace_worker(
        h,
        "elig-cross-machine",
        "elig-cross-ws",
        PROJECT,
        "mac_host",
        false,
    )
    .await;
    let ctx = h.context(&other_ws_worker, &task, "summary").await;
    let mut suggested = find_action(&ctx, "takeover_claim")["arguments"].clone();
    assert_eq!(suggested["file_scopes"], json!([]));
    suggested["reason"] = json!("Take over from another workspace");

    let mut without_scopes = suggested.clone();
    without_scopes
        .as_object_mut()
        .unwrap()
        .remove("file_scopes");
    assert_eq!(
        h.error_code(&other_ws_worker, "work_takeover", &without_scopes)
            .await,
        "FILE_ACCESS_REQUIRED"
    );
    h.ok(&other_ws_worker, "work_takeover", &suggested).await;
}

async fn set_status_retired(h: &EligibilityHarness, category: &str, retired: bool) {
    sqlx::query("UPDATE checklist.statuses SET retired=$3 WHERE project_id=$1 AND category=$2")
        .bind(PROJECT)
        .bind(category)
        .bind(retired)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
}
