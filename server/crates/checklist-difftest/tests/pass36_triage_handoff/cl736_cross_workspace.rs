//! CL-736: Cross-workspace `work_handoff_accept` and `work_child_accept` with active
//! `file_scopes`, strict workspace-root confinement, and reservation preservation.

use super::bootstrap::{STORAGE_ID, TASK_T1, TASK_T2, TASK_T3, WORKSPACE_ROOT};
use super::env::{Env, PROJECT, Value, json};
use super::env_io::build_file_scopes;
use checklist_domain::authority::{Access, FileScope};

pub(crate) async fn run(env: &Env) {
    verify_cross_workspace_handoff(env).await;
    verify_cross_workspace_child_accept(env).await;
}

async fn verify_cross_workspace_handoff(env: &Env) {
    let scopes = [
        ("src/common.rs", Access::Read),
        ("src/shared.rs", Access::Write),
    ];
    let (old_att, old_tok) = env
        .scoped_claim_ok(&env.team.worker_b, TASK_T2, &scopes, json!([]))
        .await;
    let offer = env
        .ok(
            &env.team.worker_b,
            "work_handoff_offer",
            json!({
                "project_id": PROJECT,
                "attempt_id": old_att,
                "claim_token": old_tok,
                "target_session_id": env.team.coord_b.issuer_id,
                "summary": "Cross-workspace handoff with active file scopes"
            }),
        )
        .await["data"]
        .clone();
    let offer_id = offer["id"].as_str().unwrap();

    assert_handoff_refusals(env, offer_id, &scopes).await;

    let (_, valid_files) = build_file_scopes(&scopes);
    let accepted = env
        .scoped_mcp_raw(
            &env.team.coord_b,
            &env.team.gemini_host,
            "work_handoff_accept",
            json!({"offer_id": offer_id, "expected_revision": 1}),
            valid_files,
        )
        .await;
    assert_ne!(
        accepted["isError"], true,
        "cross-workspace handoff failed: {accepted}"
    );
    let data = &accepted["structuredContent"]["data"];
    assert_eq!(data["transfer_kind"], "accepted_transfer");
    assert_eq!(data["workspace_id"], "p36-t665-gemini-workspace");
    assert_eq!(
        data["file_scopes"][0]["path"],
        format!("{WORKSPACE_ROOT}/src/common.rs")
    );
    assert_eq!(data["file_scopes"][0]["access"], "read");
    assert_eq!(
        data["file_scopes"][1]["path"],
        format!("{WORKSPACE_ROOT}/src/shared.rs")
    );
    assert_eq!(data["file_scopes"][1]["access"], "write");

    verify_handoff_post_conditions(env, (&old_att, &old_tok), data).await;
}

async fn assert_handoff_refusals(env: &Env, offer_id: &str, scopes: &[(&str, Access)]) {
    let missing = env
        .err(
            &env.team.coord_b,
            "work_handoff_accept",
            json!({"project_id": PROJECT, "offer_id": offer_id}),
        )
        .await;
    assert_eq!(missing["error"]["code"], "FILE_ACCESS_REQUIRED");
    assert_eq!(
        missing["error"]["details"]["reason"],
        "file_scope_proof_required"
    );
    assert_handoff_escape_refusals(env, offer_id, scopes).await;
    assert_handoff_mismatch_refusals(env, offer_id, scopes).await;
}

async fn assert_handoff_escape_refusals(env: &Env, offer_id: &str, scopes: &[(&str, Access)]) {
    let accept_args = json!({"offer_id": offer_id});
    let (_, mut escaped_canonical) = build_file_scopes(scopes);
    escaped_canonical[1].canonical_path = "/approved-escape/src/shared.rs".into();
    let (_, mut escaped_declared) = build_file_scopes(scopes);
    escaped_declared[1].declared_path = "/outside/src/shared.rs".into();
    for files in [escaped_canonical, escaped_declared] {
        assert_scope_err(
            env.scoped_mcp_raw(
                &env.team.coord_b,
                &env.team.gemini_host,
                "work_handoff_accept",
                accept_args.clone(),
                files,
            )
            .await,
            "FILE_ACCESS_REQUIRED",
            Some("file_scope_proof_invalid"),
        );
    }
}

