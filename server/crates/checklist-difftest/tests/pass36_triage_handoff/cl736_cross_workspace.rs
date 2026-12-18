//! CL-736: Cross-workspace `work_handoff_accept` and `work_child_accept` with active
//! `file_scopes` via the real `checklist-client` (`serve_with_workspace_and_source` +
//! `SourceCapture`) pipeline, unauthorized admission zero-leak checks, and confinement refusals.

use super::bootstrap::{TASK_T1, TASK_T2, TASK_T3, WORKSPACE_ROOT};
use super::cl736_client::{BrokerClient, BrokerServer};
use super::cl736_refusals::{
    assert_child_refusals, assert_handoff_refusals, assert_scope_err,
    assert_unauthorized_transfer_admission,
};
use super::env::{Env, PROJECT, Value, json};
use checklist_domain::authority::Access;

struct Brokers {
    _server: BrokerServer,
    coord_b: BrokerClient,
    reviewer_r: BrokerClient,
    worker_a: BrokerClient,
    worker_c: BrokerClient,
}

pub(crate) async fn run(env: &Env) {
    let server = BrokerServer::start(env).await;
    let [c1, c2, c3, c4] = [
        "00000000-0000-4000-8000-000000000731",
        "00000000-0000-4000-8000-000000000732",
        "00000000-0000-4000-8000-000000000733",
        "00000000-0000-4000-8000-000000000734",
    ];
    let mut brokers = Brokers {
        coord_b: BrokerClient::open(env, &server, &env.team.gemini_host, c1).await,
        reviewer_r: BrokerClient::open(env, &server, &env.team.claude_host, c2).await,
        worker_a: BrokerClient::open(env, &server, &env.team.codex_host, c3).await,
        worker_c: BrokerClient::open(env, &server, &env.team.codex_host, c4).await,
        _server: server,
    };
    verify_cross_workspace_handoff(env, &mut brokers).await;
    verify_cross_workspace_child_accept(env, &mut brokers).await;
    verify_cross_workspace_empty_scope_handoff(env).await;
}

async fn verify_cross_workspace_handoff(env: &Env, brokers: &mut Brokers) {
    let scopes = [
        ("src/common.rs", Access::Read),
        ("src/shared.rs", Access::Write),
    ];
    let (old_att, old_tok) = env
        .scoped_claim_ok(&env.team.worker_b, TASK_T2, &scopes, json!([]))
        .await;
    let refusal_offer = offer_handoff(env, (&old_att, &old_tok), &env.team.coord_b.issuer_id).await;
    assert_handoff_refusals(env, refusal_offer["id"].as_str().unwrap(), &scopes).await;
    withdraw_handoff(env, &refusal_offer).await;

    let offer = offer_handoff(env, (&old_att, &old_tok), &brokers.coord_b.session_id).await;
    let offer_id = offer["id"].as_str().unwrap();
    assert_unauthorized_transfer_admission(
        env,
        &mut brokers.worker_c,
        "handoff",
        "work_handoff_accept",
        "offer_id",
        offer_id,
    )
    .await;

    let accepted = brokers
        .coord_b
        .call(
            "work_handoff_accept",
            json!({"project_id": PROJECT, "offer_id": offer_id, "expected_revision": 1}),
        )
        .await;
    let data = assert_handoff_accepted(&accepted);
    verify_handoff_post_conditions(env, brokers, (&old_att, &old_tok), data).await;
}

fn assert_handoff_accepted(accepted: &Value) -> &Value {
    assert_ne!(accepted["isError"], true, "real-client cross-workspace handoff failed: {accepted}");
    let data = &accepted["structuredContent"]["data"];
    assert_eq!(data["transfer_kind"], "accepted_transfer");
    assert_eq!(data["workspace_id"], "p36-t665-gemini-workspace");
    assert_eq!(data["file_scopes"][0]["path"], format!("{WORKSPACE_ROOT}/src/common.rs"));
    assert_eq!(data["file_scopes"][0]["access"], "read");
    assert_eq!(data["file_scopes"][1]["path"], format!("{WORKSPACE_ROOT}/src/shared.rs"));
    assert_eq!(data["file_scopes"][1]["access"], "write");
    data
}

async fn offer_handoff(env: &Env, (att, tok): (&str, &str), target: &str) -> Value {
    env.ok(
        &env.team.worker_b,
        "work_handoff_offer",
        json!({
            "project_id": PROJECT, "attempt_id": att, "claim_token": tok,
            "target_session_id": target, "summary": "Cross-workspace handoff with active scopes"
        }),
    )
    .await["data"]
        .clone()
}

async fn withdraw_handoff(env: &Env, offer: &Value) {
    env.ok(
        &env.team.worker_b,
        "work_handoff",
        json!({
            "project_id": PROJECT, "action": "withdraw",
            "offer_id": offer["id"], "expected_revision": offer["revision"],
            "reason": "Switch target to broker-bound cross-workspace session"
        }),
    )
    .await;
}

