//! PG 19 integration tests for CL-652 (`wait_notice_prepare`, `wait_notice_send`).

use super::harness::{Mcp, PROJECT, Pass33Env, TASK_A1, TASK_A2, TASK_A3, TRIAGE_A, Value, json};

pub(crate) async fn run(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (att_a2, tok_a2) = setup_waits(env, mcp_a, mcp_b).await;
    let (att_id, att_sha) = env
        .seed_managed_attachment(PROJECT, TASK_A1, &env.worker_a.issuer_id, ("result.md", "Done", json!({})))
        .await;
    let ev_refs = json!([{"kind": "attachment", "id": att_id, "sha256": att_sha}]);
    verify_withdrawn_plan(env, mcp_a).await;
    let plan = verify_preview(env, mcp_a, &ev_refs).await;
    let plan_id = plan["notice_plan_id"].as_str().unwrap().to_owned();
    let sent_ids = verify_send_and_dedup(env, mcp_a, mcp_b, &plan_id, &ev_refs).await;
    verify_stale_recheck_and_unresolved(env, mcp_a, mcp_b, (&att_a2, &tok_a2), &sent_ids).await;
    verify_triage_pickup_history_and_prereq(env, mcp_a).await;
}

async fn setup_waits(env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) -> (String, String) {
    env.claim_ticket(mcp_a, PROJECT, TASK_A1, json!([]), json!([])).await;
    let (att_a2, tok_a2, _) = env.claim_ticket(mcp_b, PROJECT, TASK_A2, json!([]), json!([])).await;
    for (waiter, rel, reason) in [
        (json!({"waiting_task_id": TASK_A2}), "completion", "Needs A1 completion"),
        (json!({"waiting_task_id": TASK_A2}), "decision", "Needs A1 schema decision"),
        (json!({"waiting_task_id": TASK_A3}), "completion", "Unclaimed A3 waiting on A1"),
        (json!({"waiter_session_id": env.worker_b.issuer_id}), "completion", "Exact session B waiting"),
    ] {
        let mut args = json!({
            "project_id": PROJECT, "action": "register", "target_task_id": TASK_A1,
            "reason": reason, "release_event": rel,
            "responsible_party": {"kind": "role", "role": "implementer"}
        });
        args.as_object_mut().unwrap().extend(waiter.as_object().unwrap().clone());
        env.ok(mcp_a, "work_wait_record", args).await;
    }
    (att_a2, tok_a2)
}

async fn verify_withdrawn_plan(env: &Pass33Env, mcp: &mut Mcp) {
    let wait = env.ok(mcp, "work_wait_record", json!({
        "project_id": PROJECT, "action":"register", "target_task_id":TASK_A1,
        "waiting_task_id":TASK_A3,"release_event":"review_verdict","reason":"Await review",
        "responsible_party":{"kind":"role","role":"implementer"}
    })).await["data"].clone();
    let plan = env.ok(mcp, "wait_notice_prepare", json!({
        "project_id":PROJECT,"source_task_id":TASK_A1,"event_kind":"review_verdict",
        "result_summary":"Review rejected","wait_ids":[wait["id"]]
    })).await["data"].clone();
    assert_eq!(plan["planned_notices"][0]["purpose"], "decision");
    env.ok(mcp, "work_wait_record", json!({
        "project_id":PROJECT,"action":"withdraw","wait_id":wait["id"],
        "expected_revision":wait["revision"],"reason":"No longer waiting"
    })).await;
    let refused = env.err(mcp, "wait_notice_send", json!({
        "project_id":PROJECT,"notice_plan_id":plan["notice_plan_id"]
    })).await;
    assert_eq!(refused["error"]["code"], "RECIPIENT_CHANGED");
    assert_eq!(count_notes(env, TASK_A3).await, 0);
}

async fn verify_preview(env: &Pass33Env, mcp_a: &mut Mcp, ev_refs: &Value) -> Value {
    let plan = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id": PROJECT, "source_task_id": TASK_A1, "event_kind": "completion",
        "event_id": "evt-a1-complete", "result_summary": "Alpha Primary completed cleanly.",
        "evidence_refs": ev_refs
    })).await["data"].clone();
    assert_preview_envelope(&plan, ev_refs);
    verify_event_identity(env, mcp_a, ev_refs).await;
    assert_preview_destinations(&plan, &env.worker_b.issuer_id);
    assert_eq!(count_notes(env, TASK_A2).await, 0, "prepare must send zero notes");
    plan
}

