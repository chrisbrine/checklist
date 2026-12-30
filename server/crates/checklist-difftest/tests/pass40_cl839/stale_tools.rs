//! Live PG 19 regression tests for `STALE_CLAIM` across `work_release`, `work_submit`,
//! `work_submit_prepare`, `work_source_capture`, `review_evidence_add`, `review_record`,
//! and `review_prepare_assessment` (CL-839 f-1).

use super::{
    env::{Cl839Env, TASK_FLOW, TASK_OWNER, assert_secrets_absent},
    stale_capture::{
        assert_another_holder, assert_ended, assert_same_conv_takeover, capture_stale, pass_draft,
        release_args, submit_args,
    },
};
use crate::suite_pass40_cl839::identity_fixture::PROJECT;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) async fn run_stale_claim_across_tools(env: &mut Cl839Env) {
    let worker_a = env
        .enroll_primary(&env.claude_binding("cl839-ws-1", "cl839-root-1", "cl839-tools-a"))
        .await;
    let worker_a2 = env
        .enroll_secondary(&env.claude_binding("cl839-ws-2", "cl839-root-2", "cl839-tools-a2"))
        .await;
    sqlx::query("UPDATE checklist.sessions SET native_conversation_id = $2 WHERE id = $1")
        .bind(&worker_a2.issuer_id)
        .bind("cl839-tools-a")
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    let worker_b = env
        .enroll_primary(&env.claude_binding("cl839-ws-1", "cl839-root-1", "cl839-tools-b"))
        .await;
    let reviewer_c = env
        .enroll_primary(&env.claude_binding("cl839-ws-1", "cl839-root-1", "cl839-tools-c"))
        .await;

    verify_impl_tools(env, &worker_a, &worker_a2, &worker_b).await;
    verify_owner_held(env, &worker_b).await;
    verify_review_and_done_tools(env, &worker_a, &worker_b, &reviewer_c).await;
}

async fn verify_impl_tools(env: &Cl839Env, a: &Credentials, a2: &Credentials, b: &Credentials) {
    let (att, tok, rev) = env.claim_task(a, TASK_FLOW).await;
    let secrets = [
        tok.as_str(),
        a.access_token.as_str(),
        b.access_token.as_str(),
    ];
    for (tool, args) in [
        ("work_release", release_args(&att, &tok)),
        ("work_submit", submit_args(TASK_FLOW, &att, &tok, rev)),
        (
            "work_submit_prepare",
            json!({"project_id": PROJECT, "task_id": TASK_FLOW}),
        ),
    ] {
        let err = env.err(b, tool, args).await;
        assert_another_holder(&err, TASK_FLOW, rev, Some(&a.issuer_id), false);
        assert_secrets_absent(&err, &secrets);
    }
    let cap_other = capture_stale(
        env,
        b,
        (TASK_FLOW, &att, rev, 1, "cl839-ws-1", "cl839-root-1"),
    )
    .await;
    assert_eq!(cap_other["stale_reason"], "another_holder", "{cap_other}");
    assert_eq!(cap_other["task_id"], TASK_FLOW);
    assert_eq!(cap_other["current_revision"], rev);

    verify_same_conv_tools(env, a2, (&att, &tok, rev)).await;
    verify_released_tools(env, a, (&att, &tok, rev)).await;
}

async fn verify_same_conv_tools(
    env: &Cl839Env,
    a2: &Credentials,
    (att, tok, rev): (&str, &str, i64),
) {
    for (tool, args) in [
        ("work_release", release_args(att, tok)),
        ("work_submit", submit_args(TASK_FLOW, att, tok, rev)),
    ] {
        let err = env.err(a2, tool, args).await;
        assert_same_conv_takeover(&err, TASK_FLOW, rev);
    }
    let cap_conv = capture_stale(
        env,
        a2,
        (TASK_FLOW, att, rev, 1, "cl839-ws-2", "cl839-root-2"),
    )
    .await;
    assert_eq!(
        cap_conv["stale_reason"], "same_conversation_new_session",
        "{cap_conv}"
    );
    assert_eq!(cap_conv["recovery_tool"], "work_takeover");
    assert_eq!(cap_conv["current_revision"], rev);
}