async fn verify_handoff_post_conditions(
    env: &Env,
    brokers: &mut Brokers,
    (old_att, old_tok): (&str, &str),
    accepted: &Value,
) {
    let stale = env
        .err_code(
            &env.team.worker_b,
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": old_att,
                "claim_token": old_tok, "progress": "old holder must fail"
            }),
        )
        .await;
    assert!(
        matches!(stale.as_str(), "STALE_CLAIM" | "CLAIM_TOKEN_INVALID"),
        "expected stale token after handoff, got {stale}"
    );
    let cp = brokers
        .coord_b
        .call(
            "work_checkpoint",
            json!({
                "project_id": PROJECT, "attempt_id": accepted["id"],
                "claim_token": accepted["claim_token"],
                "progress": "Cross-workspace handoff holder checkpointed"
            }),
        )
        .await;
    assert_ne!(cp["isError"], true, "new holder checkpoint failed: {cp}");
    let ctx = brokers
        .worker_c
        .call(
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_T3}),
        )
        .await["structuredContent"]
        .clone();
    let conflict = brokers
        .worker_c
        .call(
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_T3, "phase": "implementation",
                "expected_revision": ctx["task"]["revision"],
                "direction_cursor": ctx["direction_cursor"],
                "file_scopes": [{"path": "src/shared.rs", "access": "write"}], "lane_scopes": []
            }),
        )
        .await;
    assert_scope_err(conflict, "SCOPE_CONFLICT", None);
}

async fn verify_cross_workspace_child_accept(env: &Env, brokers: &mut Brokers) {
    let (parent_att, parent_tok) = claim_dir_parent(&mut brokers.worker_a).await;
    let wire_scopes = json!([{"path": "src/dir/sub.rs", "access": "write"}]);
    let refusal_del = delegate_child(
        &mut brokers.worker_a,
        (&parent_att, &parent_tok),
        &env.team.reviewer_r.issuer_id,
        &wire_scopes,
    )
    .await;
    assert_child_refusals(env, &refusal_del).await;

    let del_id = delegate_child(
        &mut brokers.worker_a,
        (&parent_att, &parent_tok),
        &brokers.reviewer_r.session_id,
        &wire_scopes,
    )
    .await;
    assert_unauthorized_transfer_admission(
        env,
        &mut brokers.worker_c,
        "delegation",
        "work_child_accept",
        "delegation_id",
        &del_id,
    )
    .await;
    let accepted = brokers
        .reviewer_r
        .call(
            "work_child_accept",
            json!({"project_id": PROJECT, "delegation_id": del_id}),
        )
        .await;
    assert_child_accepted(&accepted, &parent_att);

    let sibling_id = delegate_child(
        &mut brokers.worker_a,
        (&parent_att, &parent_tok),
        &brokers.coord_b.session_id,
        &wire_scopes,
    )
    .await;
    let conflict = brokers
        .coord_b
        .call(
            "work_child_accept",
            json!({"project_id": PROJECT, "delegation_id": sibling_id}),
        )
        .await;
    assert_scope_err(conflict, "SCOPE_CONFLICT", None);
}

fn assert_child_accepted(accepted: &Value, parent_att: &str) {
    assert_ne!(
        accepted["isError"], true,
        "real-client child accept failed: {accepted}"
    );
    let data = &accepted["structuredContent"]["data"];
    assert_eq!(data["parent_attempt_id"], parent_att);
    assert_eq!(data["workspace_id"], "p36-t665-claude-workspace");
    assert_eq!(
        data["file_scopes"][0]["path"],
        format!("{WORKSPACE_ROOT}/src/dir/sub.rs")
    );
}

async fn claim_dir_parent(worker: &mut BrokerClient) -> (String, String) {
    let ctx = worker
        .call(
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_T1}),
        )
        .await["structuredContent"]
        .clone();
    let claimed = worker
        .call(
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_T1, "phase": "implementation",
                "expected_revision": ctx["task"]["revision"],
                "direction_cursor": ctx["direction_cursor"],
                "file_scopes": [{"path": "src/dir", "access": "write"}], "lane_scopes": []
            }),
        )
        .await;
    assert_ne!(claimed["isError"], true, "parent claim failed: {claimed}");
    let data = &claimed["structuredContent"]["data"];
    (
        data["id"].as_str().unwrap().to_owned(),
        data["claim_token"].as_str().unwrap().to_owned(),
    )
}

async fn delegate_child(
    parent: &mut BrokerClient,
    (att, tok): (&str, &str),
    child_session: &str,
    scopes: &Value,
) -> String {
    let delegated = parent
        .call(
            "work_delegate",
            json!({
                "project_id": PROJECT, "attempt_id": att, "claim_token": tok,
                "child_session_id": child_session, "brief": "Cross-workspace delegated file scope",
                "file_scopes": scopes
            }),
        )
        .await;
    assert_ne!(
        delegated["isError"], true,
        "work_delegate failed: {delegated}"
    );
    delegated["structuredContent"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn verify_cross_workspace_empty_scope_handoff(env: &Env) {
    let ctx = env.ok(&env.team.worker_c, "task_context", json!({"project_id": PROJECT, "task_id": TASK_T3})).await;
    let claim = env.ok(&env.team.worker_c, "work_claim", json!({
        "project_id": PROJECT, "task_id": TASK_T3, "phase": "implementation",
        "expected_revision": ctx["task"]["revision"], "direction_cursor": ctx["direction_cursor"]
    })).await["data"].clone();
    let offer = env.ok(&env.team.worker_c, "work_handoff_offer", json!({
        "project_id": PROJECT, "attempt_id": claim["id"], "claim_token": claim["claim_token"],
        "target_session_id": env.team.coord_b.issuer_id, "summary": "Cross-workspace handoff without active file scopes"
    })).await["data"].clone();
    let accepted = env.ok(&env.team.coord_b, "work_handoff_accept", json!({
        "project_id": PROJECT, "offer_id": offer["id"]
    })).await["data"].clone();
    assert_eq!(accepted["transfer_kind"], "accepted_transfer");
    assert_eq!(accepted["workspace_id"], "p36-t665-gemini-workspace");
}