async fn verify_event_identity(env: &Pass33Env, mcp: &mut Mcp, evidence: &Value) {
    let mut args = json!({
        "project_id":PROJECT, "source_task_id":TASK_A1, "event_kind":"blocker_change",
        "evidence_refs":evidence, "result_summary":"Waiting for a decision"
    });
    let first = env.ok(mcp, "wait_notice_prepare", args.clone()).await["data"].clone();
    assert_eq!(first["planned_notices"][0]["purpose"], "blocker");
    sqlx::query("UPDATE checklist.tickets SET revision=revision+1 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TASK_A1).execute(&env.fixture.pool).await.unwrap();
    let again = env.ok(mcp, "wait_notice_prepare", args.clone()).await["data"].clone();
    assert_eq!(first["event"]["event_key"], again["event"]["event_key"]);
    args["result_summary"] = json!("Decision received");
    let changed = env.ok(mcp, "wait_notice_prepare", args).await["data"].clone();
    assert_ne!(first["event"]["event_key"], changed["event"]["event_key"]);
}

fn assert_preview_envelope(plan: &Value, ev_refs: &Value) {
    assert_eq!(plan["preview_only"], true);
    assert_eq!(plan["sent"], false);
    assert_eq!(plan["grants_authority"], false);
    assert_eq!(plan["turns_started"], 0);
    assert_eq!(plan["authorized_route"], "wait_notice_send");
    assert_eq!(plan["event"]["kind"], "completion");
    assert_eq!(plan["evidence_refs"], *ev_refs);
}

fn assert_preview_destinations(plan: &Value, worker_b_id: &str) {
    let notices = plan["planned_notices"].as_array().unwrap();
    assert_eq!(notices.len(), 3, "two waits on A2 must collapse into one notice: {plan}");
    let a2 = find_dest(notices, "ticket:p33-task-a2");
    assert_eq!(a2["wait_ids"].as_array().unwrap().len(), 2);
    assert_eq!(a2["no_current_handler"], false);
    assert_eq!(a2["wait_conditions"].as_object().unwrap().len(), 2);
    assert_eq!(a2["purpose"], "status_update");
    assert_eq!(a2["expected_delivery_status"], "queued");
    assert_eq!(a2["current_recipients"][0]["session_id"], worker_b_id);
    assert!(a2["current_recipients"][0]["delivery_capability"].is_string());
    assert_eq!(a2["next_allowed_step"]["tool"], "task_context");
    let a3 = find_dest(notices, "ticket:p33-task-a3");
    assert_eq!(a3["no_current_handler"], true);
    assert_eq!(a3["expected_delivery_status"], "saved_for_pickup");
    assert_eq!(a3["next_allowed_step"]["tool"], "work_claim");
}

async fn verify_send_and_dedup(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, plan_id: &str, ev_refs: &Value,
) -> Vec<String> {
    let bad = env.err(mcp_a, "wait_notice_send", json!({
        "project_id": PROJECT, "notice_plan_id": plan_id,
        "body_overrides": {"ticket:p33-task-a2": "forbidden claim_token=000000000000"}
    })).await;
    assert_eq!(bad["error"]["code"], "INVALID_INPUT", "{bad}");
    let sent = env.ok(mcp_a, "wait_notice_send", json!({
        "project_id": PROJECT, "notice_plan_id": plan_id,
        "body_overrides": {"ticket:p33-task-a2": "A1 finished; please inspect result.md."}
    })).await["data"].clone();
    assert_sent_counts(&sent);
    let ids: Vec<String> = sent["receipts"].as_array().unwrap().iter()
        .map(|r| r["message_id"].as_str().unwrap().to_owned()).collect();
    let inbox_b = env.ok(mcp_b, "session_inbox", json!({"project_id": PROJECT, "view": "actionable"})).await;
    assert!(inbox_b["items"].as_array().unwrap().len() >= 2, "{inbox_b}");
    verify_dedup_replays(env, mcp_a, plan_id, ev_refs).await;
    ids
}

fn assert_sent_counts(sent: &Value) {
    assert_eq!(sent["grants_authority"], false);
    assert_eq!(sent["claims_created"], 0);
    assert_eq!(sent["completions_performed"], 0);
    assert_eq!(sent["turns_started"], 0);
    assert_eq!(sent["counts"]["sent"], 2);
    assert_eq!(sent["counts"]["saved_for_pickup"], 1);
    assert_eq!(sent["counts"]["deduplicated"], 0);
}

async fn verify_dedup_replays(env: &Pass33Env, mcp_a: &mut Mcp, plan_id: &str, ev_refs: &Value) {
    let replay = env.ok(mcp_a, "wait_notice_send", json!({
        "project_id": PROJECT, "notice_plan_id": plan_id
    })).await["data"].clone();
    assert_eq!(replay["counts"]["deduplicated"], 3);
    assert!(replay["receipts"].as_array().unwrap().iter().all(|r| r["deduplicated"] == true));
    let plan2 = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id": PROJECT, "source_task_id": TASK_A1, "event_kind": "completion",
        "event_id": "evt-a1-complete", "evidence_refs": ev_refs
    })).await["data"].clone();
    assert_eq!(plan2["counts"]["already_sent"], 3);
    let replay2 = env.ok(mcp_a, "wait_notice_send", json!({
        "project_id": PROJECT, "notice_plan_id": plan2["notice_plan_id"]
    })).await["data"].clone();
    assert_eq!(replay2["counts"]["deduplicated"], 3);
    assert_eq!(count_notes(env, TASK_A2).await, 1, "dedup must not duplicate history");
    let a3 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A3})).await;
    assert!(a3["active_attempt_id"].is_null());
    assert_eq!(a3["status_category"], "queued");
}

