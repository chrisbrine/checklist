//! AC 2 (transfers): Transfer coordination (`triage_orchestrate(takeover)`) and ticket
//! authority (`work_handoff_offer` / `work_handoff_accept`) separately without disturbing
//! the other, verifying recipients, change summaries, and responsible roles.

use super::ac1_parallel::ClaimedState;
use super::ac2_notices;
use super::bootstrap::{TASK_T1, TASK_T2, TASK_T3, TASK_T4, TRIAGE_MAIN};
use super::env::{Env, PROJECT, Value, json};
use checklist_domain::authority::Access;

pub(crate) struct HandedState {
    pub(crate) t1_claim: (String, String),
    pub(crate) t2_claim_b2: (String, String),
}

pub(crate) async fn run(env: &Env, claimed: ClaimedState) -> HandedState {
    record_triage_and_initial_checkpoint(env, &claimed.t2_claim).await;
    record_followup_checkpoint_with_changes(env, &claimed.t2_claim).await;
    ac2_notices::register_waits_on_t2(env).await;
    transfer_coordination_only(env, &claimed).await;
    let t2_claim_b2 = transfer_ticket_authority_only(env, &claimed).await;
    ac2_notices::send_handoff_wait_notices_and_verify_dedup(env).await;
    HandedState {
        t1_claim: claimed.t1_claim,
        t2_claim_b2,
    }
}

async fn record_triage_and_initial_checkpoint(env: &Env, (t2_att, t2_tok): &(String, String)) {
    let list = env
        .ok(
            &env.team.coord_a,
            "triage_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN}),
        )
        .await;
    env.ok(
        &env.team.coord_a,
        "triage_orchestrate",
        json!({
            "project_id": PROJECT, "triage_id": TRIAGE_MAIN, "action": "checkpoint",
            "expected_revision": list["groups"][0]["revision"],
            "progress": "Wave 1 dispatched: T1 (worker_a), T2 (worker_b), T4 (worker_c)."
        }),
    )
    .await;
    let cp1 = env
        .ok(
            &env.team.worker_b,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": t2_att, "claim_token": t2_tok,
                "progress": "Implemented core serialization skeleton",
                "next_step": "Complete edge boundary validation",
                "remaining_steps": ["Complete edge boundary validation", "Upload test evidence"],
                "next_responsible_role": "implementer"
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(cp1["next_responsible_role"], "implementer");
}

async fn record_followup_checkpoint_with_changes(env: &Env, (t2_att, t2_tok): &(String, String)) {
    let sent_note = env
        .ok(
            &env.team.coord_a,
            "message_send",
            json!({
                "project_id": PROJECT, "task_id": TASK_T2,
                "body": "Coordinate edge validation handoff to worker_b2."
            }),
        )
        .await["data"]
        .clone();
    let note_id = sent_note["id"].as_str().expect("coordinator note id");
    let cp2 = env
        .ok(
            &env.team.worker_b,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": t2_att, "claim_token": t2_tok,
                "progress": "Core serialization passing; ready to hand off edge boundary work",
                "next_step": "Hand off T2 to worker_b2",
                "remaining_steps": ["Complete edge boundary validation", "Submit T2"],
                "next_responsible_role": "implementer"
            }),
        )
        .await["data"]
        .clone();
    let changes = &cp2["changes_since_prior"];
    assert!(
        changes["prior_checkpoint_id"].is_string(),
        "second checkpoint must include prior_checkpoint_id: {cp2}"
    );
    assert_eq!(changes["has_changes"], true, "{cp2}");
    let meaningful = changes["meaningful_changes"]
        .as_array()
        .expect("meaningful_changes array");
    assert!(
        meaningful.iter().any(|item| {
            let text = item.to_string();
            text.contains(note_id)
                || text.contains("Coordinate edge validation handoff to worker_b2.")
        }),
        "meaningful_changes must report coordinator note {note_id}: {cp2}"
    );
}

