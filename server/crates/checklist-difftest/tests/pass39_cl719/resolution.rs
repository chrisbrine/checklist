//! Acceptance [0]: binding-only `project_resolve` without duplicated candidates or
//! project bodies, covering exact folder, non-container workspace, container fallback,
//! ambiguous home, explicit selection, and revoked bindings.

use super::env::{Cl719Env, FOLDER_WS_ID};
use crate::suite_pass39_cl719::identity_fixture::{OTHER_PROJECT, PROJECT};
use serde_json::{Value, json};

pub(super) async fn run() {
    let env = Cl719Env::new().await;
    verify_exact_and_fallback_scope(&env).await;
    verify_ambiguous_never_chooses_home(&env).await;
    verify_full_mode_reuse(&env).await;
    verify_resolve_refusals(&env).await;
    verify_revoked_grants_and_bindings(&env).await;
}

async fn verify_exact_and_fallback_scope(env: &Cl719Env) {
    let mut mcp_folder = env.mcp(&env.folder_worker);
    let (folder_res, folder_bytes, _) = env
        .call_measured(&mut mcp_folder, "project_resolve", json!({}))
        .await;
    assert_scope_only(&folder_res, "folder", "binding", PROJECT);
    assert_eq!(folder_res["candidate_count"], 2, "{folder_res}");
    assert!(
        folder_bytes < 1_000,
        "scope resolve too large: {folder_bytes}"
    );

    let mut mcp_ws = env.mcp(&env.workspace_worker);
    let ws_res = env.ok(&mut mcp_ws, "project_resolve", json!({})).await;
    assert_scope_only(&ws_res, "workspace", "binding", PROJECT);

    let mut mcp_fb = env.mcp(&env.fallback_worker);
    let fb_res = env.ok(&mut mcp_fb, "project_resolve", json!({})).await;
    assert_scope_only(&fb_res, "home", "only_candidate", PROJECT);
    assert_eq!(fb_res["candidate_count"], 1, "{fb_res}");
}

fn assert_scope_only(res: &Value, source: &str, selected_by: &str, project: &str) {
    assert_eq!(res["state"], "registered", "{res}");
    assert_eq!(res["detail_level"], "scope", "{res}");
    assert_eq!(res["binding_source"], source, "{res}");
    assert_eq!(res["selected_by"], selected_by, "{res}");
    assert_eq!(res["project_id"], project, "{res}");
    assert!(
        res.get("projects").is_none(),
        "no duplicated/full projects: {res}"
    );
    assert!(
        res.get("brief").is_none()
            && res.get("pinned_decisions").is_none()
            && res.get("policy").is_none()
    );
}

async fn verify_ambiguous_never_chooses_home(env: &Cl719Env) {
    let mut mcp = env.mcp(&env.ambiguous_worker);
    let amb = env.ok(&mut mcp, "project_resolve", json!({})).await;
    assert_eq!(amb["state"], "ambiguous", "{amb}");
    assert_eq!(amb["detail_level"], "scope", "{amb}");
    assert_eq!(amb["binding_source"], "home", "{amb}");
    assert!(
        amb["project_id"].is_null(),
        "never silently pick home: {amb}"
    );
    assert!(amb["selected_by"].is_null(), "{amb}");
    assert_eq!(amb["home_project_id"], PROJECT, "{amb}");
    assert_eq!(amb["candidate_count"], 2, "{amb}");
    assert!(
        amb.get("projects").is_none(),
        "no duplicated candidates: {amb}"
    );

    let explicit = env
        .ok(
            &mut mcp,
            "project_resolve",
            json!({"project_id": OTHER_PROJECT}),
        )
        .await;
    assert_scope_only(&explicit, "home", "explicit", OTHER_PROJECT);
}

async fn verify_full_mode_reuse(env: &Cl719Env) {
    let mut mcp = env.mcp(&env.folder_worker);
    let (full, full_bytes, _) = env
        .call_measured(&mut mcp, "project_resolve", json!({"detail_level": "full"}))
        .await;
    assert_eq!(full["detail_level"], "full", "{full}");
    assert_eq!(full["projects"].as_array().unwrap().len(), 1, "{full}");
    assert!(full["context_versions"]["brief"].is_string(), "{full}");
    assert!(full["context_versions"]["pins"].is_string(), "{full}");
    assert!(full["context_versions"]["policy"].is_string(), "{full}");
    assert!(full_bytes > 10_000, "full fixture size: {full_bytes}");

    let (warm_full, warm_bytes, _) = env
        .call_measured(
            &mut mcp,
            "project_resolve",
            json!({"detail_level": "full", "context_versions": full["context_versions"]}),
        )
        .await;
    assert_eq!(
        warm_full["unchanged"],
        json!(["brief", "pinned_decisions", "policy"]),
        "{warm_full}"
    );
    assert!(warm_full["projects"][0].get("brief").is_none());
    assert!(warm_full["projects"][0].get("pinned_decisions").is_none());
    assert!(warm_full["projects"][0].get("policy").is_none());
    assert!(warm_bytes * 4 < full_bytes, "{warm_bytes} vs {full_bytes}");
}

async fn verify_resolve_refusals(env: &Cl719Env) {
    let mut mcp = env.mcp(&env.folder_worker);
    for (args, code) in [
        (
            json!({"workspace_path": "/workspaces/checklist"}),
            "INVALID_INPUT",
        ),
        (json!({"detail_level": "verbose"}), "INVALID_INPUT"),
        (json!({"project_id": "missing-project"}), "FORBIDDEN"),
    ] {
        let err = env.err(&mut mcp, "project_resolve", args).await;
        assert_eq!(err["error"]["code"], code, "{err}");
    }
}

async fn verify_revoked_grants_and_bindings(env: &Cl719Env) {
    let db = &env.fixture.pool;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE issuer_id=$1 AND project_id=$2")
        .bind(&env.ambiguous_worker.issuer_id)
        .bind(OTHER_PROJECT)
        .execute(db)
        .await
        .unwrap();
    let mut mcp_amb = env.mcp(&env.ambiguous_worker);
    let narrowed = env.ok(&mut mcp_amb, "project_resolve", json!({})).await;
    assert_scope_only(&narrowed, "home", "only_candidate", PROJECT);
    assert_eq!(narrowed["candidate_count"], 1, "{narrowed}");
    let denied = env
        .err(
            &mut mcp_amb,
            "project_resolve",
            json!({"project_id": OTHER_PROJECT}),
        )
        .await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN", "{denied}");

    sqlx::query("UPDATE checklist.workspace_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(FOLDER_WS_ID)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE issuer_id=$1",
    )
    .bind(&env.folder_worker.issuer_id)
    .execute(db)
    .await
    .unwrap();
    let mut mcp_folder = env.mcp(&env.folder_worker);
    let revoked = env
        .raw_rpc(&mut mcp_folder, "project_resolve", json!({}))
        .await;
    let is_refused = revoked.get("error").is_some()
        || revoked["result"]["isError"] == true
        || revoked["result"]["structuredContent"]["state"] == "unregistered";
    assert!(
        is_refused,
        "revoked binding must not stay registered: {revoked}"
    );
}
