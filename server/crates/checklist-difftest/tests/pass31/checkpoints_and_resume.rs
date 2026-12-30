//! End-to-end PostgreSQL 19 MCP tests for CL-644 (structured `work_checkpoint`)
//! and CL-645 (read-only `work_resume` for tickets and Triages).

use super::harness::{EPIC_A, Pass31Env, SEED_TASK_A, TRIAGE_A};
use crate::identity_fixture::PROJECT;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn cl_644_structured_checkpoint_changes_conflicts_wait_clear_and_credential_exclusion() {
    let env = Pass31Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);

    // Create a ticket with a required dependency on SEED_TASK_A so we prove waits != required_dependencies.
    let child = env
        .ok(&mut mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Checkpoint Target", "brief": "Implement structured checkpoints", "readiness": "ready", "epic_id": EPIC_A}))
        .await;
    let tid = child["data"]["id"].as_str().unwrap().to_owned();
    let claim = env
        .ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": tid, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    let (att, tok) = (claim["data"]["id"].as_str().unwrap().to_owned(), claim["data"]["claim_token"].as_str().unwrap().to_owned());

    // Add a required depends_on relation after claiming (distinct from resource waits).
    let _ = env
        .ok(&mut mcp_a, "task_link", json!({"project_id": PROJECT, "task_id": tid, "expected_revision": 2, "action": "add", "relation": "depends_on", "target_task_id": SEED_TASK_A, "required": true}))
        .await;

    // 1) Credentials in handoff or progress are strictly refused before persistence.
    let leaked_tok = env
        .err(&mut mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "progress": "Step 1", "handoff": {"summary": format!("Reuse token {tok}")}}))
        .await;
    assert_eq!(leaked_tok["error"]["code"], "INVALID_INPUT", "{leaked_tok}");
    assert_eq!(leaked_tok["error"]["details"]["reason"], "credentials_not_allowed_in_handoff");
    let leaked_key = env
        .err(&mut mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "progress": "Step 1", "handoff": {"summary": "ok", "claim_token": "abc"}}))
        .await;
    assert_eq!(leaked_key["error"]["code"], "INVALID_INPUT", "{leaked_key}");

    // 2) Structured checkpoint records next_step, role, remaining_steps, open_issues, waits != required_dependencies, evidence_refs, handoff.
    let cp1 = env
        .ok(&mut mcp_a, "work_checkpoint", json!({
            "project_id": PROJECT, "attempt_id": att, "claim_token": tok, "expected_revision": 1,
            "progress": "Implemented parser", "next_step": "Run PG plan checks",
            "next_responsible_role": "implementer", "remaining_steps": ["Run sql_plans", "Submit"],
            "open_issues": [{"summary": "Verify multibyte edge", "severity": "non_blocking"}],
            "waits": [{"kind": "resource", "label": "pg19-slot"}],
            "evidence_refs": [{"kind": "check", "name": "unit_tests"}],
            "handoff": {"summary": "Parser ready", "touched_paths": ["src/parser.rs"]}
        }))
        .await;
    verify_checkpoint_and_updates(&env, &mut mcp_a, &tid, &att, &tok, &cp1).await;
}

fn assert_checkpoint_first(cp1: &Value, att: &str) {
    let d1 = &cp1["data"];
    assert_eq!(
        (&d1["attempt_id"], &d1["attempt_revision"], &d1["next_responsible_role"]),
        (&json!(att), &json!(2), &json!("implementer"))
    );
    assert_eq!(
        (&d1["waiting_for_resource"], &d1["waits"][0]["kind"]),
        (&json!("pg19-slot"), &json!("resource"))
    );
    assert_eq!(
        (d1["required_dependencies"].as_array().unwrap().len(), &d1["required_dependencies"][0]["task_id"]),
        (1, &json!(SEED_TASK_A))
    );
    assert!(d1.get("policy_snapshot").is_none() && d1.get("final_report").is_none() && d1.get("claim_token").is_none(), "{d1}");
}

