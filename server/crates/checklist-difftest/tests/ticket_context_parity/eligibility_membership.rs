//! End-to-end PostgreSQL 19 verification for changed Triage and release-set
//! membership plus shared decision submission / review assessment helpers.

use super::eligibility_harness::{EligibilityHarness, assert_role_action, find_action, has_action};
use super::*;
use checklist_domain::identity::Digest;
use uuid::Uuid;

pub(super) struct SubmittedTarget {
    pub(super) manifest_id: String,
    pub(super) request_id: String,
}

#[tokio::test]
async fn changed_triage_and_release_set_membership_updates_suggestions() {
    let h = EligibilityHarness::new().await;
    let (triage_id, task, submit_args) = start_triage_with_saved_draft(&h).await;
    verify_triage_removal_and_readd(&h, &triage_id, &task, &submit_args).await;
    verify_release_set_membership(&h).await;
}

async fn start_triage_with_saved_draft(h: &EligibilityHarness) -> (String, String, Value) {
    let task = h
        .create_ticket_kind("queued", "ready", "Draft submit flow", "question")
        .await;
    let triage = h
        .ok(
            &h.worker_a,
            "triage_orchestrate",
            &json!({"project_id":PROJECT,"action":"start","name":"Draft triage"}),
        )
        .await;
    let triage_id = triage["id"].as_str().expect("triage id").to_owned();
    let submitted = claim_and_submit_decision(h, &h.worker_a, &task).await;
    save_pass_draft(h, &task, &submitted).await;

    let in_triage = h.context(&h.worker_a, &task, "summary").await;
    assert_role_action(&in_triage, "coordinator", "submit_review_draft");
    let submit_args = find_action(&in_triage, "submit_review_draft")["arguments"].clone();
    (triage_id, task, submit_args)
}

async fn verify_triage_removal_and_readd(
    h: &EligibilityHarness,
    triage_id: &str,
    task: &str,
    submit_args: &Value,
) {
    update_triage_membership(h, triage_id, task, "remove").await;
    let removed = h.context(&h.worker_a, task, "summary").await;
    assert!(!has_action(&removed, "submit_review_draft"));
    assert_eq!(
        h.error_code(&h.worker_a, "review_draft_submit", submit_args)
            .await,
        "FORBIDDEN"
    );

    update_triage_membership(h, triage_id, task, "add").await;
    let readded = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&readded, "coordinator", "submit_review_draft");
    let fresh_args = find_action(&readded, "submit_review_draft")["arguments"].clone();
    h.ok(&h.worker_a, "review_draft_submit", &fresh_args).await;
}

async fn save_pass_draft(h: &EligibilityHarness, task: &str, submitted: &SubmittedTarget) {
    let claim_args = find_action(
        &h.context(&h.worker_b, task, "summary").await,
        "claim_pending_review",
    )["arguments"]
        .clone();
    let review_claim = h.ok(&h.worker_b, "work_claim", &claim_args).await;
    let assessment = pass_assessment(
        h,
        &h.worker_b,
        task,
        submitted,
        review_claim["id"].as_str().unwrap(),
    )
    .await;
    h.ok(
        &h.worker_b,
        "review_draft_save",
        &json!({
            "project_id": PROJECT, "task_id": task,
            "attempt_id": review_claim["id"], "claim_token": review_claim["claim_token"],
            "review_request_id": submitted.request_id,
            "target_manifest_id": submitted.manifest_id,
            "gate": "review", "verdict": "pass",
            "checks": [], "findings": [], "finding_resolutions": [],
            "review_assessment": assessment,
        }),
    )
    .await;
}

async fn update_triage_membership(
    h: &EligibilityHarness,
    triage_id: &str,
    task: &str,
    action: &str,
) {
    let triage_rev: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    h.ok(
        &h.worker_a,
        "group_membership",
        &json!({
            "project_id": PROJECT, "group_id": triage_id, "task_id": task,
            "action": action, "expected_revision": triage_rev,
        }),
    )
    .await;
}

