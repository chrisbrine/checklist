//! End-to-end PG 19 + MCP tests for CL-326 (compact closeout obligations on Done and Canceled).

use super::harness::*;

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (man1, rr1) = verify_non_closing_omits_closeout(env, mcp_a).await;
    let sess_ids = seed_closeout_obligations_and_sessions(env, mcp_a, mcp_b).await;
    verify_done_closeout_and_failed_archive_note(env, mcp_a, (&man1, &rr1), &sess_ids).await;
    verify_task_complete_and_canceled_closeout(env, mcp_a, mcp_b).await;
}

struct SessionCohort {
    ticket_only: String,
    uncertain: String,
}

async fn verify_non_closing_omits_closeout(env: &Pass34Env, mcp_a: &mut Mcp) -> (String, String) {
    let q_ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    assert!(q_ctx.get("closeout").is_none(), "Queued ticket must omit closeout");

    let blk = env.ok(mcp_a, "task_transition", json!({
        "project_id": PROJECT, "task_id": TASK_1, "action": "block",
        "expected_revision": q_ctx["task"]["revision"], "reason": "Temporary block"
    })).await["data"].clone();
    assert!(blk.get("closeout").is_none(), "Blocked transition must omit closeout");
    env.ok(mcp_a, "task_transition", json!({
        "project_id": PROJECT, "task_id": TASK_1, "action": "queue",
        "expected_revision": blk["revision"], "reason": "Back to queue"
    })).await;

    let (att, tok, _) = env.claim_ticket(mcp_a, TASK_1).await;
    let active_ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    assert!(active_ctx.get("closeout").is_none(), "In-progress ticket must omit closeout");

    let (man, rr, _, _) = env.submit_artifact(&env.worker_a, mcp_a, TASK_1, (&att, &tok), ("impl.txt", b"done")).await;
    let rev_ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    assert!(rev_ctx.get("closeout").is_none(), "In-review ticket must omit closeout");
    (man, rr)
}

async fn seed_closeout_obligations_and_sessions(
    env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp,
) -> SessionCohort {
    seed_closeout_obligations(env, mcp_a).await;
    seed_excluded_worker_sessions(env, mcp_a, mcp_b).await;
    seed_extra_session_cohort(env).await
}

async fn seed_closeout_obligations(env: &Pass34Env, mcp_a: &mut Mcp) {
    // 1. Outstanding evidence receipt: uncleaned unavailable attachment on TASK_1.
    let (extra_att, _, _) = env.upload_attachment(&env.worker_a, mcp_a, TASK_1, ("pending.log", b"log", None)).await;
    sqlx::query("UPDATE checklist.attachments SET availability='missing' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(&extra_att).execute(&env.fixture.pool).await.unwrap();

    // 2. Dependent ticket + unnotified wait + queued delivery.
    let t2 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_2})).await;
    env.ok(mcp_a, "task_link", json!({
        "project_id": PROJECT, "task_id": TASK_2, "expected_revision": t2["revision"],
        "action": "add", "relation": "depends_on", "target_task_id": TASK_1, "required": true
    })).await;
    env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "waiting_task_id": TASK_2, "target_task_id": TASK_1,
        "reason": "Waiting on TASK_1 completion",
        "responsible_party": {"kind": "role", "role": "coordinator"}, "release_event": "completion"
    })).await;
    env.ok(mcp_a, "message_send", json!({
        "project_id": PROJECT, "task_id": TASK_1, "kind": "note",
        "body": "Queued closeout notice", "recipient": {"kind": "session", "session_id": env.worker_b.issuer_id}
    })).await;
}

async fn seed_excluded_worker_sessions(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    // 3. Session cohort: excluded #1 (worker_a is active Triage orchestrator).
    let tr = env.ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await["groups"][0].clone();
    env.ok(mcp_a, "triage_orchestrate", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": tr["revision"]
    })).await;
    // Excluded #2: worker_b attached to TASK_1 AND holds active live claim on TASK_3.
    env.ok(mcp_b, "session_attach_task", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    env.claim_ticket(mcp_b, TASK_3).await;
}

async fn enroll_and_attach(env: &Pass34Env, tag: &str, tasks: &[&str]) -> String {
    let cred = env.enroll_extra(tag).await;
    let mut m = env.mcp(&cred);
    for task_id in tasks {
        env.ok(&mut m, "session_attach_task", json!({"project_id": PROJECT, "task_id": task_id})).await;
    }
    cred.issuer_id
}

