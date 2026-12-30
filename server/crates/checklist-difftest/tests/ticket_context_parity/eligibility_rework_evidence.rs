//! End-to-end PostgreSQL 19 verification for CL-632 Wave 1 rework finding F3
//! (`kind = "source"` and release-set member evidence guards) plus multi-member
//! release-set `direction_cursors`.

use super::eligibility_harness::{EligibilityHarness, assert_role_action, find_action, has_action};
use super::eligibility_membership::pass_into_release_hold;
use super::*;
use checklist_domain::identity::Digest;
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn source_manifest_and_release_set_member_evidence_match_check_target() {
    let h = EligibilityHarness::new().await;
    verify_imported_source_manifest_guards(&h).await;
    verify_archive_source_manifest_guards(&h).await;
    verify_release_set_member_evidence_and_cursors(&h).await;
}

async fn verify_imported_source_manifest_guards(h: &EligibilityHarness) {
    let task = h.create_ticket("queued", "ready", "Imported source").await;
    let attempt_id = Uuid::new_v4().to_string();
    let capture_id = Uuid::new_v4().to_string();
    let sha = Digest::hash(b"imported-source-tree").to_string();
    let source_record = json!({"capture_id": capture_id, "sha256": sha, "commit": "abc123"});
    let evidence = json!({"kind": "source", "artifact_refs": [], "source_capture": source_record});
    let claim_args =
        seed_and_expect_claimable_source(h, &task, &attempt_id, &capture_id, &evidence).await;

    set_capture_state_and_commit(h, &capture_id, "pending", None).await;
    assert_source_claim_stale(h, &task, &claim_args).await;

    set_capture_state_and_commit(h, &capture_id, "verified", Some("mutated")).await;
    assert_source_claim_stale(h, &task, &claim_args).await;

    set_capture_state_and_commit(h, &capture_id, "verified", Some("abc123")).await;
    assert!(has_action(
        &h.context(&h.worker_b, &task, "summary").await,
        "claim_pending_review"
    ));
    h.ok(&h.worker_b, "work_claim", &claim_args).await;
}

