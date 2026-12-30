//! Live PostgreSQL 19 verification for Symptoms 1–3:
//! - Still-running writer (waiting, no automatic takeover, cooperative handoff, reasoned takeover)
//! - Lost `claim_token` (`STALE_CLAIM`, `CLAIM_RECOVERY_REQUIRED`, `SCOPE_CONFLICT`, self-takeover)
//! - Operation timeout / unknown outcome (admitted replay zero-duplicate effect,
//!   `IDEMPOTENCY_CONFLICT`, `COMMAND_ADMISSION_REQUIRED`, `OPERATION_NOT_FOUND`)

use super::harness::{
    EPIC_ID, RecoveryEnv, TASK_TAKEOVER, TASK_TOKEN, TASK_WRITER, assert_no_secret_exposure,
};
use crate::suite_pass40_cl731::identity_fixture::PROJECT;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) async fn run_still_running_handoff_and_takeover(env: &RecoveryEnv) {
    let (att_a, tok_a, _) = env.claim_impl(&env.worker_a, TASK_WRITER).await;
    let secrets = [tok_a.as_str(), env.worker_a.access_token.as_str()];

    env.ok(
        &env.worker_a,
        "work_checkpoint",
        json!({
            "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a,
            "progress": "Compiling tests", "waiting_for_resource": "pg-slot"
        }),
    )
    .await;

    verify_first_reads_and_no_auto_takeover(env, &secrets).await;
    verify_cooperative_handoff_success_and_secret_refusal(env, (&att_a, &tok_a), &secrets).await;
    verify_reasoned_takeover(env).await;
}

async fn verify_first_reads_and_no_auto_takeover(env: &RecoveryEnv, secrets: &[&str]) {
    let resume = env
        .ok(
            &env.worker_b,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WRITER}),
        )
        .await;
    assert_eq!(resume["resume_state"], "different_holder", "{resume}");
    assert_no_secret_exposure(&resume, secrets);

    let health = env
        .ok(
            &env.coordinator,
            "work_health_get",
            json!({"project_id": PROJECT, "task_id": TASK_WRITER}),
        )
        .await;
    assert_no_secret_exposure(&health, secrets);

    // Refusal 1: work_claim on an actively held ticket refuses CLAIM_CONFLICT (no auto-takeover).
    let conflict = env
        .err(
            &env.worker_b,
            "work_claim",
            json!({"project_id": PROJECT, "task_id": TASK_WRITER, "expected_revision": 2}),
        )
        .await;
    assert_eq!(conflict["error"]["code"], "CLAIM_CONFLICT", "{conflict}");
    assert_eq!(conflict["recovery"]["next_action"]["tool"], "task_context");
    assert_no_secret_exposure(&conflict, secrets);

    // Refusal 2: work_takeover with blank reason refuses INVALID_INPUT.
    let blank = env
        .err(
            &env.worker_b,
            "work_takeover",
            json!({
                "project_id": PROJECT, "task_id": TASK_WRITER,
                "expected_revision": 2, "reason": "   "
            }),
        )
        .await;
    assert_eq!(blank["error"]["code"], "INVALID_INPUT", "{blank}");
}

async fn verify_cooperative_handoff_success_and_secret_refusal(
    env: &RecoveryEnv,
    (att_a, tok_a): (&str, &str),
    secrets: &[&str],
) {
    let prep = env
        .ok(
            &env.worker_a,
            "work_handoff_prepare",
            json!({
                "project_id": PROJECT, "task_id": TASK_WRITER,
                "target_session_id": env.worker_b.issuer_id
            }),
        )
        .await;
    assert_no_secret_exposure(&prep, secrets);

    // Refusal: pasting claim_token into handoff summary is refused (no secret exposure).
    let leaked_offer = env
        .err(
            &env.worker_a,
            "work_handoff_offer",
            json!({
                "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a,
                "target_session_id": env.worker_b.issuer_id,
                "summary": format!("Take over with token {tok_a}")
            }),
        )
        .await;
    assert_eq!(
        leaked_offer["error"]["code"], "INVALID_INPUT",
        "{leaked_offer}"
    );
    assert_no_secret_exposure(&leaked_offer, secrets);
    accept_clean_handoff(env, (att_a, tok_a)).await;
}

