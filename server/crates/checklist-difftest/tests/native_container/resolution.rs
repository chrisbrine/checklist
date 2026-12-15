//! CL-637: `service_info` and `project_resolve` report one resolution of the
//! conversation's scope, with compact candidates and the selected project's row only.
use super::*;
use checklist_domain::identity::Audience;

async fn resolve(case: &Case, agent: &Credentials, args: Value) -> Value {
    case.http
        .mcp(agent, "project_resolve", &args, json!({}))
        .await
}

fn candidate_ids(resolved: &Value) -> Vec<&str> {
    let rows = resolved["candidates"].as_array().expect("candidates");
    rows.iter().map(|row| row["id"].as_str().unwrap()).collect()
}

/// Both tools agree, and only a selected project supplies its full row.
async fn agreed(case: &Case, agent: &Credentials) -> Value {
    let mut resolved = resolve(case, agent, json!({})).await;
    let info = case
        .http
        .mcp(agent, "service_info", &json!({}), json!({}))
        .await;
    let rows = resolved
        .as_object_mut()
        .unwrap()
        .remove("projects")
        .unwrap();
    let caller = &info["caller"];
    assert_eq!(caller["project_resolution"], resolved, "{info}");
    assert_eq!(caller["project_id"], resolved["project_id"], "{info}");
    assert_eq!(caller["home_project_id"], resolved["home_project_id"]);
    let (status, http) = case.http.get(agent, "/v1/queries/project_resolve").await;
    assert_eq!(status, StatusCode::OK, "{http}");
    assert_eq!(http["data"]["projects"], rows, "{http}");
    assert_rows(&resolved, &rows);
    resolved
}

fn assert_rows(resolved: &Value, rows: &Value) {
    for row in resolved["candidates"].as_array().unwrap() {
        assert!(row.get("policy").is_none() && row.get("pinned_decisions").is_none());
    }
    let Some(id) = resolved["project_id"].as_str() else {
        // Without a selection, `projects` keeps only the compact candidates.
        assert_eq!(rows, &resolved["candidates"]);
        return;
    };
    assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows[0]["id"], id);
    assert!(rows[0]["policy"].is_object(), "{rows}");
}

async fn assert_selected(case: &Case, agent: &Credentials, project: &str) {
    let selected = resolve(case, agent, json!({"project_id":project})).await;
    assert_eq!(selected["state"], "registered", "{selected}");
    assert_eq!(selected["selected_by"], "explicit");
    assert_eq!(selected["project_id"], project);
    assert_eq!(selected["projects"][0]["id"], project);
    assert_eq!(selected["projects"].as_array().unwrap().len(), 1);
    let path = format!("/v1/queries/project_resolve?project_id={project}");
    let (status, http) = case.http.get(agent, &path).await;
    assert_eq!(status, StatusCode::OK, "{http}");
    assert_eq!(http["data"], selected);
}

async fn assert_unselectable(case: &Case, agent: &Credentials, project: &str) {
    let args = json!({"project_id":project});
    let refused = resolve(case, agent, args.clone()).await;
    assert_eq!(refused["error"]["code"], "FORBIDDEN", "{refused}");
    let info = case.http.mcp(agent, "service_info", &args, json!({})).await;
    assert_eq!(info["error"]["code"], "FORBIDDEN", "{info}");
}

#[tokio::test]
async fn a_single_container_binding_has_one_scope_in_both_tools() {
    let case = Case::new("claude", false, false).await;
    for agent in [&case.root, &case.child] {
        let resolved = agreed(&case, agent).await;
        assert_eq!(resolved["state"], "registered", "{resolved}");
        assert_eq!(resolved["binding_source"], "home");
        assert_eq!(resolved["selected_by"], "only_candidate");
        assert_eq!(resolved["project_id"], PROJECT);
        assert_eq!(candidate_ids(&resolved), [PROJECT]);
        assert_eq!(resolved["candidates"][0]["access"], "binding");
    }
    assert_unselectable(&case, &case.root, OTHER_PROJECT).await;
}

#[tokio::test]
async fn projects_sharing_the_home_workspace_need_an_explicit_scope() {
    let case = Case::new("codex", false, true).await;
    let resolved = agreed(&case, &case.root).await;
    assert_eq!(resolved["state"], "ambiguous", "{resolved}");
    assert_eq!(resolved["binding_source"], "home");
    assert_eq!(resolved["selected_by"], Value::Null);
    assert_eq!(resolved["home_project_id"], PROJECT);
    assert_eq!(candidate_ids(&resolved), [PROJECT, OTHER_PROJECT]);
    assert_eq!(resolved["candidates"][1]["access"], "all_projects");
    // Both fixture projects use the display key prefix ID.
    assert_eq!(resolved["duplicate_key_prefixes"], json!(["ID"]));
    assert_selected(&case, &case.root, OTHER_PROJECT).await;
    assert_unselectable(&case, &case.root, "missing-project").await;
    // An admitted write never falls back to a default project.
    let token = &case.root.access_token;
    let admission = case.fixture.service.mint(token, Audience::Agent).await;
    let admission = admission.unwrap();
    let args = json!({"title":"Unscoped ticket","command_id":admission.command_id.to_string()});
    let meta = json!({"checklist/command-admission":admission.proof()});
    let write = case.http.mcp(&case.root, "task_create", &args, meta).await;
    assert_eq!(write["error"]["code"], "INVALID_INPUT", "{write}");
}

#[tokio::test]
async fn a_separate_workspace_grant_is_a_workspace_candidate() {
    let case = Case::new("codex", true, false).await;
    let resolved = agreed(&case, &case.child).await;
    assert_eq!(resolved["state"], "ambiguous", "{resolved}");
    assert_eq!(candidate_ids(&resolved), [PROJECT, OTHER_PROJECT]);
    assert_eq!(resolved["candidates"][1]["access"], "workspace");
}

async fn assert_only_home(case: &Case, agent: &Credentials, revoked: &[&str]) {
    let resolved = agreed(case, agent).await;
    assert_eq!(resolved["state"], "registered", "{resolved}");
    assert_eq!(candidate_ids(&resolved), [PROJECT]);
    for project in revoked {
        assert_unselectable(case, agent, project).await;
    }
}

#[tokio::test]
async fn revoked_fallback_access_leaves_the_next_call_and_the_next_enrollment() {
    let mut case = Case::new("claude", false, true).await;
    let first = case.http.create_project(&case.fixture).await;
    let second = case.http.create_project(&case.fixture).await;
    let resolved = agreed(&case, &case.root).await;
    assert_eq!(resolved["candidate_count"], 4, "{resolved}");
    assert_eq!(resolved["duplicate_key_prefixes"], json!(["AF", "ID"]));
    assert_eq!(candidate_ids(&resolved)[0], PROJECT);
    assert_selected(&case, &case.child, &second).await;

    case.http
        .replace_scope(&case.fixture, MACHINE_ID, &["full"], Some(false))
        .await;
    for agent in [&case.root, &case.child] {
        assert_only_home(&case, agent, &[OTHER_PROJECT, &first, &second]).await;
    }
    case.assert_refused(&second).await;
    case.reenroll().await;
    assert_eq!(candidate_ids(&agreed(&case, &case.root).await), [PROJECT]);
}