async fn assert_handoff_mismatch_refusals(env: &Env, offer_id: &str, scopes: &[(&str, Access)]) {
    let accept_args = json!({"offer_id": offer_id});
    let (_, wrong_access) = build_file_scopes(&[
        ("src/common.rs", Access::Write),
        ("src/shared.rs", Access::Write),
    ]);
    let (_, wrong_host_files) = build_file_scopes(scopes);
    let (_, mismatched_path) = build_file_scopes(&[
        ("src/common.rs", Access::Read),
        ("src/other.rs", Access::Write),
    ]);
    for (host, files, code, reason) in [
        (
            &env.team.gemini_host,
            wrong_access,
            "FILE_ACCESS_REQUIRED",
            Some("file_scope_proof_invalid"),
        ),
        (
            &env.team.codex_host,
            wrong_host_files,
            "FILE_ACCESS_REQUIRED",
            Some("file_scope_proof_invalid"),
        ),
        (
            &env.team.gemini_host,
            mismatched_path,
            "ROOT_MISMATCH",
            None,
        ),
    ] {
        assert_scope_err(
            env.scoped_mcp_raw(
                &env.team.coord_b,
                host,
                "work_handoff_accept",
                accept_args.clone(),
                files,
            )
            .await,
            code,
            reason,
        );
    }
}

async fn verify_handoff_post_conditions(
    env: &Env,
    (old_att, old_tok): (&str, &str),
    accepted: &Value,
) {
    let stale = env
        .err_code(
            &env.team.worker_b,
            "work_checkpoint",
            json!({
                "project_id": PROJECT,
                "attempt_id": old_att,
                "claim_token": old_tok,
                "progress": "old holder must fail"
            }),
        )
        .await;
    assert!(
        matches!(stale.as_str(), "STALE_CLAIM" | "CLAIM_TOKEN_INVALID"),
        "expected stale token after handoff, got {stale}"
    );
    env.ok(
        &env.team.coord_b,
        "work_checkpoint",
        json!({
            "project_id": PROJECT,
            "attempt_id": accepted["id"],
            "claim_token": accepted["claim_token"],
            "progress": "Cross-workspace handoff holder checkpointed"
        }),
    )
    .await;
    let conflict = env
        .scoped_claim_err_code(
            &env.team.worker_c,
            TASK_T3,
            &[("src/shared.rs", Access::Write)],
            json!([]),
        )
        .await;
    assert_eq!(conflict, "SCOPE_CONFLICT");
}

async fn verify_cross_workspace_child_accept(env: &Env) {
    let (parent_att, parent_tok) = env
        .scoped_claim_ok(
            &env.team.worker_a,
            TASK_T1,
            &[("src/dir", Access::Write)],
            json!([]),
        )
        .await;
    let child_scopes = [("src/dir/sub.rs", Access::Write)];
    let (wire_scopes, delegate_files) = build_file_scopes(&child_scopes);
    let delegated = env
        .scoped_mcp_raw(
            &env.team.worker_a,
            &env.team.codex_host,
            "work_delegate",
            json!({
                "attempt_id": parent_att,
                "claim_token": parent_tok,
                "child_session_id": env.team.reviewer_r.issuer_id,
                "brief": "Cross-workspace delegated file scope",
                "file_scopes": wire_scopes
            }),
            delegate_files.clone(),
        )
        .await;
    assert_ne!(
        delegated["isError"], true,
        "work_delegate failed: {delegated}"
    );
    let delegation_id = delegated["structuredContent"]["data"]["id"]
        .as_str()
        .unwrap();

    assert_child_refusals(env, delegation_id).await;

    let accepted = env
        .scoped_mcp_raw(
            &env.team.reviewer_r,
            &env.team.claude_host,
            "work_child_accept",
            json!({"delegation_id": delegation_id}),
            delegate_files.clone(),
        )
        .await;
    assert_ne!(
        accepted["isError"], true,
        "cross-workspace child accept failed: {accepted}"
    );
    let data = &accepted["structuredContent"]["data"];
    assert_eq!(data["parent_attempt_id"], parent_att);
    assert_eq!(data["workspace_id"], "p36-t665-claude-workspace");
    assert_eq!(
        data["file_scopes"][0]["path"],
        format!("{WORKSPACE_ROOT}/src/dir/sub.rs")
    );

    verify_child_sibling_conflict(env, (&parent_att, &parent_tok), wire_scopes, delegate_files)
        .await;
}