async fn verify_checkpoint_and_updates(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    tid: &str,
    att: &str,
    tok: &str,
    cp1: &Value,
) {
    assert_checkpoint_first(cp1, att);
    let conflict = env
        .err(mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "expected_revision": 1, "progress": "Stale write"}))
        .await;
    assert_eq!(conflict["error"]["code"], "REVISION_CONFLICT", "{conflict}");
    let rev_zero = env
        .err(mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "expected_revision": 0, "progress": "Zero rev"}))
        .await;
    assert_eq!(rev_zero["error"]["code"], "REVISION_CONFLICT", "{rev_zero}");
    assert_no_change_checkpoint_and_resume(env, mcp_a, tid, att, tok).await;

    let _ = env
        .insert_owner_direction(PROJECT, tid, &env.worker_a.issuer_id, 1, "Use indexed scan")
        .await;
    let cur_pol = env.ok(mcp_a, "policy_get", json!({"project_id": PROJECT})).await;
    let mut new_pol = cur_pol["policy"].clone();
    new_pol.as_object_mut().unwrap().remove("agent_rule_changes");
    new_pol["required_gates"] = json!(["review", "human_approval"]);
    let proj_rev: i64 = sqlx::query_scalar("SELECT revision::bigint FROM checklist.projects WHERE id=$1")
        .bind(PROJECT).fetch_one(&env.fixture.pool).await.unwrap();
    let mut mcp_b = env.mcp(&env.worker_b);
    let _ = env
        .ok(&mut mcp_b, "policy_apply", json!({"project_id": PROJECT, "expected_revision": proj_rev, "policy": new_pol, "mode": "checkpoint_active", "reason": "Tighten gates"}))
        .await;
    verify_checkpoint_clear_and_stale(env, mcp_a, att, tok).await;
}

async fn verify_checkpoint_clear_and_stale(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    att: &str,
    tok: &str,
) {
    let cp2 = env
        .ok(mcp_a, "work_checkpoint", json!({
            "project_id": PROJECT, "attempt_id": att, "claim_token": tok, "expected_revision": 4,
            "progress": "Cleared pg19 wait", "waits": []
        }))
        .await;
    let d2 = &cp2["data"];
    assert!(d2["waiting_for_resource"].is_null(), "{d2}");
    assert_eq!(
        (&d2["waits"], &d2["changes_since_prior"]["has_changes"], &d2["changes_since_prior"]["policy_changed"], &d2["changes_since_prior"]["work_control_changed"], d2["changes_since_prior"]["new_directions"].as_array().unwrap().len()),
        (&json!([]), &json!(true), &json!(true), &json!(true), 1),
        "{d2}"
    );
    let meaningful = d2["changes_since_prior"]["meaningful_changes"].as_array().unwrap();
    assert!(
        meaningful.iter().any(|m| m["category"] == "direction" && m["kind"] == "policy_updated"),
        "{d2}"
    );

    let stale = env
        .err(mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": "0".repeat(64), "progress": "Wrong token"}))
        .await;
    assert_eq!(stale["error"]["code"], "STALE_CLAIM", "{stale}");
}

async fn assert_no_change_checkpoint_and_resume(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    tid: &str,
    att: &str,
    tok: &str,
) {
    let r_noop = env.ok(mcp_a, "work_resume", json!({"project_id": PROJECT, "task_id": tid})).await;
    assert_eq!(
        (&r_noop["changed_inputs"]["has_changes"], &r_noop["changed_inputs"]["meaningful_changes"]),
        (&json!(false), &json!([])),
        "{r_noop}"
    );
    let cp_noop = env
        .ok(mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "expected_revision": 2, "progress": "Still implementing"}))
        .await;
    assert_eq!(
        (&cp_noop["data"]["changes_since_prior"]["has_changes"], &cp_noop["data"]["changes_since_prior"]["meaningful_changes"]),
        (&json!(false), &json!([])),
        "{cp_noop}"
    );
}

#[checklist_test_pg::pg_test]
async fn cl_645_work_resume_distinguishes_all_states_and_never_mutates_or_acks() {
    let env = Pass31Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);

    // Seed pinned decision + claim + structured checkpoint + missed note + answered request + waiting dependent.
    sqlx::query("UPDATE checklist.projects SET details = jsonb_set(COALESCE(details,'{}'::jsonb), '{pinned_decisions}', $2::jsonb) WHERE id=$1")
        .bind(PROJECT)
        .bind(json!([{"id": "pin-1", "body": "Keep reads pure", "task_kinds": [], "tag_ids": [], "revision": 1, "origin": "human_ui"}]))
        .execute(&env.fixture.pool).await.unwrap();
    let claim = env
        .ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    let (att, tok) = (claim["data"]["id"].as_str().unwrap().to_owned(), claim["data"]["claim_token"].as_str().unwrap().to_owned());
    let _ = env
        .ok(&mut mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "progress": "Halfway done", "next_step": "Verify restart", "evidence_refs": [{"kind": "check", "name": "smoke"}]}))
        .await;
    let dep = env
        .ok(&mut mcp_a, "task_create", json!({"project_id": PROJECT, "title": "Waiting Dependent", "brief": "Waits on seed", "readiness": "ready", "epic_id": EPIC_A, "links": [{"relation": "depends_on", "target_task_id": SEED_TASK_A, "required": true}]}))
        .await;
    assert!(dep["data"]["id"].is_string());
    let req = env
        .ok(&mut mcp_a, "human_request_create", json!({"project_id": PROJECT, "task_id": SEED_TASK_A, "title": "Confirm rollout", "blocking": true, "questions": [{"id": "q1", "prompt": "Ship?", "kind": "free_text", "required": true}]}))
        .await;
    let _ = env.answer_human_request(PROJECT, req["data"]["id"].as_str().unwrap(), json!({"q1": "Approved"})).await;
    let (_, missed_del) = env
        .insert_owner_direction(PROJECT, SEED_TASK_A, &env.worker_a.issuer_id, 1, "Missed note during restart")
        .await;

    // 1) valid_continuation for worker_a (even after context loss: no claim_token supplied, none leaked!).
    verify_valid_and_other_resume(&env, &mut mcp_a, &mut mcp_b, &att, &tok, &missed_del).await;
    verify_remaining_resume_states(&env, &mut mcp_a, &mut mcp_b, &att).await;
}

