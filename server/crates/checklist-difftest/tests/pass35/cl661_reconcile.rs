//! Pass 35 CL-661 integration tests: canonical bounded write reconciliation across
//! all 6+1 outcomes and lost-reply recovery for work_claim, message_send,
//! task_create, and work_submit without leaking credentials or duplicating effects.

use crate::harness::{EPIC_PRIMARY, Mcp, OTHER_PROJECT, PROJECT, Pass35Env, TASK_A1, Value, json};
use reqwest::StatusCode;
use uuid::Uuid;

pub(crate) async fn run(env: &Pass35Env) {
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_beta = env.mcp(&env.worker_beta);

    let secrets_used = verify_four_ac2_lost_replies(env, &mut mcp_a).await;
    verify_http_error_reconciliation(env).await;
    verify_async_queued_accepted_and_uncertain(env, &mut mcp_a).await;
    verify_failed_and_expired_outcomes(env, &mut mcp_a).await;
    verify_unavailable_outcomes(env, &mut mcp_a, &mut mcp_beta, &secrets_used).await;
}

async fn verify_http_error_reconciliation(env: &Pass35Env) {
    let unadmitted = Uuid::new_v4().to_string();
    let msg = json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "cl661-unadmitted"});
    let (su, _, ru) = env.http_command(&env.worker_a, "message_send", &msg, (&unadmitted, None)).await;
    assert_eq!(su, StatusCode::CONFLICT, "{ru}");
    assert_eq!(ru["error"]["code"], "COMMAND_ADMISSION_REQUIRED", "{ru}");
    assert_eq!(ru["reconciliation"]["outcome"], "uncertain", "{ru}");
    assert_eq!(ru["reconciliation"]["definitive"], false, "{ru}");
    assert_eq!(ru["reconciliation"]["next_read"]["tool"], "command_status", "{ru}");

    let adm = env.mint_admission(&env.worker_a).await;
    let cmd = adm.command_id.to_string();
    let b1 = json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "cl661-idemp-1"});
    let (s1, _, r1) = env.http_command(&env.worker_a, "message_send", &b1, (&cmd, Some(adm.proof()))).await;
    assert_eq!(s1, StatusCode::OK, "{r1}");
    let b2 = json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "cl661-idemp-2"});
    let (s2, _, r2) = env.http_command(&env.worker_a, "message_send", &b2, (&cmd, Some(adm.proof()))).await;
    assert_eq!(s2, StatusCode::CONFLICT, "{r2}");
    assert_eq!(r2["error"]["code"], "IDEMPOTENCY_CONFLICT", "{r2}");
    assert_eq!(r2["reconciliation"]["outcome"], "failed", "{r2}");
    assert_eq!(r2["reconciliation"]["definitive"], true, "{r2}");
}

async fn verify_four_ac2_lost_replies(env: &Pass35Env, mcp_a: &mut Mcp) -> Vec<String> {
    let mut secrets = vec![env.worker_a.access_token.clone()];
    let (task_id, att_id, claim_token) = verify_lost_create_and_claim(env, mcp_a, &mut secrets).await;
    verify_lost_message_send(env, mcp_a, &task_id, &mut secrets).await;
    verify_lost_work_submit(env, mcp_a, (&task_id, &att_id, &claim_token), &mut secrets).await;
    assert_no_duplicate_ac2_rows(&env.fixture.pool, &task_id).await;
    secrets
}