async fn verify_stale_recheck_and_unresolved(
    env: &Pass33Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (att_a2, tok_a2): (&str, &str), sent_ids: &[String],
) {
    assert_eq!(sent_ids.len(), 3);
    let stale_plan = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id": PROJECT, "source_task_id": TASK_A1, "event_kind": "handoff", "event_id": "evt-a1-handoff"
    })).await["data"]["notice_plan_id"].as_str().unwrap().to_owned();
    env.ok(mcp_b, "work_release", json!({
        "project_id": PROJECT, "attempt_id": att_a2, "claim_token": tok_a2, "reason": "Releasing before send"
    })).await;
    let refused = env.err(mcp_a, "wait_notice_send", json!({
        "project_id": PROJECT, "notice_plan_id": stale_plan
    })).await;
    assert_eq!(refused["error"]["code"], "RECIPIENT_CHANGED", "{refused}");
    let changed = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id":PROJECT,"source_task_id":TASK_A1,"event_kind":"completion","event_id":"evt-a1-complete"
    })).await["data"].clone();
    let dest = find_dest(changed["planned_notices"].as_array().unwrap(), "ticket:p33-task-a2");
    assert_eq!(dest["already_sent"], false);
    verify_gen2_session_separation(env, mcp_a).await;
}

async fn verify_gen2_session_separation(env: &Pass33Env, mcp_a: &mut Mcp) {
    let _rot = env.reenroll_worker_b().await;
    env.ok(mcp_a, "work_wait_record", json!({
        "project_id": PROJECT, "action": "register", "target_task_id": TASK_A1,
        "waiter_session_id": env.worker_b.issuer_id, "reason": "Gen 2 exact session wait",
        "release_event": "decision", "responsible_party": {"kind": "role", "role": "implementer"}
    })).await;
    let after_rot = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id": PROJECT, "source_task_id": TASK_A1, "event_kind": "decision", "event_id": "evt-a1-rot"
    })).await["data"].clone();
    assert!(after_rot["unresolved_cases"].as_array().unwrap().iter().any(|u| u["kind"] == "stale_exact_session"), "{after_rot}");
    let gen2_key = format!("session:{}:gen:2", env.worker_b.issuer_id);
    assert_eq!(find_dest(after_rot["planned_notices"].as_array().unwrap(), &gen2_key)["expected_delivery_status"], "queued");
    let sent_gen2 = env.ok(mcp_a, "wait_notice_send", json!({
        "project_id": PROJECT, "notice_plan_id": after_rot["notice_plan_id"], "destination_keys": [gen2_key]
    })).await["data"].clone();
    assert_eq!(sent_gen2["counts"]["sent"], 1);
    let a2 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_A2})).await;
    assert_eq!(a2["status_category"], "queued");
    assert!(a2["active_attempt_id"].is_null());
}