async fn verify_valid_and_other_resume(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    mcp_b: &mut checklist_client::commands::mcp::Mcp,
    att: &str,
    tok: &str,
    missed_del: &str,
) {
    let r_valid = env
        .ok(mcp_a, "work_resume", json!({"project_id": PROJECT, "task_id": "SHARED-1"}))
        .await;
    assert_valid_resume_fields(&r_valid, att, tok);
    let acked: Option<String> = sqlx::query_scalar("SELECT acknowledged_at::text FROM checklist.deliveries WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(missed_del).fetch_one(&env.fixture.pool).await.unwrap();
    assert!(acked.is_none(), "work_resume must NEVER acknowledge missed notes");

    let r_other = env.ok(mcp_b, "work_resume", json!({"project_id": PROJECT, "task_id": SEED_TASK_A})).await;
    assert_eq!(r_other["resume_state"], "different_holder", "{r_other}");
    assert_eq!(r_other["next_permitted_action"]["tool"], "work_takeover");
    assert!(r_other["next_permitted_action"]["arguments"].get("phase").is_none(), "{r_other}");
    assert!(r_other["next_permitted_action"]["arguments"].get("direction_cursor").is_none(), "{r_other}");
}

fn assert_valid_resume_fields(r_valid: &Value, att: &str, tok: &str) {
    assert_eq!(
        (&r_valid["resume_state"], &r_valid["read_only"], &r_valid["holder"]["current"]["attempt_id"], &r_valid["last_checkpoint"]["next_step"]),
        (&json!("valid_continuation"), &json!(true), &json!(att), &json!("Verify restart")),
        "{r_valid}"
    );
    assert!(!r_valid.to_string().contains(tok), "work_resume must NEVER leak claim_token");
    assert!(r_valid["changed_inputs"]["meaningful_changes"].is_array(), "{r_valid}");
    assert!(r_valid["recovery_actions"].as_array().unwrap().iter().all(|a| a["tool"] != "work_claim_recover"), "{r_valid}");
    assert_eq!(
        (
            r_valid["relevant_decisions"].as_array().unwrap().len(),
            r_valid["new_directions"].as_array().unwrap().len(),
            r_valid["missed_notes"].as_array().unwrap().len(),
            r_valid["answered_requests"].as_array().unwrap().len(),
            r_valid["waiting_tickets"]["dependents"].as_array().unwrap().len(),
        ),
        (1, 1, 1, 1, 1)
    );
    assert!(!r_valid["evidence_refs"].as_array().unwrap().is_empty());
}

async fn verify_remaining_resume_states(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    mcp_b: &mut checklist_client::commands::mcp::Mcp,
    att: &str,
) {
    verify_returned_and_generation_resume(env, mcp_a, att).await;
    verify_takeover_and_release_resume(env, mcp_a, mcp_b, att).await;
    verify_completed_and_triage_resume(env, mcp_a).await;
}

async fn verify_returned_and_generation_resume(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    att: &str,
) {
    sqlx::query("UPDATE checklist.attempts SET details = details || '{\"returned_from_review_id\":\"rev-1\"}'::jsonb WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(att).execute(&env.fixture.pool).await.unwrap();
    let r_ret = env.ok(mcp_a, "work_resume", json!({"project_id": PROJECT, "task_id": SEED_TASK_A})).await;
    assert_eq!(
        (&r_ret["resume_state"], &r_ret["next_permitted_action"]["tool"]),
        (&json!("returned_claim"), &json!("work_claim")),
        "{r_ret}"
    );
    let reclaimed = env
        .ok(mcp_a, "work_claim", r_ret["next_permitted_action"]["arguments"].clone())
        .await;
    assert!(!reclaimed["data"]["claim_token"].as_str().unwrap().is_empty());
    sqlx::query("UPDATE checklist.attempts SET details = details - 'returned_from_review_id' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(att).execute(&env.fixture.pool).await.unwrap();

    sqlx::query("UPDATE checklist.attempts SET authorization_generation=99 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(att).execute(&env.fixture.pool).await.unwrap();
    let r_gen = env.ok(mcp_a, "work_resume", json!({"project_id": PROJECT, "task_id": SEED_TASK_A})).await;
    assert_eq!(
        (&r_gen["resume_state"], &r_gen["next_permitted_action"]["tool"]),
        (&json!("changed_generation"), &json!("work_takeover")),
        "{r_gen}"
    );
}

async fn verify_takeover_and_release_resume(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
    mcp_b: &mut checklist_client::commands::mcp::Mcp,
    att: &str,
) {
    sqlx::query("UPDATE checklist.attempts SET authorization_generation=1, authority_epoch=999 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(att).execute(&env.fixture.pool).await.unwrap();
    let r_exp = env.ok(mcp_a, "work_resume", json!({"project_id": PROJECT, "task_id": SEED_TASK_A})).await;
    assert_eq!(
        (&r_exp["resume_state"], &r_exp["next_permitted_action"]["tool"]),
        (&json!("expired_attempt"), &json!("work_recover")),
        "{r_exp}"
    );

    sqlx::query("UPDATE checklist.attempts SET authority_epoch=1 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(att).execute(&env.fixture.pool).await.unwrap();
    let r_takeover = env.ok(mcp_b, "work_resume", json!({"project_id": PROJECT, "task_id": SEED_TASK_A})).await;
    let took = env
        .ok(mcp_b, "work_takeover", r_takeover["next_permitted_action"]["arguments"].clone())
        .await;
    let (att2, tok2) = (took["data"]["id"].as_str().unwrap().to_owned(), took["data"]["claim_token"].as_str().unwrap().to_owned());
    let _ = env.ok(mcp_b, "work_release", json!({"project_id": PROJECT, "attempt_id": att2, "claim_token": tok2, "reason": "Pausing"})).await;
    let r_ret = env.ok(mcp_a, "work_resume", json!({"project_id": PROJECT, "task_id": SEED_TASK_A})).await;
    assert_eq!(
        (&r_ret["resume_state"], &r_ret["holder"]["previous"]["attempt_id"], &r_ret["next_permitted_action"]["tool"]),
        (&json!("returned_claim"), &json!(att2), &json!("work_claim")),
        "{r_ret}"
    );
}

async fn verify_completed_and_triage_resume(
    env: &Pass31Env,
    mcp_a: &mut checklist_client::commands::mcp::Mcp,
) {
    sqlx::query("UPDATE checklist.tickets SET status_id='done', closed_at=clock_timestamp() WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(SEED_TASK_A).execute(&env.fixture.pool).await.unwrap();
    let r_done = env.ok(mcp_a, "work_resume", json!({"project_id": PROJECT, "task_id": SEED_TASK_A})).await;
    assert_eq!(
        (&r_done["resume_state"], r_done["next_permitted_action"].is_null(), &r_done["recovery_actions"]),
        (&json!("completed"), true, &json!([])),
        "{r_done}"
    );

    let _ = env.ok(mcp_a, "triage_orchestrate", json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": 1})).await;
    let worker_a_gen2 = env.reenroll_worker_a().await;
    let mut mcp_a_gen2 = env.mcp(&worker_a_gen2);
    let mw_gen2 = env.ok(&mut mcp_a_gen2, "my_work", json!({"project_id": PROJECT, "include_suggestions": false})).await;
    assert_eq!(
        (&mw_gen2["coordination"][0]["recovery_required"], &mw_gen2["coordination"][0]["next_action"]["arguments"]["action"], &mw_gen2["recommended_next_step"]["next_action"]["tool"]),
        (&json!(true), &json!("resume"), &json!("triage_orchestrate")),
        "{mw_gen2}"
    );
    let r_triage = env.ok(&mut mcp_a_gen2, "work_resume", json!({"project_id": PROJECT, "triage_id": "SHARED-T1"})).await;
    assert_eq!(
        (&r_triage["mode"], &r_triage["resume_state"], &r_triage["next_permitted_action"]["tool"], &r_triage["next_permitted_action"]["arguments"]["action"]),
        (&json!("triage"), &json!("orchestrator_resume_required"), &json!("triage_orchestrate"), &json!("resume")),
        "{r_triage}"
    );
    let resumed = env
        .ok(&mut mcp_a_gen2, "triage_orchestrate", r_triage["next_permitted_action"]["arguments"].clone())
        .await;
    assert_eq!(resumed["data"]["orchestration"]["state"], "active", "{resumed}");
    assert!(!r_triage.to_string().contains("claim_token"));
}