async fn verify_lost_create_and_claim(env: &Pass35Env, mcp_a: &mut Mcp, secrets: &mut Vec<String>) -> (String, String, String) {
    let create_body = json!({
        "project_id": PROJECT, "epic_id": EPIC_PRIMARY,
        "title": "cl661-lost-reply-ticket", "brief": "Lost reply verification",
        "readiness": "ready",
        "acceptance": ["Verify reconciliation"]
    });
    let (create_cmd, r1) = execute_with_replay(env, "task_create", &create_body, secrets).await;
    let task_id = r1["data"]["id"].as_str().expect("created task id").to_owned();
    let cs_create = env
        .call_ok(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": create_cmd}))
        .await;
    assert_applied_reconciliation(&cs_create, "task_create", PROJECT, &create_cmd, secrets);

    let claim_body = json!({
        "project_id": PROJECT, "task_id": task_id,
        "phase": "implementation", "expected_revision": 1
    });
    let (claim_cmd, rc) = execute_with_replay(env, "work_claim", &claim_body, secrets).await;
    let att_id = rc["data"]["id"].as_str().expect("attempt id").to_owned();
    let claim_token = rc["data"]["claim_token"].as_str().expect("claim token").to_owned();
    secrets.push(claim_token.clone());
    let cs_claim = env
        .call_ok(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": claim_cmd}))
        .await;
    assert!(cs_claim["data"].get("claim_token").is_none(), "claim_token leaked: {cs_claim}");
    assert_applied_reconciliation(&cs_claim, "work_claim", PROJECT, &claim_cmd, secrets);
    (task_id, att_id, claim_token)
}

async fn verify_lost_message_send(env: &Pass35Env, mcp_a: &mut Mcp, task_id: &str, secrets: &mut Vec<String>) {
    let msg_body = json!({"project_id": PROJECT, "task_id": task_id, "body": "cl661-unique-msg"});
    let (msg_cmd, _) = execute_with_replay(env, "message_send", &msg_body, secrets).await;
    let cs_msg = env
        .call_ok(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": msg_cmd}))
        .await;
    assert_applied_reconciliation(&cs_msg, "message_send", PROJECT, &msg_cmd, secrets);
}

async fn verify_lost_work_submit(env: &Pass35Env, mcp_a: &mut Mcp, (task_id, att_id, claim_token): (&str, &str, &str), secrets: &mut Vec<String>) {
    let bytes = b"cl661-submit-evidence";
    let staged = env.reserve_upload(&env.worker_a, PROJECT, task_id, "ev.txt", bytes).await;
    env.put_staged(&staged.transfer, bytes).await;
    env.await_transfer_done(staged.upload_id).await;
    let added = env
        .call_ok(
            mcp_a,
            "attachment_add",
            json!({
                "project_id": PROJECT, "task_id": task_id, "staged_upload": staged.upload_id,
                "name": "ev.txt", "mode": "managed", "expected_sha256": staged.sha
            }),
        )
        .await;
    let art_id = added["data"]["id"].as_str().expect("artifact id").to_owned();
    let ctx = env.call_ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": task_id})).await;
    let sub_body = json!({
        "project_id": PROJECT, "attempt_id": att_id, "claim_token": claim_token,
        "expected_revision": ctx["task"]["revision"],
        "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {
            "kind": "artifact",
            "artifact_refs": [{"artifact_id": art_id, "sha256": staged.sha}],
            "checks": [{"name": "cl661_check", "result": "passed"}]
        },
        "acceptance_evidence": [{
            "item": 0,
            "evidence_refs": [{"kind": "attachment", "attachment_id": art_id, "sha256": staged.sha}]
        }]
    });
    let (sub_cmd, _) = execute_with_replay(env, "work_submit", &sub_body, secrets).await;
    let cs_sub = env
        .call_ok(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": sub_cmd}))
        .await;
    assert_applied_reconciliation(&cs_sub, "work_submit", PROJECT, &sub_cmd, secrets);
}

async fn execute_with_replay(env: &Pass35Env, method: &str, body: &Value, secrets: &mut Vec<String>) -> (String, Value) {
    let adm = env.mint_admission(&env.worker_a).await;
    let cmd_id = adm.command_id.to_string();
    secrets.push(adm.proof().to_owned());
    let (s1, _, r1) = env.http_command(&env.worker_a, method, body, (&cmd_id, Some(adm.proof()))).await;
    assert_eq!(s1, StatusCode::OK, "{method} first call: {r1}");
    let (s2, _, r2) = env.http_command(&env.worker_a, method, body, (&cmd_id, Some(adm.proof()))).await;
    assert_eq!(s2, StatusCode::OK, "{method} replay: {r2}");
    assert_eq!(r1["data"]["id"], r2["data"]["id"], "{method} replay id mismatch");
    assert_eq!(r1["data"]["manifest_id"], r2["data"]["manifest_id"], "{method} replay manifest mismatch");
    (cmd_id, r2)
}

async fn assert_no_duplicate_ac2_rows(pool: &sqlx::PgPool, task_id: &str) {
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND title='cl661-lost-reply-ticket'),
            (SELECT count(*) FROM checklist.attempts WHERE project_id=$1 AND task_id=$2),
            (SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND body='cl661-unique-msg'),
            (SELECT count(*) FROM checklist.manifests WHERE project_id=$1 AND task_id=$2)",
    )
    .bind(PROJECT)
    .bind(task_id)
    .fetch_one(pool)
    .await
    .expect("ac2 counts");
    assert_eq!(counts, (1, 1, 1, 1), "lost-reply recovery duplicated effects: {counts:?}");
}

async fn verify_async_queued_accepted_and_uncertain(env: &Pass35Env, mcp_a: &mut Mcp) {
    let queued = env
        .call_ok(mcp_a, "attachment_cleanup_preview", json!({"project_id": PROJECT, "task_id": TASK_A1}))
        .await;
    let cmd_id = queued["command_id"].as_str().expect("op cmd_id").to_owned();
    let op_id = Uuid::parse_str(queued["operation_id"].as_str().expect("op_id")).expect("op uuid");

    assert_queued_reconciliation(env, mcp_a, &cmd_id).await;
    assert_accepted_reconciliation(env, mcp_a, &cmd_id, op_id).await;
    assert_uncertain_reconciliation(env, mcp_a, &cmd_id, op_id).await;
}

async fn assert_queued_reconciliation(env: &Pass35Env, mcp_a: &mut Mcp, cmd_id: &str) {
    let cs_q = env
        .call_ok(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": cmd_id}))
        .await;
    assert_eq!(cs_q["reconciliation"]["outcome"], "queued", "{cs_q}");
    assert_ne!(cs_q["reconciliation"]["outcome"], "applied", "{cs_q}");
    assert_eq!(cs_q["reconciliation"]["definitive"], false, "{cs_q}");
    assert_eq!(cs_q["reconciliation"]["method"], "attachment_cleanup_preview", "{cs_q}");
    assert_eq!(cs_q["reconciliation"]["next_read"]["tool"], "operation_wait", "{cs_q}");
    assert_eq!(cs_q["reconciliation"]["stop_condition"]["stop"], false, "{cs_q}");
}

async fn assert_accepted_reconciliation(env: &Pass35Env, mcp_a: &mut Mcp, cmd_id: &str, op_id: Uuid) {
    sqlx::query("UPDATE checklist.operations SET state='running', started_at=clock_timestamp() WHERE id=$1")
        .bind(op_id)
        .execute(&env.fixture.pool)
        .await
        .expect("mark running");
    let cs_run = env
        .call_ok(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": cmd_id}))
        .await;
    assert_eq!(cs_run["reconciliation"]["outcome"], "accepted", "{cs_run}");
    assert_ne!(cs_run["reconciliation"]["outcome"], "applied", "{cs_run}");
    assert_eq!(cs_run["reconciliation"]["definitive"], false, "{cs_run}");
    assert_eq!(cs_run["reconciliation"]["next_read"]["tool"], "operation_wait", "{cs_run}");
}

async fn assert_uncertain_reconciliation(env: &Pass35Env, mcp_a: &mut Mcp, cmd_id: &str, op_id: Uuid) {
    sqlx::query(
        "UPDATE checklist.operations
         SET state='failed', recoverable=false, outcome_unknown=true,
             interruption_code='OPERATION_INTERRUPTED', terminal_at=clock_timestamp(),
             interruption_replay_until=clock_timestamp()+interval '30 days'
         WHERE id=$1",
    )
    .bind(op_id)
    .execute(&env.fixture.pool)
    .await
    .expect("mark uncertain");
    let cs_unc = env
        .call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": cmd_id}))
        .await;
    assert_eq!(cs_unc["reconciliation"]["outcome"], "uncertain", "{cs_unc}");
    assert_eq!(cs_unc["reconciliation"]["definitive"], false, "{cs_unc}");
    assert_eq!(cs_unc["reconciliation"]["next_read"]["tool"], "command_status", "{cs_unc}");
    assert_eq!(cs_unc["reconciliation"]["stop_condition"]["stop"], false, "{cs_unc}");
}

async fn verify_failed_and_expired_outcomes(env: &Pass35Env, mcp_a: &mut Mcp) {
    verify_failed_outcome(env, mcp_a).await;
    verify_expired_outcome(env, mcp_a).await;
}

async fn verify_failed_outcome(env: &Pass35Env, mcp_a: &mut Mcp) {
    let fail_adm = env.mint_admission(&env.worker_a).await;
    let fail_cmd = fail_adm.command_id.to_string();
    let stale_body = json!({
        "project_id": PROJECT, "task_id": TASK_A1, "title": "Should conflict", "expected_revision": 999
    });
    let (sf, _, rf) = env
        .http_command(&env.worker_a, "task_edit", &stale_body, (&fail_cmd, Some(fail_adm.proof())))
        .await;
    assert_eq!(sf, StatusCode::PRECONDITION_FAILED, "{rf}");
    let cs_fail = env
        .call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": fail_cmd}))
        .await;
    assert_eq!(cs_fail["reconciliation"]["outcome"], "failed", "{cs_fail}");
    assert_eq!(cs_fail["reconciliation"]["definitive"], true, "{cs_fail}");
    assert_eq!(cs_fail["reconciliation"]["method"], "task_edit", "{cs_fail}");
    assert_eq!(cs_fail["reconciliation"]["stop_condition"]["stop"], true, "{cs_fail}");
}

async fn verify_expired_outcome(env: &Pass35Env, mcp_a: &mut Mcp) {
    let exp_adm = env.mint_admission(&env.worker_a).await;
    let exp_cmd = exp_adm.command_id.to_string();
    let ok_body = json!({"project_id": PROJECT, "task_id": TASK_A1, "body": "cl661-expiring-msg"});
    let (se, _, _) = env
        .http_command(&env.worker_a, "message_send", &ok_body, (&exp_cmd, Some(exp_adm.proof())))
        .await;
    assert_eq!(se, StatusCode::OK);
    sqlx::query(
        "UPDATE checklist.commands
         SET state='expired', result=NULL, payload_id=NULL,
             replay_until=clock_timestamp()-interval '1 minute'
         WHERE principal=$1 AND command_id=$2",
    )
    .bind(&env.worker_a.issuer_id)
    .bind(&exp_cmd)
    .execute(&env.fixture.pool)
    .await
    .expect("expire command");
    let cs_exp = env
        .call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": exp_cmd}))
        .await;
    assert_eq!(cs_exp["error"]["code"], "COMMAND_RESULT_EXPIRED", "{cs_exp}");
    assert_eq!(cs_exp["reconciliation"]["outcome"], "expired", "{cs_exp}");
    assert_eq!(cs_exp["reconciliation"]["definitive"], false, "{cs_exp}");
    assert_eq!(cs_exp["reconciliation"]["stop_condition"]["stop"], true, "{cs_exp}");
    assert_eq!(cs_exp["reconciliation"]["stop_condition"]["reason"], "receipt_expired", "{cs_exp}");
}

async fn verify_unavailable_outcomes(env: &Pass35Env, mcp_a: &mut Mcp, mcp_beta: &mut Mcp, secrets: &[String]) {
    let missing_id = Uuid::new_v4().to_string();
    let nf = env
        .call_err(mcp_beta, "command_status", json!({"project_id": OTHER_PROJECT, "command_id": missing_id}))
        .await;
    assert_eq!(nf["error"]["code"], "NOT_FOUND", "{nf}");
    assert_unavailable_stopped(&nf, "not_found", secrets);

    let big_cmd = seed_oversized_batch_receipt(env).await;
    let big = env
        .call_err(mcp_a, "command_status", json!({"project_id": PROJECT, "command_id": big_cmd}))
        .await;
    assert_eq!(big["error"]["code"], "RECEIPT_UNAVAILABLE", "{big}");
    assert_eq!(big["error"]["details"]["reason"], "result_too_large", "{big}");
    assert_unavailable_stopped(&big, "receipt_unavailable", secrets);

    verify_revoked_authority_outcome(env, mcp_a, secrets).await;
}

async fn verify_revoked_authority_outcome(env: &Pass35Env, mcp_a: &mut Mcp, secrets: &[String]) {
    let other_adm = env.mint_admission(&env.worker_a).await;
    let other_cmd = other_adm.command_id.to_string();
    let other_body = json!({"project_id": OTHER_PROJECT, "epic_id": "p35-epic-b", "title": "Other proj task"});
    let (so, _, ro) = env
        .http_command(&env.worker_a, "task_create", &other_body, (&other_cmd, Some(other_adm.proof())))
        .await;
    assert_eq!(so, StatusCode::OK, "{ro}");
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp()
         WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(OTHER_PROJECT)
    .bind(&env.worker_a.issuer_id)
    .execute(&env.fixture.pool)
    .await
    .expect("revoke other project grant");
    let auth_err = env
        .call_err(mcp_a, "command_status", json!({"project_id": OTHER_PROJECT, "command_id": other_cmd}))
        .await;
    assert_eq!(auth_err["error"]["code"], "FORBIDDEN", "{auth_err}");
    assert_unavailable_stopped(&auth_err, "authority_changed", secrets);
    assert!(auth_err["reconciliation"].get("project_id").is_none(), "must hide revoked project_id: {auth_err}");
}

async fn seed_oversized_batch_receipt(env: &Pass35Env) -> String {
    let cmd_id = Uuid::new_v4().to_string();
    let pad = "x".repeat(380);
    let results: Vec<Value> = (0..4200)
        .map(|i| json!({"task_id": format!("t-{i:04}"), "outcome": "ok", "pad": pad}))
        .collect();
    let big_result = json!({"batch_id": "cl661-big-batch", "results": results});
    sqlx::query(
        "INSERT INTO checklist.commands
         (principal,command_id,project_id,method,legacy_digest,state,semantic_committed,
          result,terminal_at,replay_until)
         VALUES($1,$2,$3,'message_send','cl661-big','succeeded',true,$4,
                clock_timestamp(),clock_timestamp()+interval '30 days')",
    )
    .bind(&env.worker_a.issuer_id)
    .bind(&cmd_id)
    .bind(PROJECT)
    .bind(big_result)
    .execute(&env.fixture.pool)
    .await
    .expect("insert oversized batch receipt");
    cmd_id
}

fn assert_applied_reconciliation(wire: &Value, method: &str, project_id: &str, command_id: &str, secrets: &[String]) {
    let rec = &wire["reconciliation"];
    assert_eq!(rec["outcome"], "applied", "{wire}");
    assert_eq!(rec["definitive"], true, "{wire}");
    assert_eq!(rec["method"], method, "{wire}");
    assert_eq!(rec["project_id"], project_id, "{wire}");
    assert_eq!(rec["command_id"], command_id, "{wire}");
    assert_eq!(rec["identity_scope"], json!({"audience": "agent"}), "{wire}");
    assert!(rec["next_read"]["tool"].is_string(), "{wire}");
    assert_eq!(rec["stop_condition"]["stop"], true, "{wire}");
    assert_credential_free(wire, secrets);
}

fn assert_unavailable_stopped(wire: &Value, reason: &str, secrets: &[String]) {
    let rec = &wire["reconciliation"];
    assert_eq!(rec["outcome"], "unavailable", "{wire}");
    assert_eq!(rec["definitive"], false, "{wire}");
    assert_eq!(rec["stop_condition"]["stop"], true, "{wire}");
    assert_eq!(rec["stop_condition"]["reason"], reason, "{wire}");
    assert_eq!(rec["identity_scope"], json!({"audience": "agent"}), "{wire}");
    assert!(rec["next_read"]["tool"].is_string(), "{wire}");
    assert_credential_free(wire, secrets);
}

fn assert_credential_free(wire: &Value, secrets: &[String]) {
    let raw = wire.to_string();
    for secret in secrets {
        assert!(!raw.contains(secret), "reconciliation leaked credential material");
    }
}