async fn verify_released_tools(
    env: &Cl839Env,
    a: &Credentials,
    (att, tok, rev): (&str, &str, i64),
) {
    let cap_drift = capture_stale(
        env,
        a,
        (TASK_FLOW, att, rev + 99, 1, "cl839-ws-1", "cl839-root-1"),
    )
    .await;
    assert_eq!(cap_drift["stale_reason"], "ended_attempt", "{cap_drift}");
    assert_eq!(cap_drift["attempt_state"], "active");
    assert_eq!(cap_drift["current_revision"], rev);

    let released = env.ok(a, "work_release", release_args(att, tok)).await["data"].clone();
    let rev_rel = released["revision"].as_i64().unwrap();
    for (tool, args) in [
        ("work_release", release_args(att, tok)),
        ("work_submit", submit_args(TASK_FLOW, att, tok, rev_rel)),
    ] {
        let err = env.err(a, tool, args).await;
        assert_ended(&err, TASK_FLOW, rev_rel, "released", Some("work_claim"));
    }
    let cap_rel = capture_stale(
        env,
        a,
        (TASK_FLOW, att, rev_rel, 1, "cl839-ws-1", "cl839-root-1"),
    )
    .await;
    assert_eq!(cap_rel["stale_reason"], "ended_attempt", "{cap_rel}");
    assert_eq!(cap_rel["attempt_state"], "released");
    assert_eq!(cap_rel["current_revision"], rev_rel);
}

async fn verify_owner_held(env: &Cl839Env, agent: &Credentials) {
    let owner_att = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.attempts
         (project_id,id,revision,task_id,session_id,principal,phase,state,started_at,health_progress_at,
          details,authority_incarnation,authority_epoch)
         SELECT $1,$2,1,$3,NULL,'owner-user','implementation','active',statement_timestamp(),statement_timestamp(),
                '{}'::jsonb,i.incarnation,i.authority_epoch
         FROM checklist.installation i WHERE i.singleton",
    )
    .bind(PROJECT)
    .bind(&owner_att)
    .bind(TASK_OWNER)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET active_attempt_id=$3, status_id='active', revision=revision+1
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(TASK_OWNER)
    .bind(&owner_att)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    let rev = 2;
    let fake_tok = "0".repeat(64);
    for (tool, args) in [
        ("work_release", release_args(&owner_att, &fake_tok)),
        (
            "work_submit",
            submit_args(TASK_OWNER, &owner_att, &fake_tok, rev),
        ),
        (
            "work_submit_prepare",
            json!({"project_id": PROJECT, "task_id": TASK_OWNER}),
        ),
    ] {
        let err = env.err(agent, tool, args).await;
        assert_another_holder(&err, TASK_OWNER, rev, None, true);
    }
    let cap = capture_stale(
        env,
        agent,
        (TASK_OWNER, &owner_att, rev, 1, "cl839-ws-1", "cl839-root-1"),
    )
    .await;
    assert_eq!(cap["stale_reason"], "another_holder", "{cap}");
    assert_eq!(cap["holder_is_owner"], true);
    assert_eq!(cap["current_revision"], rev);
}

