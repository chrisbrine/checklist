//! Live PostgreSQL 19 verification of `STALE_CLAIM` cause differentiation and guidance (CL-839).

use super::env::{
    Cl839Env, TASK_CONV, TASK_ENDED, TASK_GEN, TASK_OTHER, TASK_TAKEN, assert_secrets_absent,
};
use crate::suite_pass40_cl839::identity_fixture::PROJECT;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

pub(crate) async fn run_stale_claim_causes(env: &mut Cl839Env) {
    let mut binding_a = env.claude_binding("cl839-ws-1", "cl839-root-1", "cl839-stale-a");
    let worker_a = env.enroll_primary(&binding_a).await;
    let worker_b = env
        .enroll_primary(&env.claude_binding("cl839-ws-1", "cl839-root-1", "cl839-stale-b"))
        .await;

    verify_another_holder(env, &worker_a, &worker_b).await;
    verify_same_conversation_second_session(env, &worker_a).await;
    verify_released_attempt(env, &worker_a).await;
    verify_taken_over_attempt(env, &worker_a, &worker_b).await;
    verify_same_session_changed_generation(env, &mut binding_a, worker_a).await;
}

async fn verify_another_holder(env: &Cl839Env, holder: &Credentials, other: &Credentials) {
    let (att, tok, rev) = env.claim_task(holder, TASK_OTHER).await;
    let secrets = [
        tok.as_str(),
        holder.access_token.as_str(),
        other.access_token.as_str(),
    ];
    let err = env
        .err(
            other,
            "work_checkpoint",
            json!({
                "project_id": PROJECT,
                "attempt_id": att,
                "claim_token": "0".repeat(64),
                "progress": "wrong holder"
            }),
        )
        .await;
    assert_eq!(err["error"]["code"], "STALE_CLAIM", "{err}");
    let d = &err["error"]["details"];
    assert_eq!(d["stale_reason"], "another_holder", "{err}");
    assert_eq!(d["same_conversation"], false);
    assert_eq!(d["holder_is_caller"], false);
    assert_eq!(d["holder_session_id"], holder.issuer_id);
    assert_eq!(d["task_id"], TASK_OTHER);
    assert_eq!(d["current_revision"], rev);
    let next = &err["recovery"]["next_action"];
    assert_eq!(next["tool"], "task_context", "{err}");
    assert_eq!(next["callable"], true);
    assert_eq!(next["arguments"]["task_id"], TASK_OTHER);
    assert!(next["action_template"].is_null());
    assert_secrets_absent(&err, &secrets);
    env.ok(other, "task_context", next["arguments"].clone())
        .await;
}

async fn verify_stale_token(env: &Cl839Env, holder: &Credentials, att: &str, tok: &str) {
    let err = env
        .err(
            holder,
            "work_checkpoint",
            json!({
                "project_id": PROJECT,
                "attempt_id": att,
                "claim_token": "0".repeat(64),
                "progress": "wrong token on active holder"
            }),
        )
        .await;
    assert_eq!(err["error"]["code"], "STALE_CLAIM", "{err}");
    assert_eq!(err["error"]["details"]["stale_reason"], "stale_token");
    assert_eq!(err["error"]["details"]["holder_is_caller"], true);
    assert_secrets_absent(&err, &[tok, &holder.access_token]);
}

async fn verify_same_conversation_second_session(env: &Cl839Env, holder: &Credentials) {
    let (att, tok, rev) = env.claim_task(holder, TASK_CONV).await;
    verify_stale_token(env, holder, &att, &tok).await;

    // Enroll a distinct session row and bind its verified native_conversation_id to
    // match `holder` to exercise cross-session same-conversation detection.
    let second_binding = env.claude_binding("cl839-ws-2", "cl839-root-2", "cl839-stale-a-split");
    let second = env.enroll_secondary(&second_binding).await;
    assert_ne!(second.issuer_id, holder.issuer_id);
    sqlx::query("UPDATE checklist.sessions SET native_conversation_id = $2 WHERE id = $1")
        .bind(&second.issuer_id)
        .bind("cl839-stale-a")
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    let secrets = [
        tok.as_str(),
        holder.access_token.as_str(),
        second.access_token.as_str(),
    ];

    let err = checkpoint_stale(env, &second, &att, &tok, "new session of same conversation").await;
    let d = &err["error"]["details"];
    assert_eq!(d["stale_reason"], "same_conversation_new_session", "{err}");
    assert_eq!(d["same_conversation"], true);
    assert_eq!(d["holder_session_id"], holder.issuer_id);
    assert_eq!(d["caller_session_id"], second.issuer_id);
    assert_eq!(d["current_revision"], rev);
    assert_takeover_guidance(env, &second, &err, TASK_CONV, rev).await;
    assert_secrets_absent(&err, &secrets);
}