async fn transfer_coordination_only(env: &Env, claimed: &ClaimedState) {
    let prep = env
        .ok(
            &env.team.coord_a,
            "work_handoff_prepare",
            json!({
                "project_id": PROJECT, "triage_id": TRIAGE_MAIN,
                "target_session_id": env.team.coord_b.issuer_id
            }),
        )
        .await;
    assert_coordination_prepare_facts(&prep, env, &claimed.t2_claim.1);
    let took = env
        .ok(
            &env.team.coord_b,
            "triage_orchestrate",
            json!({
                "project_id": PROJECT, "triage_id": TRIAGE_MAIN, "action": "takeover",
                "expected_revision": prep["revalidation"]["expected_triage_revision"],
                "reason": "Coord A transferring Triage coordination to Coord B"
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(
        took["orchestration"]["session_id"],
        env.team.coord_b.issuer_id
    );
    assert!(took["takeover_notice"].is_object(), "{took}");
    ac2_notices::assert_prior_coordinator_received_takeover(env).await;
    assert_claims_active(
        env,
        &[
            (TASK_T1, &claimed.t1_claim.0),
            (TASK_T2, &claimed.t2_claim.0),
            (TASK_T4, &claimed.t4_claim.0),
        ],
        "coordination takeover",
    )
    .await;
    // Confirm Worker A's claim token still works after coordination takeover.
    env.ok(
        &env.team.worker_a,
        "work_checkpoint",
        json!({
            "project_id": PROJECT, "attempt_id": claimed.t1_claim.0,
            "claim_token": claimed.t1_claim.1,
            "progress": "T1 claim unaffected by coordination takeover"
        }),
    )
    .await;
}

fn assert_coordination_prepare_facts(prep: &Value, env: &Env, secret_tok: &str) {
    assert_eq!(prep["preview_only"], true);
    assert_eq!(prep["transfer_scope"], "triage_orchestration");
    assert_eq!(
        prep["authority_boundaries"]["transfers_triage_orchestration"],
        true
    );
    assert_eq!(
        prep["authority_boundaries"]["transfers_ticket_claim"],
        false
    );
    assert_eq!(
        prep["facts"]["responsible_roles"]["current_orchestrator"],
        env.team.coord_a.issuer_id
    );
    assert_eq!(
        prep["facts"]["responsible_roles"]["transfer_role"],
        "coordinator"
    );
    assert_eq!(
        prep["revalidation"]["target_session_id"],
        env.team.coord_b.issuer_id
    );
    assert_eq!(prep["revalidation"]["target_eligible"], true);
    assert!(!prep.to_string().contains(secret_tok));
}

async fn transfer_ticket_authority_only(env: &Env, claimed: &ClaimedState) -> (String, String) {
    let prep = env
        .ok(
            &env.team.worker_b,
            "work_handoff_prepare",
            json!({
                "project_id": PROJECT, "task_id": TASK_T2,
                "target_session_id": env.team.worker_b2.issuer_id
            }),
        )
        .await;
    assert_ticket_prepare_facts(&prep, env, &claimed.t2_claim.1);
    let b2_claim = execute_offer_and_accept(env, claimed, &prep).await;
    verify_post_handoff_isolation(env, claimed).await;
    verify_post_handoff_token_and_reservation(env, &claimed.t2_claim, &b2_claim).await;
    b2_claim
}

async fn execute_offer_and_accept(
    env: &Env,
    claimed: &ClaimedState,
    prep: &Value,
) -> (String, String) {
    let offer = env
        .ok(
            &env.team.worker_b,
            "work_handoff_offer",
            json!({
                "project_id": PROJECT, "attempt_id": claimed.t2_claim.0,
                "claim_token": claimed.t2_claim.1,
                "expected_revision": prep["ticket"]["revision"],
                "expected_attempt_revision": prep["revalidation"]["expected_attempt_revision"],
                "expected_target_generation": prep["revalidation"]["expected_target_generation"],
                "target_session_id": env.team.worker_b2.issuer_id,
                "summary": prep["draft_summary"]
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(offer["transfer_kind"], "proposed_transfer");
    ac2_notices::verify_handoff_notice_recipients(
        env,
        &offer,
        "handoff_offer_notices",
        &[&env.team.worker_b2, &env.team.coord_b],
        &env.team.worker_b,
    )
    .await;
    let accepted = env
        .ok(
            &env.team.worker_b2,
            "work_handoff_accept",
            json!({"project_id": PROJECT, "offer_id": offer["id"]}),
        )
        .await["data"]
        .clone();
    assert_eq!(accepted["transfer_kind"], "accepted_transfer");
    ac2_notices::verify_handoff_notice_recipients(
        env,
        &accepted,
        "handoff_notices",
        &[&env.team.worker_b, &env.team.coord_b],
        &env.team.worker_b2,
    )
    .await;
    (
        accepted["id"].as_str().unwrap().to_owned(),
        accepted["claim_token"].as_str().unwrap().to_owned(),
    )
}

fn assert_ticket_prepare_facts(prep: &Value, env: &Env, old_tok: &str) {
    assert_eq!(prep["preview_only"], true);
    assert_eq!(prep["transfer_scope"], "ticket_authority");
    assert_eq!(prep["authority_boundaries"]["transfers_ticket_claim"], true);
    assert_eq!(
        prep["authority_boundaries"]["transfers_triage_orchestration"],
        false
    );
    assert_eq!(
        prep["facts"]["responsible_roles"]["current_holder_role"],
        "implementer"
    );
    assert_eq!(
        prep["facts"]["responsible_roles"]["next_responsible_role"],
        "implementer"
    );
    assert_eq!(
        prep["revalidation"]["target_session_id"],
        env.team.worker_b2.issuer_id
    );
    assert_eq!(prep["revalidation"]["target_eligible"], true);
    let has_shared = prep["facts"]["held_paths"]["file_scopes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["path"] == "/approved/src/shared.rs");
    assert!(
        has_shared,
        "prepared handoff must carry held file scope: {prep}"
    );
    let waits = prep["facts"]["waiting_tickets"]["coordination_waits"]["incoming"]
        .as_array()
        .unwrap();
    assert_eq!(waits.len(), 3);
    let draft_summary = prep["draft_summary"]
        .as_str()
        .expect("draft_summary string");
    assert!(
        draft_summary.contains("Hand off T2 to worker_b2"),
        "draft_summary must carry latest checkpoint next_step: {draft_summary}"
    );
    assert!(
        !prep.to_string().contains(old_tok),
        "claim token must never leak"
    );
}

async fn verify_post_handoff_isolation(env: &Env, claimed: &ClaimedState) {
    let triage_prep = env
        .ok(
            &env.team.coord_b,
            "work_handoff_prepare",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN}),
        )
        .await;
    assert_eq!(
        triage_prep["current_orchestration"]["session_id"],
        env.team.coord_b.issuer_id
    );
    assert_claims_active(
        env,
        &[
            (TASK_T1, &claimed.t1_claim.0),
            (TASK_T4, &claimed.t4_claim.0),
        ],
        "ticket handoff",
    )
    .await;
}

async fn verify_post_handoff_token_and_reservation(
    env: &Env,
    (old_att, old_tok): &(String, String),
    (b2_att, b2_tok): &(String, String),
) {
    let old_err = env
        .err_code(
            &env.team.worker_b,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": old_att,
                "claim_token": old_tok, "progress": "stale token must fail"
            }),
        )
        .await;
    assert!(
        matches!(old_err.as_str(), "STALE_CLAIM" | "CLAIM_TOKEN_INVALID"),
        "expected stale/invalid token after handoff, got {old_err}"
    );
    let cp_b2 = env
        .ok(
            &env.team.worker_b2,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": b2_att, "claim_token": b2_tok,
                "progress": "Accepted T2 handoff; preparing implementation submission",
                "next_step": "Submit T2 for independent review",
                "next_responsible_role": "reviewer"
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(cp_b2["next_responsible_role"], "reviewer");
    assert!(
        cp_b2["changes_since_prior"]["meaningful_changes"].is_array(),
        "post-handoff checkpoint must return changes_since_prior summary: {cp_b2}"
    );
    let conflict = env
        .scoped_claim_err_code(
            &env.team.worker_c,
            TASK_T3,
            &[("src/shared.rs", Access::Write)],
            json!([]),
        )
        .await;
    assert_eq!(
        conflict, "SCOPE_CONFLICT",
        "shared.rs reservation must survive handoff"
    );
}

async fn assert_claims_active(env: &Env, expected: &[(&str, &str)], context: &str) {
    for &(tid, att) in expected {
        let task = env
            .ok(
                &env.team.coord_b,
                "task_get",
                json!({"project_id": PROJECT, "task_id": tid}),
            )
            .await;
        assert_eq!(
            task["active_attempt_id"], att,
            "{context} must not disturb active claim on {tid}"
        );
    }
}