async fn set_capture_state_and_commit(
    h: &EligibilityHarness,
    capture_id: &str,
    state: &str,
    commit: Option<&str>,
) {
    let patch = commit.map_or_else(|| json!({}), |c| json!({"commit": c}));
    sqlx::query(
        "UPDATE checklist.workflow_records
         SET state=$3, details=details || $4::jsonb
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(capture_id)
    .bind(state)
    .bind(patch)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

async fn assert_source_claim_stale(h: &EligibilityHarness, task: &str, claim_args: &Value) {
    assert!(!has_action(
        &h.context(&h.worker_b, task, "summary").await,
        "claim_pending_review"
    ));
    assert_eq!(
        h.error_code(&h.worker_b, "work_claim", claim_args).await,
        "EVIDENCE_STALE"
    );
}

async fn verify_archive_source_manifest_guards(h: &EligibilityHarness) {
    let task = h.create_ticket("queued", "ready", "Archive source").await;
    let attempt_id = Uuid::new_v4().to_string();
    let capture_id = Uuid::new_v4().to_string();
    let att_id = Uuid::new_v4().to_string();
    let obj_id = Uuid::new_v4();
    let bytes = b"source archive payload";
    let digest = Digest::hash(bytes);
    seed_managed_object_attachment(h, &task, obj_id, &att_id, "source_capture", bytes).await;
    let source_record = json!({
        "capture_id": capture_id,
        "format": "checklist-source/1",
        "sha256": digest.to_string(),
        "bytes": bytes.len(),
        "archive_object_id": obj_id.to_string(),
        "archive_object_version": 1,
        "archive_sha256": digest.to_string(),
        "archive_attachment_id": att_id,
    });
    let evidence = json!({"kind": "source", "artifact_refs": [], "source_capture": source_record});
    let claim_args =
        seed_and_expect_claimable_source(h, &task, &attempt_id, &capture_id, &evidence).await;
    verify_archive_invalidation(h, &task, &att_id, obj_id, &claim_args).await;
}

async fn seed_and_expect_claimable_source(
    h: &EligibilityHarness,
    task: &str,
    attempt_id: &str,
    capture_id: &str,
    evidence: &Value,
) -> Value {
    seed_source_capture_attempt(h, task, attempt_id, capture_id, evidence).await;
    seed_source_manifest_request(h, task, attempt_id, evidence).await;
    let valid = h.context(&h.worker_b, task, "summary").await;
    assert_role_action(&valid, "reviewer", "claim_pending_review");
    find_action(&valid, "claim_pending_review")["arguments"].clone()
}

async fn verify_archive_invalidation(
    h: &EligibilityHarness,
    task: &str,
    att_id: &str,
    obj_id: Uuid,
    claim_args: &Value,
) {
    sqlx::query("UPDATE checklist.attachments SET unlinked=true WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(att_id)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    assert_source_claim_stale(h, task, claim_args).await;

    sqlx::query("UPDATE checklist.attachments SET unlinked=false WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(att_id)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.object_removal_intents
           (id,object_id,live_revision,live_locator,trash_locator,state,admitted_at)
         VALUES($1,$2,1,'{}','{}','admitted',clock_timestamp())",
    )
    .bind(Uuid::new_v4())
    .bind(obj_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    assert_source_claim_stale(h, task, claim_args).await;

    sqlx::query("DELETE FROM checklist.object_removal_intents WHERE object_id=$1")
        .bind(obj_id)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    assert!(has_action(
        &h.context(&h.worker_b, task, "summary").await,
        "claim_pending_review"
    ));
}

async fn verify_release_set_member_evidence_and_cursors(h: &EligibilityHarness) {
    let (t1, t2, m2_id, orig_digest, orig_details) = seed_release_set_pair(h).await;
    let ready = h.context(&h.worker_a, &t1, "summary").await;
    assert_role_action(&ready, "coordinator", "complete_release_set");
    let complete_args = find_action(&ready, "complete_release_set")["arguments"].clone();
    assert_eq!(
        complete_args["direction_cursors"][&t1],
        ready["direction_cursor"]
    );

    let bad_digest = Digest::hash(b"tampered-release-manifest");
    update_manifest(h, &m2_id, bad_digest.as_bytes(), &orig_details).await;
    assert_release_set_blocked(h, &t1, &complete_args).await;

    verify_release_member_artifact_unlink(h, &t1, &t2, &m2_id, &orig_details, &complete_args).await;
    update_manifest(h, &m2_id, &orig_digest, &orig_details).await;
    // Answered human_approval verification leaves JSONB null at active_verification_request_id.
    sqlx::query(
        "UPDATE checklist.tickets
         SET details=jsonb_set(details, '{active_verification_request_id}', 'null'::jsonb, true)
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&t2)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    assert_role_action(
        &h.context(&h.worker_a, &t1, "summary").await,
        "coordinator",
        "complete_release_set",
    );
    complete_release_pair(h, &t1, &t2).await;
}

async fn seed_release_set_pair(h: &EligibilityHarness) -> (String, String, String, Vec<u8>, Value) {
    sqlx::query(
        "UPDATE checklist.projects
         SET details=details || '{\"brief\":\"Release brief\",\"brief_revision\":1}'::jsonb
         WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let t1 = h
        .create_ticket_kind("queued", "ready", "Rel 1", "question")
        .await;
    let t2 = h
        .create_ticket_kind("queued", "ready", "Rel 2", "question")
        .await;
    pass_into_release_hold(h, &t1, "rel-ev").await;
    pass_into_release_hold(h, &t2, "rel-ev").await;
    let (m2_id, orig_digest, orig_details): (String, Vec<u8>, Value) = sqlx::query_as(
        "SELECT m.id::text, m.digest, m.details FROM checklist.tickets t
         JOIN checklist.manifests m ON m.project_id=t.project_id AND m.id=t.current_manifest_id
         WHERE t.project_id=$1 AND t.id=$2",
    )
    .bind(PROJECT)
    .bind(&t2)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    (t1, t2, m2_id, orig_digest, orig_details)
}

async fn assert_release_set_blocked(h: &EligibilityHarness, t1: &str, complete_args: &Value) {
    assert_role_action(
        &h.context(&h.worker_a, t1, "summary").await,
        "coordinator",
        "await_release_set",
    );
    assert_eq!(
        h.error_code(&h.worker_a, "release_set_complete", complete_args)
            .await,
        "RELEASE_SET_NOT_READY"
    );
}

async fn complete_release_pair(h: &EligibilityHarness, t1: &str, t2: &str) {
    let t2_ctx = h.context(&h.worker_a, t2, "summary").await;
    let mut final_args = find_action(
        &h.context(&h.worker_a, t1, "summary").await,
        "complete_release_set",
    )["arguments"]
        .clone();
    final_args["direction_cursors"][t2] = t2_ctx["direction_cursor"].clone();
    h.ok(&h.worker_a, "release_set_complete", &final_args).await;
}

async fn verify_release_member_artifact_unlink(
    h: &EligibilityHarness,
    t1: &str,
    t2: &str,
    m2_id: &str,
    orig_details: &Value,
    complete_args: &Value,
) {
    let att_id = Uuid::new_v4().to_string();
    let obj_id = Uuid::new_v4();
    let bytes = b"release artifact";
    let art_sha = Digest::hash(bytes).to_string();
    seed_managed_object_attachment(h, t2, obj_id, &att_id, "attachment", bytes).await;
    let art_evidence = json!({
        "kind": "artifact",
        "artifact_refs": [{"artifact_id": att_id, "sha256": art_sha}],
    });
    let art_digest = Digest::canonical(&art_evidence).unwrap();
    let mut art_details = orig_details.clone();
    art_details["evidence"] = art_evidence;
    update_manifest(h, m2_id, art_digest.as_bytes(), &art_details).await;
    assert!(has_action(
        &h.context(&h.worker_a, t1, "summary").await,
        "complete_release_set"
    ));

    sqlx::query("UPDATE checklist.attachments SET unlinked=true WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(&att_id)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    assert_release_set_blocked(h, t1, complete_args).await;
}

async fn update_manifest(h: &EligibilityHarness, id: &str, digest: &[u8], details: &Value) {
    sqlx::query(
        "UPDATE checklist.manifests SET digest=$3, details=$4 WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .bind(digest)
    .bind(details)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

async fn seed_source_capture_attempt(
    h: &EligibilityHarness,
    task: &str,
    attempt_id: &str,
    capture_id: &str,
    evidence: &Value,
) {
    let mut cap_details = evidence["source_capture"].clone();
    cap_details.as_object_mut().unwrap().remove("capture_id");
    sqlx::query(
        "INSERT INTO checklist.attempts
           (project_id,id,revision,task_id,phase,state,principal,started_at,ended_at,health_progress_at)
         VALUES($1,$2,1,$3,'implementation','submitted','historical-author',
                clock_timestamp(),clock_timestamp(),clock_timestamp())",
    )
    .bind(PROJECT)
    .bind(attempt_id)
    .bind(task)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workflow_records
           (project_id,id,task_id,family,revision,parent_id,state,created_at,details)
         VALUES($1,$2,$3,'source_capture',1,$4,'verified',clock_timestamp(),$5)",
    )
    .bind(PROJECT)
    .bind(capture_id)
    .bind(task)
    .bind(attempt_id)
    .bind(cap_details)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

async fn seed_source_manifest_request(
    h: &EligibilityHarness,
    task: &str,
    attempt_id: &str,
    evidence: &Value,
) {
    let manifest_id = Uuid::new_v4().to_string();
    let digest = Digest::canonical(evidence).unwrap();
    sqlx::query(
        "INSERT INTO checklist.manifests
           (project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at,details)
         VALUES($1,$2,1,$3,$4,$5,1,clock_timestamp(),$6)",
    )
    .bind(PROJECT)
    .bind(&manifest_id)
    .bind(task)
    .bind(attempt_id)
    .bind(digest.as_bytes())
    .bind(json!({
        "evidence": evidence, "required_gates": ["review"],
        "author_principal": "historical-author", "author_session_id": "historical-author",
    }))
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    h.attach_manifest_and_queue_review(task, &manifest_id).await;
}

async fn seed_managed_object_attachment(
    h: &EligibilityHarness,
    task: &str,
    obj_id: Uuid,
    att_id: &str,
    kind: &str,
    bytes: &[u8],
) {
    let digest = Digest::hash(bytes);
    sqlx::query(
        "INSERT INTO checklist.objects
           (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
            object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,$2,$3,$4,1,1,'managed',$5,'Evidence',$6,$7,'available',
                clock_timestamp(),clock_timestamp())",
    )
    .bind(obj_id)
    .bind(PROJECT)
    .bind(task)
    .bind(kind)
    .bind(format!("ev-{obj_id}"))
    .bind(bytes.len() as i64)
    .bind(digest.as_bytes())
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.attachments
           (project_id,id,revision,task_id,name,mode,availability,sha256,size,created_at,details)
         VALUES($1,$2,1,$3,'Evidence','managed','available',$4,$5,clock_timestamp(),'{}')",
    )
    .bind(PROJECT)
    .bind(att_id)
    .bind(task)
    .bind(digest.as_bytes())
    .bind(bytes.len() as i64)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    h.link_original_attachment_object(obj_id, att_id, task)
        .await;
}
