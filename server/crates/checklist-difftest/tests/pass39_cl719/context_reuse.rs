//! Acceptance [1]: sealed `context_versions` reuse across `project_resolve`,
//! `task_context`, and `work_resume` for matching caller/project/store/kind/tags,
//! invalidation on decision/policy/applicability/caller/grant changes, always-visible
//! owner directions, and cold full recovery.

use super::env::{Cl719Env, TASK_BUG, TASK_TAGGED, TASK_WORK, TRIAGE_ACTIVE};
use crate::suite_pass39_cl719::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::encode_secret;
use checklist_domain::media_authoring::canonical_query_filter;
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) async fn run() {
    let env = Cl719Env::new().await;
    let mut mcp_a = env.mcp(&env.folder_worker);
    let mut mcp_b = env.mcp(&env.worker_b);

    let claim = env
        .ok(&mut mcp_a, "work_claim", json!({"project_id": PROJECT, "task_id": TASK_WORK, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}))
        .await;
    let (att, tok) = (
        claim["data"]["id"].as_str().unwrap().to_owned(),
        claim["data"]["claim_token"].as_str().unwrap().to_owned(),
    );
    env.ok(&mut mcp_a, "work_checkpoint", json!({"project_id": PROJECT, "attempt_id": att, "claim_token": tok, "progress": "Ready for resume"})).await;

    let v_work = verify_cross_tool_reuse(&env, &mut mcp_a).await;
    verify_http_cross_route_reuse(&env, &mut mcp_a, &v_work).await;
    verify_kind_and_tag_applicability(&env, &mut mcp_a, &v_work).await;
    verify_live_changes_and_directions(&env, &mut mcp_a, &v_work).await;
    verify_isolation_and_cold_resume(&env, &mut mcp_a, &mut mcp_b, &v_work).await;
    verify_triage_and_grant_bump(&env, &mut mcp_a).await;
}

async fn verify_cross_tool_reuse(env: &Cl719Env, mcp_a: &mut Mcp) -> Value {
    let full = env
        .ok(mcp_a, "project_resolve", json!({"detail_level": "full"}))
        .await;
    let v_work = full["context_versions"].clone();

    let ctx_warm = env
        .ok(
            mcp_a,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_WORK, "context_versions": v_work}),
        )
        .await;
    assert_eq!(
        ctx_warm["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"]),
        "{ctx_warm}"
    );
    assert!(ctx_warm["project"].get("brief").is_none());
    assert!(ctx_warm["project"].get("pinned_decisions").is_none());
    assert!(ctx_warm["project"].get("policy").is_none());

    let res_warm = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WORK, "context_versions": v_work}),
        )
        .await;
    assert_eq!(
        res_warm["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"]),
        "{res_warm}"
    );
    assert!(res_warm.get("relevant_decisions").is_none(), "{res_warm}");
    assert!(res_warm["project"].get("brief").is_none());
    assert!(res_warm["project"].get("policy").is_none());
    assert_eq!(res_warm["last_checkpoint"]["progress"], "Ready for resume");
    v_work
}

async fn http_get(env: &Cl719Env, caller: &Credentials, path: &str) -> Value {
    let cert = reqwest::Certificate::from_pem(env.roots.as_bytes()).unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .add_root_certificate(cert)
        .build()
        .unwrap();
    let resp = client
        .get(format!("{}{path}", env.origin))
        .bearer_auth(&caller.access_token)
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap();
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(status, StatusCode::OK, "{path}: {body}");
    body["data"].clone()
}

fn filter_param(versions: &Value) -> String {
    let raw = canonical_query_filter(&json!({"context_versions": versions})).unwrap();
    encode_secret(&raw)
}

async fn verify_http_cross_route_reuse(env: &Cl719Env, mcp_a: &mut Mcp, v_work: &Value) {
    let scope_http = http_get(env, &env.folder_worker, "/v1/queries/project_resolve").await;
    assert_eq!(scope_http["detail_level"], "scope", "{scope_http}");
    assert!(scope_http.get("projects").is_none(), "{scope_http}");

    let ctx_path = format!("/v1/projects/{PROJECT}/tickets/{TASK_WORK}/context");
    let http_ctx_cold = http_get(env, &env.folder_worker, &ctx_path).await;
    let v_http = http_ctx_cold["project"]["context_versions"].clone();
    assert_eq!(v_http, *v_work, "unified key across HTTP and MCP");
    verify_http_warm_reuse(env, mcp_a, &ctx_path, v_work, &v_http).await;
}

async fn verify_http_warm_reuse(
    env: &Cl719Env,
    mcp_a: &mut Mcp,
    ctx_path: &str,
    v_work: &Value,
    v_http: &Value,
) {
    let all = json!(["brief", "pinned_decisions", "policy"]);
    let (f_http, f_work) = (filter_param(v_http), filter_param(v_work));
    let resolve_http = http_get(
        env,
        &env.folder_worker,
        &format!("/v1/queries/project_resolve?detail_level=full&filter={f_http}"),
    )
    .await;
    assert_eq!(resolve_http["unchanged"], all, "{resolve_http}");
    assert!(resolve_http["projects"][0].get("brief").is_none());

    let resume_http = http_get(
        env,
        &env.folder_worker,
        &format!(
            "/v1/queries/work_resume?project_id={PROJECT}&task_id={TASK_WORK}&filter={f_http}"
        ),
    )
    .await;
    assert_eq!(resume_http["project"]["unchanged"], all, "{resume_http}");
    assert!(resume_http.get("relevant_decisions").is_none());

    let http_ctx_warm = http_get(
        env,
        &env.folder_worker,
        &format!("{ctx_path}?filter={f_work}"),
    )
    .await;
    assert_eq!(
        http_ctx_warm["project"]["unchanged"], all,
        "{http_ctx_warm}"
    );
    assert!(http_ctx_warm["project"].get("policy").is_none());

    let mcp_res = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WORK, "context_versions": v_http}),
        )
        .await;
    assert_eq!(mcp_res["project"]["unchanged"], all, "{mcp_res}");
}

