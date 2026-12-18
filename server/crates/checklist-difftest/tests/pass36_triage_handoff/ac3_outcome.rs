//! AC 3 (outcome & evidence): Compare final `triage_outcome` (full + delta) against every
//! individual ticket state, verify downstream unblocking of T5, and verify separate
//! contributor and reviewer evidence/verdict preservation.

use super::ac3_rework::ReviewedState;
use super::bootstrap::{TASK_T1, TASK_T2, TASK_T3, TASK_T4, TASK_T5, TRIAGE_MAIN};
use super::env::{Env, PROJECT, Value, find_task_row, json};

pub(crate) async fn run(env: &Env, rev: ReviewedState) {
    let final_out = verify_final_outcome(env, &rev).await;
    verify_rework_delta(env, &rev).await;
    compare_outcome_against_every_ticket(env, &final_out).await;
    verify_downstream_t5_unblocked_and_claimable(env).await;
    verify_t1_provenance(env, &rev).await;
    verify_t2_provenance(env, &rev).await;
}

async fn verify_final_outcome(env: &Env, rev: &ReviewedState) -> Value {
    let out = env
        .ok(
            &env.team.coord_b,
            "triage_outcome",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN}),
        )
        .await;
    assert_eq!(out["read_only"], true);
    assert_eq!(out["verdicts_manufactured"], 0);
    assert_eq!(out["completions_performed"], 0);
    assert_eq!(out["summary"]["done"], 2, "{out}");
    assert_eq!(out["summary"]["returned_for_implementation"], 0, "{out}");
    assert_eq!(out["summary"]["waiting_for_review"], 0, "{out}");
    assert_eq!(out["summary"]["blocked"], 0, "T5 is now unblocked: {out}");
    assert_carried_and_unblocked(&out, env, rev);
    out
}

fn assert_carried_and_unblocked(out: &Value, env: &Env, rev: &ReviewedState) {
    let t2_entry = find_task_row(&out["buckets"]["done"], TASK_T2);
    assert_eq!(t2_entry["target"]["manifest_id"], rev.t2_manifest_2);
    let carried = t2_entry["carried_checks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| {
            c["producer"] == env.team.worker_b2.issuer_id
                && c["target"] == rev.t2_manifest_1
                && c["sha256"] == rev.t2_check_a_art.1
        });
    assert!(
        carried,
        "T2 outcome must preserve carried check metadata: {t2_entry}"
    );
    let eligible = out["newly_eligible_work"].as_array().unwrap();
    let has_t5 = eligible
        .iter()
        .any(|e| e["kind"] == "unblocked_dependent" && e["task_id"] == TASK_T5);
    let has_t4 = eligible
        .iter()
        .any(|e| e["kind"] == "released_wait" && e["task_id"] == TASK_T4);
    assert!(
        has_t5 && has_t4,
        "T5 unblocked + T4 released wait expected: {out}"
    );
    let unnotified = out["outstanding_notices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["kind"] == "unnotified_released_wait");
    assert!(!unnotified, "all released waits were notified: {out}");
}

async fn verify_rework_delta(env: &Env, rev: &ReviewedState) {
    let delta = env
        .ok(
            &env.team.coord_b,
            "triage_outcome",
            json!({
                "project_id": PROJECT, "triage_id": TRIAGE_MAIN,
                "since_cursor": rev.cursor_after_partial, "changed_only": true
            }),
        )
        .await;
    let changed = delta["changed_since_cursor"]["changed_task_ids"]
        .as_array()
        .unwrap();
    assert!(
        changed.iter().any(|id| id == TASK_T2),
        "T2 changed during rework: {delta}"
    );
    assert!(
        !changed.iter().any(|id| id == TASK_T1),
        "T1 completed independently and must stay unchanged in rework delta: {delta}"
    );
}

async fn compare_outcome_against_every_ticket(env: &Env, out: &Value) {
    let tickets = out["tickets"].as_array().unwrap();
    assert_eq!(tickets.len(), 5, "all 5 Triage members must appear: {out}");
    for (tid, expected_cat, expected_bucket) in [
        (TASK_T1, "done", "done"),
        (TASK_T2, "done", "done"),
        (TASK_T3, "queued", "not_run"),
        (TASK_T4, "active", "not_run"),
        (TASK_T5, "queued", "not_run"),
    ] {
        let individual = env
            .ok(
                &env.team.coord_b,
                "task_get",
                json!({"project_id": PROJECT, "task_id": tid}),
            )
            .await;
        assert_eq!(
            individual["status_category"], expected_cat,
            "{tid}: {individual}"
        );
        let from_outcome = find_task_row(&out["tickets"], tid);
        assert_eq!(
            from_outcome["status_category"],
            individual["status_category"]
        );
        let in_bucket = out["buckets"][expected_bucket]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["task_id"] == tid);
        assert!(in_bucket, "{tid} missing from {expected_bucket}: {out}");
    }
}