async fn seed_extra_session_cohort(env: &Pass34Env) -> SessionCohort {
    let ticket_only = enroll_and_attach(env, "p34-cl326-only", &[TASK_1]).await;
    let uncertain = enroll_and_attach(env, "p34-cl326-unc", &[TASK_1]).await;
    // Excluded #3: other_open_cred also attached to open TASK_4.
    enroll_and_attach(env, "p34-cl326-open", &[TASK_1, TASK_4]).await;
    let owner_id = enroll_and_attach(env, "p34-cl326-owner", &[TASK_1]).await;
    // Excluded #4: owner_cred marked owner_started.
    sqlx::query("UPDATE checklist.sessions SET details = details || '{\"owner_started\":true}'::jsonb WHERE id=$1")
        .bind(&owner_id).execute(&env.fixture.pool).await.unwrap();
    // Uncertain: unc_cred ended without confirmed native closure.
    sqlx::query("UPDATE checklist.sessions SET ended_at = clock_timestamp() WHERE id=$1")
        .bind(&uncertain).execute(&env.fixture.pool).await.unwrap();

    SessionCohort { ticket_only, uncertain }
}

async fn verify_done_closeout_and_failed_archive_note(
    env: &Pass34Env, mcp_a: &mut Mcp, (man1, rr1): (&str, &str), cohort: &SessionCohort,
) {
    let mut mcp_c = env.mcp(&env.checker_c);
    let (rc, rt) = env.claim_review(&mut mcp_c, TASK_1, rr1, man1).await;
    let rec = env.record_pass(&mut mcp_c, (TASK_1, rr1, man1), (&rc, &rt), None).await;
    assert_eq!(rec["completion"]["completed"], true);

    assert_done_closeout_obligations(&rec["closeout"]);
    assert_done_closeout_sessions(&rec["closeout"], cohort);
    verify_failed_archive_note_preserves_done(env, mcp_a).await;
}

fn assert_done_closeout_obligations(closeout: &Value) {
    assert_eq!((&closeout["status_category"], &closeout["automatic_host_deletion"]), (&json!("done"), &json!(false)));
    assert_eq!(closeout["procedure_ref"], "skills/checklist/references/closeout.md");
    assert!(!closeout["outstanding_evidence_receipts"].as_array().unwrap().is_empty(), "{closeout}");

    let notices = closeout["remaining_notices"].as_array().unwrap();
    for kind in ["unnotified_released_wait", "dependent_ticket", "delivery_unacknowledged"] {
        assert!(notices.iter().any(|n| n["kind"] == kind), "missing {kind} in {notices:?}");
    }

    let actions = closeout["supported_actions"].as_array().unwrap();
    assert!(actions.iter().any(|a| a["action"] == "archive_ticket_sessions" && a["automatic_host_deletion"] == false), "{actions:?}");
}

fn assert_done_closeout_sessions(closeout: &Value, cohort: &SessionCohort) {
    let specific = closeout["ticket_specific_sessions"].as_array().unwrap();
    assert!(specific.iter().any(|s| s["session_id"] == cohort.ticket_only && s["verification"] == "verified_ticket_only"), "{specific:?}");
    let uncertain = closeout["uncertain_sessions"].as_array().unwrap();
    assert!(uncertain.iter().any(|s| s["session_id"] == cohort.uncertain && s["reason"] == "ended_without_confirmed_native_closure"), "{uncertain:?}");

    let excl_reasons = &closeout["excluded_sessions"]["reasons"];
    for reason in ["owner_conversation", "shared_orchestrator", "other_live_claim", "other_open_ticket"] {
        assert!(excl_reasons[reason].as_u64().unwrap_or(0) >= 1, "missing {reason} in {excl_reasons}");
    }
}

async fn verify_failed_archive_note_preserves_done(env: &Pass34Env, mcp_a: &mut Mcp) {
    // Failed host archive closeout note must NEVER undo Done status or valid verdict.
    env.ok(mcp_a, "message_send", json!({
        "project_id": PROJECT, "task_id": TASK_1, "kind": "note",
        "body": "[closeout] host_archive: failed to archive thread on offline host"
    })).await;
    let done_ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    assert_eq!(done_ctx["task"]["status_category"], "done");
    let steps = done_ctx["closeout"]["closeout_step_results"].as_array().unwrap();
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!((&steps[0]["step"], &steps[0]["outcome"], &steps[0]["host_archive_failed"]), (&json!("host_archive"), &json!("failed"), &json!(true)));
    assert_eq!((&steps[0]["undoes_verdict"], &steps[0]["implies_native_process_stopped"]), (&json!(false), &json!(false)));
}