async fn accept_clean_handoff(env: &RecoveryEnv, (att_a, tok_a): (&str, &str)) {
    let offer = env
        .ok(
            &env.worker_a,
            "work_handoff_offer",
            json!({
                "project_id": PROJECT, "attempt_id": att_a, "claim_token": tok_a,
                "target_session_id": env.worker_b.issuer_id,
                "summary": "Unit tests green; handing off final check."
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(offer["transfer_kind"], "proposed_transfer");

    let accepted = env
        .ok(
            &env.worker_b,
            "work_handoff_accept",
            json!({
                "project_id": PROJECT, "offer_id": offer["id"], "expected_revision": 1
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(accepted["transfer_kind"], "accepted_transfer");

    let stale = env
        .err(
            &env.worker_a,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": att_a,
                "claim_token": tok_a, "progress": "late write"
            }),
        )
        .await;
    assert_eq!(stale["error"]["code"], "STALE_CLAIM");
}

async fn verify_reasoned_takeover(env: &RecoveryEnv) {
    let (att_a, tok_a, _) = env.claim_impl(&env.worker_a, TASK_TAKEOVER).await;

    let taken = env
        .ok(
            &env.worker_b,
            "work_takeover",
            json!({
                "project_id": PROJECT, "task_id": TASK_TAKEOVER, "expected_revision": 2,
                "reason": "Verified prior worker stopped on host; continuing under coordinator direction."
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(taken["transfer_kind"], "takeover");
    assert_ne!(taken["id"], att_a);

    let old_err = env
        .err(
            &env.worker_a,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": att_a,
                "claim_token": tok_a, "progress": "stale after takeover"
            }),
        )
        .await;
    assert_eq!(old_err["error"]["code"], "STALE_CLAIM");
}

pub(crate) async fn run_lost_claim_token_recovery(env: &RecoveryEnv) {
    let (att, real_tok, _) = env.claim_impl(&env.worker_a, TASK_TOKEN).await;
    let secrets = [real_tok.as_str(), env.worker_a.access_token.as_str()];
    verify_lost_token_refusals(env, &att, &secrets).await;
    verify_lost_token_self_takeover(env, &real_tok, &secrets).await;
}

async fn verify_lost_token_refusals(env: &RecoveryEnv, att: &str, secrets: &[&str]) {
    let stale = env
        .err(
            &env.worker_a,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": att,
                "claim_token": "0".repeat(64), "progress": "retry with lost token"
            }),
        )
        .await;
    assert_eq!(stale["error"]["code"], "STALE_CLAIM");
    let stale_next = &stale["recovery"]["next_action"];
    assert!(
        matches!(
            stale_next["tool"].as_str(),
            Some("task_list" | "work_resume")
        ),
        "{stale}"
    );
    assert_eq!(stale_next["callable"], true);
    assert_no_secret_exposure(&stale, secrets);
    env.ok(
        &env.worker_a,
        stale_next["tool"].as_str().unwrap(),
        stale_next["arguments"].clone(),
    )
    .await;

    let rec = env
        .err(
            &env.worker_a,
            "work_claim",
            json!({"project_id": PROJECT, "task_id": TASK_TOKEN, "expected_revision": 2}),
        )
        .await;
    assert_eq!(rec["error"]["code"], "CLAIM_RECOVERY_REQUIRED");
    assert_eq!(rec["recovery"]["next_action"]["tool"], "work_takeover");
    assert_eq!(rec["recovery"]["next_action"]["callable"], false);
    assert_eq!(
        rec["recovery"]["next_action"]["next_read"]["tool"],
        "work_resume"
    );
    assert_no_secret_exposure(&rec, secrets);
}

async fn verify_lost_token_self_takeover(env: &RecoveryEnv, real_tok: &str, secrets: &[&str]) {
    let resume = env
        .ok(
            &env.worker_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_TOKEN}),
        )
        .await;
    assert_eq!(resume["resume_state"], "valid_continuation");
    assert_eq!(resume["holder"]["current"]["is_caller"], true);
    assert_eq!(resume["claim_state"]["holder_is_caller"], true);
    assert_no_secret_exposure(&resume, secrets);

    let scope_err = env
        .err(
            &env.worker_a,
            "work_takeover",
            json!({
                "project_id": PROJECT, "task_id": TASK_TOKEN, "expected_revision": 2,
                "reason": "Change lane during self-recovery",
                "lane_scopes": [{"lane_id": "extra-lane", "units": 1}]
            }),
        )
        .await;
    assert_eq!(scope_err["error"]["code"], "SCOPE_CONFLICT");

    let recovered = env
        .ok(
            &env.worker_a,
            "work_takeover",
            json!({
                "project_id": PROJECT, "task_id": TASK_TOKEN,
                "expected_revision": 2, "reason": "Recover lost claim token."
            }),
        )
        .await["data"]
        .clone();
    let new_tok = recovered["claim_token"].as_str().unwrap();
    assert_ne!(new_tok, real_tok);
    env.ok(
        &env.worker_a,
        "work_checkpoint",
        json!({
            "project_id": PROJECT, "attempt_id": recovered["id"],
            "claim_token": new_tok, "progress": "Resumed cleanly with fresh token"
        }),
    )
    .await;
}

pub(crate) async fn run_timeout_unknown_outcome_and_replay_idempotency(env: &RecoveryEnv) {
    let before = env.ticket_count().await;
    verify_unadmitted_and_missing_operation(env, before).await;
    verify_admitted_replay_and_idempotency_conflict(env, before).await;
}

async fn verify_unadmitted_and_missing_operation(env: &RecoveryEnv, before: i64) {
    let unadmitted = env
        .raw_mcp(
            &env.worker_a,
            "task_create",
            json!({
                "project_id": PROJECT, "epic_id": EPIC_ID,
                "title": "Unadmitted Ticket", "command_id": Uuid::new_v4().to_string()
            }),
            json!({}),
        )
        .await;
    assert_eq!(unadmitted["isError"], true, "{unadmitted}");
    assert_eq!(
        unadmitted["structuredContent"]["error"]["code"],
        "COMMAND_ADMISSION_REQUIRED"
    );
    assert_eq!(env.ticket_count().await, before);

    let missing_op = env
        .err(
            &env.worker_a,
            "operation_wait",
            json!({"project_id": PROJECT, "operation_id": Uuid::new_v4().to_string()}),
        )
        .await;
    let next_tool = missing_op["recovery"]["next_action"]["tool"]
        .as_str()
        .unwrap_or_default();
    assert!(
        matches!(next_tool, "command_status" | "service_info"),
        "{missing_op}"
    );
}

async fn verify_admitted_replay_and_idempotency_conflict(env: &RecoveryEnv, before: i64) {
    let (cmd_id, proof) = env.mint_agent(&env.worker_a).await;
    let args = json!({
        "project_id": PROJECT, "epic_id": EPIC_ID,
        "title": "Admitted Replay Guard", "command_id": cmd_id
    });
    let meta = json!({"checklist/command-admission": proof});
    let first = env
        .raw_mcp(&env.worker_a, "task_create", args.clone(), meta.clone())
        .await;
    assert_ne!(first["isError"], true, "{first}");
    let created_id = first["structuredContent"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(env.ticket_count().await, before + 1);

    let status = env
        .ok(
            &env.worker_a,
            "command_status",
            json!({"project_id": PROJECT, "command_id": cmd_id}),
        )
        .await;
    assert_eq!(
        (
            &status["command_outcome"],
            &status["reconciliation"]["outcome"],
            &status["reconciliation"]["stop_condition"]["stop"],
            &status["data"]["id"],
        ),
        (
            &json!("succeeded"),
            &json!("applied"),
            &json!(true),
            &json!(created_id),
        ),
        "{status}"
    );

    let replay = env
        .raw_mcp(&env.worker_a, "task_create", args, meta.clone())
        .await;
    assert_eq!(replay["structuredContent"]["data"]["id"], created_id);
    assert_eq!(env.ticket_count().await, before + 1);
    assert_mutated_command_id_refused(env, &cmd_id, meta, before + 1).await;
}

async fn assert_mutated_command_id_refused(
    env: &RecoveryEnv,
    cmd_id: &str,
    meta: Value,
    expected_count: i64,
) {
    let mutated: Value = env
        .raw_mcp(
            &env.worker_a,
            "task_create",
            json!({
                "project_id": PROJECT, "epic_id": EPIC_ID,
                "title": "Mutated Title", "command_id": cmd_id
            }),
            meta,
        )
        .await;
    assert_eq!(mutated["isError"], true, "{mutated}");
    assert_eq!(
        mutated["structuredContent"]["error"]["code"],
        "IDEMPOTENCY_CONFLICT"
    );
    assert_eq!(
        mutated["structuredContent"]["recovery"]["next_action"]["tool"],
        "command_status"
    );
    assert_eq!(env.ticket_count().await, expected_count);
}