async fn verify_downstream_t5_unblocked_and_claimable(env: &Env) {
    let ctx = env
        .ok(
            &env.team.worker_a,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_T5}),
        )
        .await;
    assert_eq!(ctx["task"]["prerequisites_satisfied"], true, "{ctx}");
    assert_eq!(ctx["task"]["pickup_eligible"], true, "{ctx}");
    let claimable = ctx["allowed_actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["method"] == "work_claim");
    assert!(claimable, "T5 must now allow work_claim: {ctx}");
}

async fn verify_t1_provenance(env: &Env, rev: &ReviewedState) {
    let atts = env
        .ok(
            &env.team.coord_b,
            "attachment_list",
            json!({"project_id": PROJECT, "task_id": TASK_T1}),
        )
        .await["attachments"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        atts.iter()
            .any(|a| a["id"] == rev.t1_impl_art.0 && a["sha256"] == rev.t1_impl_art.1)
    );
    assert!(
        atts.iter()
            .any(|a| a["id"] == rev.t1_rev_art.0 && a["sha256"] == rev.t1_rev_art.1)
    );
    assert_ne!(rev.t1_impl_art.0, rev.t1_rev_art.0);

    let (impl_sessions, rev_sessions) = load_attempt_sessions(env, TASK_T1).await;
    assert!(impl_sessions.contains(&env.team.worker_a.issuer_id));
    assert_eq!(rev_sessions, vec![env.team.reviewer_r.issuer_id.clone()]);
    assert!(!impl_sessions.contains(&env.team.reviewer_r.issuer_id));
    let verdicts = load_verdicts(env, TASK_T1).await;
    assert_eq!(
        verdicts,
        vec![(
            rev.t1_manifest.clone(),
            "pass".to_owned(),
            env.team.reviewer_r.issuer_id.clone()
        )]
    );
}

async fn verify_t2_provenance(env: &Env, rev: &ReviewedState) {
    let atts = env
        .ok(
            &env.team.coord_b,
            "attachment_list",
            json!({"project_id": PROJECT, "task_id": TASK_T2}),
        )
        .await["attachments"]
        .as_array()
        .unwrap()
        .clone();
    for (id, sha) in [
        &rev.t2_check_a_art,
        &rev.t2_check_b1_art,
        &rev.t2_check_b2_art,
        &rev.t2_rev1_art,
        &rev.t2_rev2_art,
    ] {
        assert!(
            atts.iter().any(|a| a["id"] == *id && a["sha256"] == *sha),
            "missing preserved attachment {id} on T2: {atts:?}"
        );
    }
    let (impl_sessions, rev_sessions) = load_attempt_sessions(env, TASK_T2).await;
    assert!(impl_sessions.contains(&env.team.worker_b.issuer_id));
    assert!(impl_sessions.contains(&env.team.worker_b2.issuer_id));
    assert!(!impl_sessions.contains(&env.team.reviewer_r.issuer_id));
    assert!(!rev_sessions.is_empty());
    assert!(
        rev_sessions
            .iter()
            .all(|s| s == &env.team.reviewer_r.issuer_id)
    );
    let verdicts = load_verdicts(env, TASK_T2).await;
    assert_eq!(
        verdicts.len(),
        2,
        "both round-1 reject and round-2 pass must be retained"
    );
    assert!(verdicts.contains(&(
        rev.t2_manifest_1.clone(),
        "reject".to_owned(),
        env.team.reviewer_r.issuer_id.clone()
    )));
    assert!(verdicts.contains(&(
        rev.t2_manifest_2.clone(),
        "pass".to_owned(),
        env.team.reviewer_r.issuer_id.clone()
    )));
}

async fn load_attempt_sessions(env: &Env, task_id: &str) -> (Vec<String>, Vec<String>) {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT phase, session_id::text FROM checklist.attempts
         WHERE project_id=$1 AND task_id=$2 AND session_id IS NOT NULL
         ORDER BY id ASC",
    )
    .bind(PROJECT)
    .bind(task_id)
    .fetch_all(&env.fixture.pool)
    .await
    .unwrap();
    let impl_s = rows
        .iter()
        .filter(|(p, _)| p == "implementation")
        .map(|(_, s)| s.clone())
        .collect();
    let rev_s = rows
        .iter()
        .filter(|(p, _)| p == "review")
        .map(|(_, s)| s.clone())
        .collect();
    (impl_s, rev_s)
}

async fn load_verdicts(env: &Env, task_id: &str) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT manifest_id::text, verdict, actor::text
         FROM checklist.reviews
         WHERE project_id=$1 AND task_id=$2
         ORDER BY created_at ASC, id ASC",
    )
    .bind(PROJECT)
    .bind(task_id)
    .fetch_all(&env.fixture.pool)
    .await
    .unwrap()
}