async fn verify_task_complete_and_canceled_closeout(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    verify_held_review_and_task_complete_closeout(env, mcp_a, mcp_b).await;
    verify_canceled_closeout(env, mcp_a).await;
}

async fn verify_held_review_and_task_complete_closeout(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    // Enable hold_passing_for_batch so review_record holds completion and task_complete finishes TASK_4.
    sqlx::query(
        "UPDATE checklist.projects
         SET details = jsonb_set(details, '{policy,review_batch_policy}', '\"hold_passing_for_batch\"'::jsonb, true)
         WHERE id = $1",
    )
    .bind(PROJECT).execute(&env.fixture.pool).await.unwrap();

    let (att4, tok4, _) = env.claim_ticket(mcp_a, TASK_4).await;
    let (man4, rr4, _, _) = env.submit_artifact(&env.worker_a, mcp_a, TASK_4, (&att4, &tok4), ("t4.txt", b"t4")).await;
    let (rc4, rt4) = env.claim_review(mcp_b, TASK_4, &rr4, &man4).await;
    let held = env.record_pass(mcp_b, (TASK_4, &rr4, &man4), (&rc4, &rt4), None).await;
    assert_eq!(held["completion"]["completed"], false);
    assert!(held.get("closeout").is_none());

    let ctx4 = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_4})).await;
    let completed = env.ok(mcp_a, "task_complete", json!({
        "project_id": PROJECT, "task_id": TASK_4, "current_manifest_id": man4,
        "expected_revision": ctx4["task"]["revision"], "direction_cursor": ctx4["direction_cursor"]
    })).await["data"].clone();
    assert_eq!((&completed["closeout"]["status_category"], &completed["closeout"]["automatic_host_deletion"]), (&json!("done"), &json!(false)));
}

async fn verify_canceled_closeout(env: &Pass34Env, mcp_a: &mut Mcp) {
    // Canceled ticket surfaces closeout on task_transition AND task_context.
    let t5 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_5})).await;
    let canceled = env.ok(mcp_a, "task_transition", json!({
        "project_id": PROJECT, "task_id": TASK_5, "action": "cancel",
        "expected_revision": t5["revision"], "reason": "Superseded by another plan"
    })).await["data"].clone();
    assert_eq!((&canceled["closeout"]["status_category"], &canceled["closeout"]["automatic_host_deletion"]), (&json!("canceled"), &json!(false)));

    let c_ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_5})).await;
    assert_eq!(c_ctx["closeout"]["status_category"], "canceled");
    verify_closeout_privacy_and_trashed(env, mcp_a, canceled["revision"].as_i64().unwrap()).await;
}

async fn verify_closeout_privacy_and_trashed(env: &Pass34Env, mcp_a: &mut Mcp, rev: i64) {
    // Session-scoped private message on TASK_5 must not leak to another worker's closeout.
    let priv_msg = env.ok(mcp_a, "message_send", json!({
        "project_id": PROJECT, "task_id": TASK_5, "kind": "note",
        "body": "[closeout] host_archive: secret session note"
    })).await["data"].clone();
    let priv_id = priv_msg["id"].as_str().unwrap();
    sqlx::query(
        "UPDATE checklist.events SET visibility='session', visibility_key=$1
         WHERE project_id=$2 AND entity_id=$3 AND entity_kind='message' AND kind='message_saved'",
    ).bind(&env.worker_a.issuer_id).bind(PROJECT).bind(priv_id).execute(&env.fixture.pool).await.unwrap();

    let mut mcp_b = env.mcp(&env.worker_b);
    let b_ctx = env.ok(&mut mcp_b, "task_context", json!({"project_id": PROJECT, "task_id": TASK_5})).await;
    let b_steps = b_ctx["closeout"]["closeout_step_results"].as_array().unwrap();
    assert!(!b_steps.iter().any(|s| s["message_id"] == priv_id), "private note leaked to worker_b: {b_steps:?}");
    let a_ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_5})).await;
    assert!(a_ctx["closeout"]["closeout_step_results"].as_array().unwrap().iter().any(|s| s["message_id"] == priv_id));

    // Trashed ticket must omit closeout on task_context.
    env.ok(mcp_a, "task_archive", json!({
        "project_id": PROJECT, "task_id": TASK_5, "action": "trash", "expected_revision": rev
    })).await;
    let trashed_ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_5})).await;
    assert!(trashed_ctx.get("closeout").is_none(), "trashed ticket must omit closeout: {trashed_ctx}");
}