async fn verify_review_and_done_tools(
    env: &Cl839Env,
    impl_worker: &Credentials,
    reviewer: &Credentials,
    other_reviewer: &Credentials,
) {
    let (att_sub, tok_sub, rev_sub) = env.claim_task(impl_worker, TASK_FLOW).await;
    let submitted = env
        .ok(
            impl_worker,
            "work_submit",
            submit_args(TASK_FLOW, &att_sub, &tok_sub, rev_sub),
        )
        .await["data"]
        .clone();
    let manifest_id = submitted["manifest_id"].as_str().unwrap().to_owned();
    let request_id = submitted["review_request_ids"][0]
        .as_str()
        .unwrap()
        .to_owned();
    let (rev_att, rev_tok, rev_cur) = claim_review(env, reviewer, &request_id, &manifest_id).await;

    let ev_args = json!({
        "project_id": PROJECT, "attempt_id": rev_att, "claim_token": rev_tok,
        "title": "Review report", "body": "Checked for CL-839."
    });
    let rec_args = json!({
        "project_id": PROJECT, "attempt_id": rev_att, "claim_token": rev_tok,
        "review_request_id": request_id, "target_manifest_id": manifest_id,
        "gate": "review", "verdict": "pass"
    });
    for (tool, args) in [
        ("review_evidence_add", ev_args.clone()),
        ("review_record", rec_args.clone()),
        (
            "review_prepare_assessment",
            json!({"project_id": PROJECT, "task_id": TASK_FLOW}),
        ),
    ] {
        let err = env.err(other_reviewer, tool, args).await;
        assert_another_holder(&err, TASK_FLOW, rev_cur, Some(&reviewer.issuer_id), false);
    }

    let done_rev = finish_review_pass(env, reviewer, &rev_tok, &ev_args).await;
    assert_done_ticket_rejects(
        env,
        (impl_worker, reviewer),
        (&att_sub, &tok_sub, done_rev),
        (ev_args, rec_args),
    )
    .await;
}

async fn claim_review(
    env: &Cl839Env,
    reviewer: &Credentials,
    request_id: &str,
    manifest_id: &str,
) -> (String, String, i64) {
    let rev_wait = env
        .ok(
            reviewer,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_FLOW}),
        )
        .await["revision"]
        .as_i64()
        .unwrap();
    let claim = env
        .ok(
            reviewer,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_FLOW, "expected_revision": rev_wait,
                "phase": "review", "review_request_id": request_id,
                "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await["data"]
        .clone();
    (
        claim["id"].as_str().unwrap().to_owned(),
        claim["claim_token"].as_str().unwrap().to_owned(),
        claim["task"]["revision"].as_i64().unwrap(),
    )
}

async fn finish_review_pass(
    env: &Cl839Env,
    reviewer: &Credentials,
    rev_tok: &str,
    ev_args: &Value,
) -> i64 {
    let rep = env
        .ok(reviewer, "review_evidence_add", ev_args.clone())
        .await["data"]
        .clone();
    let tmpl = env
        .ok(
            reviewer,
            "review_prepare_assessment",
            json!({"project_id": PROJECT, "task_id": TASK_FLOW}),
        )
        .await;
    env.ok(reviewer, "review_record", pass_draft(&tmpl, rev_tok, &rep))
        .await;
    let done = env
        .ok(
            reviewer,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_FLOW}),
        )
        .await;
    assert_eq!(done["status_category"], "done", "{done}");
    done["revision"].as_i64().unwrap()
}

async fn assert_done_ticket_rejects(
    env: &Cl839Env,
    (impl_worker, reviewer): (&Credentials, &Credentials),
    (att_sub, tok_sub, done_rev): (&str, &str, i64),
    (ev_args, rec_args): (Value, Value),
) {
    for (caller, tool, args, exp_state) in [
        (
            impl_worker,
            "work_submit",
            submit_args(TASK_FLOW, att_sub, tok_sub, done_rev),
            "submitted",
        ),
        (
            impl_worker,
            "work_submit_prepare",
            json!({"project_id": PROJECT, "task_id": TASK_FLOW}),
            "ended",
        ),
        (reviewer, "review_evidence_add", ev_args, "finished"),
        (reviewer, "review_record", rec_args, "finished"),
    ] {
        let err = env.err(caller, tool, args).await;
        assert_ended(&err, TASK_FLOW, done_rev, exp_state, None);
        assert_eq!(err["error"]["details"]["ticket_status_category"], "done");
    }
    let cap_done = capture_stale(
        env,
        impl_worker,
        (
            TASK_FLOW,
            att_sub,
            done_rev,
            1,
            "cl839-ws-1",
            "cl839-root-1",
        ),
    )
    .await;
    assert_eq!(cap_done["stale_reason"], "ended_attempt", "{cap_done}");
    assert_eq!(cap_done["ticket_status_category"], "done");
    assert_eq!(cap_done["current_revision"], done_rev);
}