async fn verify_same_session_changed_generation(
    env: &Cl839Env,
    binding_a: &mut checklist_domain::identity::BrokerBinding,
    holder: Credentials,
) {
    let (att, tok, rev) = env.claim_task(&holder, TASK_GEN).await;
    // Narrow role on re-enrollment so generation rotates without carrying the active attempt.
    assert!(binding_a.roles.remove("reviewer"));
    let rotated = env.enroll_primary(binding_a).await;
    assert_eq!(rotated.issuer_id, holder.issuer_id);
    assert_ne!(rotated.issuer_generation, holder.issuer_generation);
    let secrets = [tok.as_str(), rotated.access_token.as_str()];

    let err = checkpoint_stale(env, &rotated, &att, &tok, "after fenced generation change").await;
    let d = &err["error"]["details"];
    assert_eq!(d["stale_reason"], "same_conversation_new_session", "{err}");
    assert_eq!(d["same_conversation"], true);
    assert_eq!(d["holder_is_caller"], true);
    assert_takeover_guidance(env, &rotated, &err, TASK_GEN, rev).await;
    assert_secrets_absent(&err, &secrets);

    // Executing the suggested work_takeover recovers the claim cleanly.
    let mut args = err["recovery"]["next_action"]["action_template"]["arguments"].clone();
    args["reason"] = json!("Recover claim after session generation fence");
    let taken = env.ok(&rotated, "work_takeover", args).await["data"].clone();
    assert_ne!(taken["id"], att);
}

async fn checkpoint_stale(
    env: &Cl839Env,
    caller: &Credentials,
    att: &str,
    tok: &str,
    progress: &str,
) -> Value {
    let err = env
        .err(
            caller,
            "work_checkpoint",
            json!({
                "project_id": PROJECT,
                "attempt_id": att,
                "claim_token": tok,
                "progress": progress
            }),
        )
        .await;
    assert_eq!(err["error"]["code"], "STALE_CLAIM", "{err}");
    err
}

async fn verify_released_attempt(env: &Cl839Env, worker_a: &Credentials) {
    let (att_rel, tok_rel, _) = env.claim_task(worker_a, TASK_ENDED).await;
    env.ok(
        worker_a,
        "work_release",
        json!({
            "project_id": PROJECT,
            "attempt_id": att_rel,
            "claim_token": tok_rel,
            "reason": "Pause work"
        }),
    )
    .await;
    let rel_err = env
        .err(
            worker_a,
            "work_checkpoint",
            json!({
                "project_id": PROJECT,
                "attempt_id": att_rel,
                "claim_token": tok_rel,
                "progress": "after release"
            }),
        )
        .await;
    assert_eq!(rel_err["error"]["code"], "STALE_CLAIM", "{rel_err}");
    assert_eq!(
        rel_err["error"]["details"]["stale_reason"], "ended_attempt",
        "{rel_err}"
    );
    assert_eq!(rel_err["error"]["details"]["attempt_state"], "released");
    let next = &rel_err["recovery"]["next_action"];
    assert_eq!(next["tool"], "work_resume", "{rel_err}");
    assert_eq!(next["callable"], true);
    assert_eq!(next["action_template"]["tool"], "work_claim", "{rel_err}");
    assert_secrets_absent(&rel_err, &[&tok_rel, &worker_a.access_token]);
    env.ok(worker_a, "work_resume", next["arguments"].clone())
        .await;
}

async fn verify_taken_over_attempt(env: &Cl839Env, worker_a: &Credentials, worker_b: &Credentials) {
    let (att_old, tok_old, rev) = env.claim_task(worker_a, TASK_TAKEN).await;
    let taken = env
        .ok(
            worker_b,
            "work_takeover",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_TAKEN,
                "expected_revision": rev,
                "reason": "Continue stalled work"
            }),
        )
        .await["data"]
        .clone();
    let old_err = env
        .err(
            worker_a,
            "work_checkpoint",
            json!({
                "project_id": PROJECT,
                "attempt_id": att_old,
                "claim_token": tok_old,
                "progress": "after takeover"
            }),
        )
        .await;
    assert_eq!(old_err["error"]["code"], "STALE_CLAIM", "{old_err}");
    assert_eq!(
        old_err["error"]["details"]["stale_reason"], "ended_attempt",
        "{old_err}"
    );
    assert_eq!(old_err["error"]["details"]["attempt_state"], "taken_over");
    assert_eq!(
        old_err["error"]["details"]["current_attempt_id"],
        taken["id"]
    );
    assert!(old_err["recovery"]["next_action"]["action_template"].is_null());
    assert_secrets_absent(&old_err, &[&tok_old, &worker_a.access_token]);
}

async fn assert_takeover_guidance(
    env: &Cl839Env,
    caller: &Credentials,
    err: &Value,
    task_id: &str,
    rev: i64,
) {
    let next = &err["recovery"]["next_action"];
    assert_eq!(next["tool"], "work_resume", "{err}");
    assert_eq!(next["callable"], true);
    assert_eq!(next["arguments"]["task_id"], task_id);
    assert_eq!(next["action_template"]["tool"], "work_takeover", "{err}");
    assert_eq!(
        next["action_template"]["arguments"]["expected_revision"],
        rev
    );
    assert_eq!(next["missing_inputs"][0]["field"], "reason");
    env.ok(caller, "work_resume", next["arguments"].clone())
        .await;
}