async fn assert_child_refusals(env: &Env, delegation_id: &str) {
    let missing = env
        .err(
            &env.team.reviewer_r,
            "work_child_accept",
            json!({"project_id": PROJECT, "delegation_id": delegation_id}),
        )
        .await;
    assert_eq!(missing["error"]["code"], "FILE_ACCESS_REQUIRED");
    assert_eq!(
        missing["error"]["details"]["reason"],
        "file_scope_proof_required"
    );

    let escaped = vec![FileScope {
        storage_id: STORAGE_ID.into(),
        canonical_path: "/outside/sub.rs".into(),
        declared_path: format!("{WORKSPACE_ROOT}/src/dir/sub.rs"),
        access: Access::Write,
    }];
    assert_scope_err(
        env.scoped_mcp_raw(
            &env.team.reviewer_r,
            &env.team.claude_host,
            "work_child_accept",
            json!({"delegation_id": delegation_id}),
            escaped,
        )
        .await,
        "FILE_ACCESS_REQUIRED",
        Some("file_scope_proof_invalid"),
    );

    let (_, wrong_path) = build_file_scopes(&[("src/dir/other.rs", Access::Write)]);
    assert_scope_err(
        env.scoped_mcp_raw(
            &env.team.reviewer_r,
            &env.team.claude_host,
            "work_child_accept",
            json!({"delegation_id": delegation_id}),
            wrong_path,
        )
        .await,
        "ROOT_MISMATCH",
        None,
    );
}

async fn verify_child_sibling_conflict(
    env: &Env,
    (parent_att, parent_tok): (&str, &str),
    wire_scopes: Vec<Value>,
    delegate_files: Vec<FileScope>,
) {
    let second = env
        .scoped_mcp_raw(
            &env.team.worker_a,
            &env.team.codex_host,
            "work_delegate",
            json!({
                "attempt_id": parent_att,
                "claim_token": parent_tok,
                "child_session_id": env.team.coord_b.issuer_id,
                "brief": "Overlapping sibling delegation",
                "file_scopes": wire_scopes
            }),
            delegate_files.clone(),
        )
        .await;
    assert_ne!(
        second["isError"], true,
        "second work_delegate failed: {second}"
    );
    let second_id = second["structuredContent"]["data"]["id"].as_str().unwrap();
    assert_scope_err(
        env.scoped_mcp_raw(
            &env.team.coord_b,
            &env.team.gemini_host,
            "work_child_accept",
            json!({"delegation_id": second_id}),
            delegate_files,
        )
        .await,
        "SCOPE_CONFLICT",
        None,
    );
}

fn assert_scope_err(res: Value, expected_code: &str, expected_reason: Option<&str>) {
    assert_eq!(
        res["isError"], true,
        "expected error {expected_code}, got: {res}"
    );
    let err = &res["structuredContent"]["error"];
    assert_eq!(err["code"], expected_code, "unexpected error code: {res}");
    if let Some(reason) = expected_reason {
        assert_eq!(
            err["details"]["reason"], reason,
            "unexpected refusal reason: {res}"
        );
    }
}
