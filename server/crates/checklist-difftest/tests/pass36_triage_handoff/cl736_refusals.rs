//! Server-side confinement, missing-proof, and unauthorized-admission refusal checks for CL-736.

use super::bootstrap::{STORAGE_ID, WORKSPACE_ROOT};
use super::cl736_client::BrokerClient;
use super::env::{Env, PROJECT, Value, json};
use super::env_io::build_file_scopes;
use checklist_domain::{
    authority::{Access, FileScope},
    identity::Audience,
};
use checklist_store_identity::Credentials;
use reqwest::StatusCode;

impl Env {
    async fn raw_admission(&self, creds: &Credentials, body: Value) -> (StatusCode, Value) {
        let resp = self
            .http
            .post(format!("{}/v1/command-admissions", self.origin))
            .bearer_auth(&creds.access_token)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&body).unwrap())
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let parsed = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap();
        (status, parsed)
    }

    async fn raw_unproved_mcp(&self, creds: &Credentials, tool: &str, mut args: Value) -> Value {
        let adm = self
            .fixture
            .service
            .mint(&creds.access_token, Audience::Agent)
            .await
            .unwrap();
        args["project_id"] = json!(PROJECT);
        args["command_id"] = json!(adm.command_id.to_string());
        let meta = json!({"checklist/command-admission": adm.proof()});
        self.raw_http_mcp(creds, tool, args, meta).await
    }
}

pub(super) async fn assert_unauthorized_transfer_admission(
    env: &Env,
    unauth: &mut BrokerClient,
    kind: &str,
    method: &str,
    field: &str,
    target_id: &str,
) {
    let (status, adm) = env
        .raw_admission(
            &env.team.worker_c,
            json!({
                "file_scope": true,
                "transfer_accept": {"kind": kind, "project_id": PROJECT, "target_id": target_id}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "unexpected admission status: {adm}");
    assert_eq!(
        adm["frozen_file_scopes"],
        json!([]),
        "unauthorized session must not receive leaked file paths: {adm}"
    );
    let refused = unauth
        .call(method, json!({"project_id": PROJECT, field: target_id}))
        .await;
    assert_scope_err(refused, "STALE_CLAIM", None);
}

async fn assert_missing_proof_refusals(
    env: &Env,
    caller: &Credentials,
    method: &str,
    field: &str,
    target_id: &str,
) {
    let unbound = env
        .err(
            caller,
            method,
            json!({"project_id": PROJECT, field: target_id}),
        )
        .await;
    assert_eq!(unbound["error"]["code"], "FILE_ACCESS_REQUIRED");
    assert_eq!(unbound["error"]["details"]["reason"], "workspace_not_bound");
    assert_scope_err(
        env.raw_unproved_mcp(caller, method, json!({field: target_id}))
            .await,
        "FILE_ACCESS_REQUIRED",
        Some("file_scope_proof_required"),
    );
}

pub(super) async fn assert_handoff_refusals(env: &Env, offer_id: &str, scopes: &[(&str, Access)]) {
    assert_missing_proof_refusals(
        env,
        &env.team.coord_b,
        "work_handoff_accept",
        "offer_id",
        offer_id,
    )
    .await;
    assert_handoff_server_refusals(env, offer_id, scopes).await;
}

async fn assert_handoff_server_refusals(env: &Env, offer_id: &str, scopes: &[(&str, Access)]) {
    let args = json!({"offer_id": offer_id});
    let (_, mut esc_can) = build_file_scopes(scopes);
    esc_can[1].canonical_path = "/approved-escape/src/shared.rs".into();
    let (_, mut esc_dec) = build_file_scopes(scopes);
    esc_dec[1].declared_path = "/outside/src/shared.rs".into();
    let (_, bad_acc) = build_file_scopes(&[
        ("src/common.rs", Access::Write),
        ("src/shared.rs", Access::Write),
    ]);
    let (_, wrong_host) = build_file_scopes(scopes);
    let (_, bad_path) = build_file_scopes(&[
        ("src/common.rs", Access::Read),
        ("src/other.rs", Access::Write),
    ]);
    for (host, files, code, reason) in [
        (
            &env.team.gemini_host,
            esc_can,
            "FILE_ACCESS_REQUIRED",
            Some("file_scope_proof_invalid"),
        ),
        (
            &env.team.gemini_host,
            esc_dec,
            "FILE_ACCESS_REQUIRED",
            Some("file_scope_proof_invalid"),
        ),
        (
            &env.team.gemini_host,
            bad_acc,
            "FILE_ACCESS_REQUIRED",
            Some("file_scope_proof_invalid"),
        ),
        (
            &env.team.codex_host,
            wrong_host,
            "FILE_ACCESS_REQUIRED",
            Some("file_scope_proof_invalid"),
        ),
        (&env.team.gemini_host, bad_path, "ROOT_MISMATCH", None),
    ] {
        let res = env
            .scoped_mcp_raw(
                &env.team.coord_b,
                host,
                "work_handoff_accept",
                args.clone(),
                files,
            )
            .await;
        assert_scope_err(res, code, reason);
    }
}

pub(super) async fn assert_child_refusals(env: &Env, delegation_id: &str) {
    assert_missing_proof_refusals(
        env,
        &env.team.reviewer_r,
        "work_child_accept",
        "delegation_id",
        delegation_id,
    )
    .await;
    let escaped = vec![FileScope {
        storage_id: STORAGE_ID.into(),
        canonical_path: "/outside/sub.rs".into(),
        declared_path: format!("{WORKSPACE_ROOT}/src/dir/sub.rs"),
        access: Access::Write,
    }];
    let (_, wrong_path) = build_file_scopes(&[("src/dir/other.rs", Access::Write)]);
    for (files, code, reason) in [
        (
            escaped,
            "FILE_ACCESS_REQUIRED",
            Some("file_scope_proof_invalid"),
        ),
        (wrong_path, "ROOT_MISMATCH", None),
    ] {
        let res = env
            .scoped_mcp_raw(
                &env.team.reviewer_r,
                &env.team.claude_host,
                "work_child_accept",
                json!({"delegation_id": delegation_id}),
                files,
            )
            .await;
        assert_scope_err(res, code, reason);
    }
}

pub(super) fn assert_scope_err(res: Value, expected_code: &str, expected_reason: Option<&str>) {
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