async fn verify_release_set_membership(h: &EligibilityHarness) {
    let t1 = h
        .create_ticket_kind("queued", "ready", "Release member 1", "question")
        .await;
    let t2 = h
        .create_ticket_kind("queued", "ready", "Release member 2", "question")
        .await;
    pass_into_release_hold(h, &t1, "rel-1").await;

    let solo = h.context(&h.worker_a, &t1, "summary").await;
    assert_role_action(&solo, "coordinator", "complete_release_set");
    assert!(has_action(&solo, "complete_release_set"));

    sqlx::query(
        "UPDATE checklist.tickets SET details=details || '{\"release_hold\":{\"release_set\":\"rel-1\",\"manifest_id\":\"missing\"}}'
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&t2)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let blocked = h.context(&h.worker_a, &t1, "summary").await;
    assert_role_action(&blocked, "coordinator", "await_release_set");
    assert!(!has_action(&blocked, "complete_release_set"));
    complete_second_release_member(h, &t1, &t2).await;
}

async fn complete_second_release_member(h: &EligibilityHarness, t1: &str, t2: &str) {
    sqlx::query(
        "UPDATE checklist.tickets SET details=details-'release_hold' WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(t2)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    pass_into_release_hold(h, t2, "rel-1").await;

    let ready = h.context(&h.worker_a, t1, "summary").await;
    assert_role_action(&ready, "coordinator", "complete_release_set");
    let args = find_action(&ready, "complete_release_set")["arguments"].clone();
    assert_eq!(
        args["expected_task_revisions"].as_object().unwrap().len(),
        2
    );
    h.ok(&h.worker_a, "release_set_complete", &args).await;
}

pub(super) async fn claim_and_submit_decision(
    h: &EligibilityHarness,
    worker: &checklist_store_identity::Credentials,
    task: &str,
) -> SubmittedTarget {
    let ctx = h.context(worker, task, "summary").await;
    let claim = h
        .ok(
            worker,
            "work_claim",
            &find_action(&ctx, "claim_work")["arguments"],
        )
        .await;
    let decision_text = "Verified implementation decision";
    let decision_sha = Digest::hash(decision_text.as_bytes()).to_string();
    let post = h.context(worker, task, "summary").await;
    let mut submit = find_action(&post, "submit_work")["arguments"].clone();
    submit["claim_token"] = claim["claim_token"].clone();
    submit["evidence_manifest"] = json!({
        "kind": "decision",
        "artifact_refs": [],
        "checks": [{"name": "unit", "result": "passed"}],
        "decision": {"text": decision_text, "sha256": decision_sha},
    });
    submit["acceptance_evidence"] = json!([]);
    let out = h.ok(worker, "work_submit", &submit).await;
    SubmittedTarget {
        manifest_id: out["manifest_id"].as_str().unwrap().to_owned(),
        request_id: out["review_request_ids"][0].as_str().unwrap().to_owned(),
    }
}

async fn pass_into_release_hold(h: &EligibilityHarness, task: &str, release_set: &str) {
    let submitted = claim_and_submit_decision(h, &h.worker_a, task).await;
    let review_ctx = h.context(&h.worker_b, task, "summary").await;
    let claim = h
        .ok(
            &h.worker_b,
            "work_claim",
            &find_action(&review_ctx, "claim_pending_review")["arguments"],
        )
        .await;
    let assessment = pass_assessment(
        h,
        &h.worker_b,
        task,
        &submitted,
        claim["id"].as_str().unwrap(),
    )
    .await;
    let post = h.context(&h.worker_b, task, "summary").await;
    let mut record = find_action(&post, "record_review")["arguments"].clone();
    record["claim_token"] = claim["claim_token"].clone();
    record["verdict"] = json!("pass");
    record["checks"] = json!([]);
    record["findings"] = json!([]);
    record["finding_resolutions"] = json!([]);
    record["review_assessment"] = assessment;
    record["release_set"] = json!(release_set);
    record["hold_reason"] = json!("Hold for release set");
    h.ok(&h.worker_b, "review_record", &record).await;
}

pub(super) async fn pass_assessment(
    h: &EligibilityHarness,
    reviewer: &checklist_store_identity::Credentials,
    task: &str,
    submitted: &SubmittedTarget,
    attempt_id: &str,
) -> Value {
    let review_ref = seed_reviewer_evidence(h, reviewer, task, submitted, attempt_id).await;
    let mut url = h.url.join("v1/queries/review_context").unwrap();
    url.query_pairs_mut()
        .append_pair("project_id", PROJECT)
        .append_pair("task_id", task)
        .append_pair("review_request_id", &submitted.request_id)
        .append_pair("target_manifest_id", &submitted.manifest_id)
        .append_pair("gate", "review");
    let response = h
        .client
        .get(url)
        .bearer_auth(&reviewer.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    let contract = &body["data"]["review_contract"];
    json!({
        "contract_sha256": contract["sha256"],
        "target_manifest_id": submitted.manifest_id,
        "acceptance": requirement_rows(contract, "acceptance", &review_ref),
        "project_requirements": requirement_rows(contract, "project_requirements", &review_ref),
        "evidence_refs": [&review_ref],
        "instruction_coverage": contract["project_instruction_refs"],
        "all_applicable_project_requirements_assessed": true,
        "additional_requirements": [],
    })
}

fn requirement_rows(contract: &Value, key: &str, review_ref: &Value) -> Vec<Value> {
    contract[key]
        .as_array()
        .into_iter()
        .flatten()
        .map(|req| {
            json!({
                "requirement_id": req["id"],
                "result": "pass",
                "evidence_refs": [review_ref],
                "rationale": "Verified in test",
            })
        })
        .collect()
}

async fn seed_reviewer_evidence(
    h: &EligibilityHarness,
    reviewer: &checklist_store_identity::Credentials,
    task: &str,
    submitted: &SubmittedTarget,
    attempt_id: &str,
) -> Value {
    let att_id = Uuid::new_v4().to_string();
    let obj_id = Uuid::new_v4();
    let bytes = b"Independent review report";
    let digest = Digest::hash(bytes);
    let principal: String =
        sqlx::query_scalar("SELECT principal::text FROM checklist.sessions WHERE id=$1")
            .bind(&reviewer.issuer_id)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
    insert_review_object(h, task, obj_id, bytes.len() as i64, &digest).await;
    sqlx::query(
        "INSERT INTO checklist.attachments
          (project_id,id,revision,task_id,name,mode,availability,sha256,size,created_at,details)
         VALUES($1,$2,1,$3,'Review report','managed','available',$4,$5,clock_timestamp(),$6)",
    )
    .bind(PROJECT)
    .bind(&att_id)
    .bind(task)
    .bind(digest.as_bytes())
    .bind(bytes.len() as i64)
    .bind(json!({
        "evidence_class": "reviewer_report", "target_manifest_id": submitted.manifest_id,
        "review_attempt_id": attempt_id, "author": principal,
        "author_session_id": reviewer.issuer_id, "review_object_id": obj_id.to_string(),
    }))
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_references
          (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES($1,'attachment',$2,'original',$3,$4,true)",
    )
    .bind(obj_id)
    .bind(&att_id)
    .bind(PROJECT)
    .bind(task)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    json!({"artifact_id": att_id, "sha256": digest.to_string()})
}

async fn insert_review_object(
    h: &EligibilityHarness,
    task: &str,
    obj_id: Uuid,
    size: i64,
    digest: &Digest,
) {
    sqlx::query(
        "INSERT INTO checklist.objects
          (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
           object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,$2,$3,'attachment',1,1,'managed',$4,'Review report',$5,$6,'available',
           clock_timestamp(),clock_timestamp())",
    )
    .bind(obj_id)
    .bind(PROJECT)
    .bind(task)
    .bind(format!("review-report-{obj_id}"))
    .bind(size)
    .bind(digest.as_bytes())
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}