async fn verify_kind_and_tag_applicability(env: &Cl719Env, mcp_a: &mut Mcp, v_work: &Value) {
    let tagged_ctx = env
        .ok(
            mcp_a,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_TAGGED, "context_versions": v_work}),
        )
        .await;
    assert_eq!(
        tagged_ctx["project"]["unchanged"],
        json!([]),
        "{tagged_ctx}"
    );
    let pins = tagged_ctx["project"]["pinned_decisions"]
        .as_array()
        .unwrap();
    assert!(pins.iter().any(|p| p["id"] == "pin-sec"), "{pins:?}");
    let v_tagged = tagged_ctx["project"]["context_versions"].clone();

    let tagged_res = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_TAGGED, "context_versions": v_tagged}),
        )
        .await;
    assert_eq!(
        tagged_res["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"]),
        "{tagged_res}"
    );
    assert!(tagged_res.get("relevant_decisions").is_none());

    let bug_ctx = env
        .ok(
            mcp_a,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_BUG, "context_versions": v_work}),
        )
        .await;
    assert_eq!(bug_ctx["project"]["unchanged"], json!([]), "{bug_ctx}");
    assert_eq!(
        bug_ctx["project"]["policy"]["required_gates"],
        json!(["review", "human_approval"])
    );
}

async fn apply_live_context_mutations(env: &Cl719Env) -> String {
    sqlx::query(
        "UPDATE checklist.projects
         SET policy_revision=policy_revision+1,
             details=jsonb_set(
                 jsonb_set(details, '{pinned_decisions,4,task_kinds}', '[\"bug\",\"work\"]'::jsonb),
                 '{policy,required_gates}', '[\"review\",\"human_approval\"]'::jsonb
             )
         WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    env.insert_owner_direction(
        TASK_WORK,
        &env.folder_worker.issuer_id,
        "Must remain visible on warm resume",
    )
    .await
}

async fn verify_live_changes_and_directions(env: &Cl719Env, mcp_a: &mut Mcp, v_work: &Value) {
    let dir_id = apply_live_context_mutations(env).await;
    let ctx_after = env
        .ok(
            mcp_a,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_WORK, "context_versions": v_work}),
        )
        .await;
    assert_eq!(
        ctx_after["project"]["unchanged"],
        json!(["brief"]),
        "{ctx_after}"
    );
    assert!(
        ctx_after["project"]["pinned_decisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "pin-bug")
    );
    assert_eq!(
        ctx_after["project"]["policy"]["required_gates"],
        json!(["review", "human_approval"])
    );
    assert!(
        ctx_after["unresolved_directions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == dir_id)
    );

    let res_after = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WORK, "context_versions": v_work}),
        )
        .await;
    assert_eq!(
        res_after["project"]["unchanged"],
        json!(["brief"]),
        "{res_after}"
    );
    assert!(
        res_after["relevant_decisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "pin-bug")
    );
    assert!(
        res_after["new_directions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == dir_id)
    );
}

async fn verify_isolation_and_cold_resume(
    env: &Cl719Env,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    v_work: &Value,
) {
    // Another caller cannot reuse worker_a's sealed versions.
    let other_res = env
        .ok(
            mcp_b,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WORK, "context_versions": v_work}),
        )
        .await;
    assert_eq!(other_res["project"]["unchanged"], json!([]), "{other_res}");
    assert!(other_res["relevant_decisions"].is_array());

    // Cold resume (omitting context_versions) always recovers the full current context.
    let cold = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WORK}),
        )
        .await;
    assert!(cold["project"].get("unchanged").is_none());
    assert!(cold["project"]["brief"].is_string());
    assert!(cold["project"]["policy"].is_object());
    assert!(!cold["relevant_decisions"].as_array().unwrap().is_empty());
    assert!(cold["project"]["context_versions"]["pins"].is_string());

    // Malformed context_versions refuses cleanly.
    let bad = env
        .err(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WORK, "context_versions": {"bad": "x"}}),
        )
        .await;
    assert_eq!(bad["error"]["code"], "INVALID_INPUT", "{bad}");
}

async fn verify_triage_and_grant_bump(env: &Cl719Env, mcp_a: &mut Mcp) {
    // Triage resume reuses its own triage-scoped versions and recovers cleanly on cold read.
    let tr_cold = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_ACTIVE}),
        )
        .await;
    let tr_v = tr_cold["project"]["context_versions"].clone();
    let tr_warm = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_ACTIVE, "context_versions": tr_v}),
        )
        .await;
    assert_eq!(
        tr_warm["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"]),
        "{tr_warm}"
    );
    assert!(tr_warm.get("relevant_decisions").is_none());

    // Grant generation bump invalidates sealed versions.
    let cold = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WORK}),
        )
        .await;
    sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT)
        .bind(&env.folder_worker.issuer_id)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    let after_bump = env
        .ok(
            mcp_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_WORK, "context_versions": cold["project"]["context_versions"]}),
        )
        .await;
    assert_eq!(
        after_bump["project"]["unchanged"],
        json!([]),
        "{after_bump}"
    );
}