async fn verify_triage_pickup_history_and_prereq(env: &Pass33Env, mcp_a: &mut Mcp) {
    env.ok(mcp_a, "triage_orchestrate", json!({
        "project_id": PROJECT, "action": "start", "triage_id": TRIAGE_A, "expected_revision": 1
    })).await;
    env.add_to_triage(mcp_a, PROJECT, TRIAGE_A, TASK_A3).await;
    let mut mcp_alpha = env.mcp(&env.worker_alpha_only);
    let orch_plan = env.ok(&mut mcp_alpha, "wait_notice_prepare", json!({
        "project_id": PROJECT, "source_task_id": TASK_A1, "event_kind": "blocker_change", "event_id": "evt-orch"
    })).await["data"].clone();
    let a3 = find_dest(orch_plan["planned_notices"].as_array().unwrap(), "ticket:p33-task-a3");
    assert_eq!(a3["no_current_handler"], true);
    assert_eq!(a3["expected_delivery_status"], "queued");
    assert_eq!(orch_plan["counts"]["saved_for_pickup"], 1, "only A2 is saved_for_pickup: {orch_plan}");
    verify_history_only_and_prereq_step(env, mcp_a).await;
}

async fn verify_history_only_and_prereq_step(env: &Pass33Env, mcp_a: &mut Mcp) {
    let self_plan = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id": PROJECT, "source_task_id": TASK_A1, "event_kind": "blocker_change", "event_id": "evt-self"
    })).await["data"].clone();
    let a3_self = find_dest(self_plan["planned_notices"].as_array().unwrap(), "ticket:p33-task-a3");
    assert_eq!(a3_self["expected_delivery_status"], "history_only");
    assert_eq!(self_plan["counts"]["history_only"], 1);
    let sent = env.ok(mcp_a, "wait_notice_send", json!({
        "project_id": PROJECT, "notice_plan_id": self_plan["notice_plan_id"],
        "destination_keys": ["ticket:p33-task-a3"]
    })).await["data"].clone();
    assert_eq!(sent["counts"]["history_only"], 1);
    assert_eq!(sent["counts"]["sent"], 0);
    assert_eq!(sent["receipts"][0]["outcome"], "history_only");
    let prior = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id":PROJECT,"source_task_id":TASK_A1,"event_kind":"blocker_change","event_id":"before-prereq"
    })).await["data"].clone();
    env.link_prereq(mcp_a, PROJECT, TASK_A3, TASK_A1, true).await;
    let stale = env.err(mcp_a, "wait_notice_send", json!({
        "project_id":PROJECT,"notice_plan_id":prior["notice_plan_id"],"destination_keys":["ticket:p33-task-a3"]
    })).await;
    assert_eq!(stale["error"]["code"], "RECIPIENT_CHANGED");
    let prereq_plan = env.ok(mcp_a, "wait_notice_prepare", json!({
        "project_id": PROJECT, "source_task_id": TASK_A1, "event_kind": "blocker_change", "event_id": "evt-prereq"
    })).await["data"].clone();
    let a3_blk = find_dest(prereq_plan["planned_notices"].as_array().unwrap(), "ticket:p33-task-a3");
    assert_eq!(a3_blk["next_allowed_step"]["tool"], "task_context", "unsatisfied prereq must not suggest work_claim");
}

fn find_dest<'a>(notices: &'a [Value], key: &str) -> &'a Value {
    notices.iter().find(|n| n["destination_key"] == key).unwrap_or_else(|| panic!("missing {key}"))
}

async fn count_notes(env: &Pass33Env, task_id: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*)::bigint FROM checklist.messages WHERE project_id=$1 AND task_id=$2")
        .bind(PROJECT)
        .bind(task_id)
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap()
}
