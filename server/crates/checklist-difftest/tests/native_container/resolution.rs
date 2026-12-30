//! CL-637 / CL-719: `service_info` and `project_resolve` report one scope, with compact
//! candidates by default and the selected project's full row only on `detail_level: "full"`.
use super::*;
use checklist_domain::identity::Audience;

async fn resolve(c: &Case, a: &Credentials, args: Value) -> Value {
    c.http.mcp(a, "project_resolve", &args, json!({})).await
}

fn candidate_ids(r: &Value) -> Vec<&str> {
    let rows = r["candidates"].as_array().expect("candidates");
    rows.iter().map(|row| row["id"].as_str().unwrap()).collect()
}

fn check(v: &Value, expected: Value) {
    for (k, val) in expected.as_object().unwrap() {
        assert_eq!(&v[k], val, "{k}: {v}");
    }
}

async fn agreed(c: &Case, a: &Credentials) -> Value {
    let mut r = resolve(c, a, json!({})).await;
    let info = c.http.mcp(a, "service_info", &json!({}), json!({})).await;
    let (s, hs) = c.http.get(a, "/v1/queries/project_resolve").await;
    assert_eq!((s, &hs["data"]), (StatusCode::OK, &r), "{hs}");
    let detail = r.as_object_mut().unwrap().remove("detail_level");
    assert_eq!(detail, Some(json!("scope")));
    assert!(r.get("projects").is_none(), "{r}");
    let caller = &info["caller"];
    assert_eq!(caller["project_resolution"], r, "{info}");
    assert_eq!(caller["project_id"], r["project_id"], "{info}");
    assert_eq!(caller["home_project_id"], r["home_project_id"]);
    let full = resolve(c, a, json!({"detail_level": "full"})).await;
    let path = "/v1/queries/project_resolve?detail_level=full";
    let (status, http) = c.http.get(a, path).await;
    assert_eq!(status, StatusCode::OK, "{http}");
    assert_eq!(http["data"]["projects"], full["projects"], "{http}");
    assert_rows(&r, &full["projects"]);
    r
}

fn assert_rows(r: &Value, rows: &Value) {
    for row in r["candidates"].as_array().unwrap() {
        assert!(row.get("policy").is_none() && row.get("pinned_decisions").is_none());
    }
    let Some(id) = r["project_id"].as_str() else {
        assert_eq!(rows, &r["candidates"]);
        return;
    };
    assert_eq!(rows.as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(rows[0]["id"], id);
    assert!(rows[0]["policy"].is_object(), "{rows}");
}

async fn assert_selected(c: &Case, a: &Credentials, p: &str) {
    let sel = resolve(c, a, json!({"project_id": p, "detail_level": "full"})).await;
    let exp = json!({"state":"registered","selected_by":"explicit","project_id":p});
    check(&sel, exp);
    assert_eq!(sel["projects"][0]["id"], p);
    assert_eq!(sel["projects"].as_array().unwrap().len(), 1);
    let path = format!("/v1/queries/project_resolve?project_id={p}&detail_level=full");
    let (status, http) = c.http.get(a, &path).await;
    assert_eq!(status, StatusCode::OK, "{http}");
    assert_eq!(http["data"], sel);
}

async fn assert_unselectable(c: &Case, a: &Credentials, p: &str) {
    let args = json!({"project_id": p});
    let refused = resolve(c, a, args.clone()).await;
    assert_eq!(refused["error"]["code"], "FORBIDDEN", "{refused}");
    let info = c.http.mcp(a, "service_info", &args, json!({})).await;
    assert_eq!(info["error"]["code"], "FORBIDDEN", "{info}");
}

#[checklist_test_pg::pg_test]
async fn a_single_container_binding_has_one_scope_in_both_tools() {
    let c = Case::new("claude", false, false).await;
    let exp = json!({"state":"registered","binding_source":"home","selected_by":"only_candidate","project_id":PROJECT});
    for a in [&c.root, &c.child] {
        let r = agreed(&c, a).await;
        check(&r, exp.clone());
        assert_eq!(candidate_ids(&r), [PROJECT]);
        assert_eq!(r["candidates"][0]["access"], "binding");
    }
    assert_unselectable(&c, &c.root, OTHER_PROJECT).await;
}

#[checklist_test_pg::pg_test]
async fn projects_sharing_the_home_workspace_need_an_explicit_scope() {
    let c = Case::new("codex", false, true).await;
    let r = agreed(&c, &c.root).await;
    let exp = json!({"state":"ambiguous","binding_source":"home","selected_by":null,"home_project_id":PROJECT,"duplicate_key_prefixes":["ID"]});
    check(&r, exp);
    assert_eq!(candidate_ids(&r), [PROJECT, OTHER_PROJECT]);
    assert_eq!(r["candidates"][1]["access"], "all_projects");
    assert_selected(&c, &c.root, OTHER_PROJECT).await;
    assert_unselectable(&c, &c.root, "missing-project").await;
    let svc = &c.fixture.service;
    let adm = svc.mint(&c.root.access_token, Audience::Agent).await;
    let adm = adm.unwrap();
    let args = json!({"title":"Unscoped ticket","command_id":adm.command_id.to_string()});
    let meta = json!({"checklist/command-admission":adm.proof()});
    let write = c.http.mcp(&c.root, "task_create", &args, meta).await;
    assert_eq!(write["error"]["code"], "INVALID_INPUT", "{write}");
}

#[checklist_test_pg::pg_test]
async fn a_separate_workspace_grant_is_a_workspace_candidate() {
    let c = Case::new("codex", true, false).await;
    let r = agreed(&c, &c.child).await;
    assert_eq!(r["state"], "ambiguous", "{r}");
    assert_eq!(candidate_ids(&r), [PROJECT, OTHER_PROJECT]);
    assert_eq!(r["candidates"][1]["access"], "workspace");
}

async fn assert_only_home(c: &Case, a: &Credentials, revoked: &[&str]) {
    let r = agreed(c, a).await;
    assert_eq!(r["state"], "registered", "{r}");
    assert_eq!(candidate_ids(&r), [PROJECT]);
    for p in revoked {
        assert_unselectable(c, a, p).await;
    }
}

#[checklist_test_pg::pg_test]
async fn revoked_fallback_access_leaves_the_next_call_and_the_next_enrollment() {
    let mut c = Case::new("claude", false, true).await;
    let first = c.http.create_project(&c.fixture).await;
    let second = c.http.create_project(&c.fixture).await;
    let r = agreed(&c, &c.root).await;
    let exp = json!({"candidate_count":4,"duplicate_key_prefixes":["AF","ID"]});
    check(&r, exp);
    assert_eq!(candidate_ids(&r)[0], PROJECT);
    assert_selected(&c, &c.child, &second).await;
    let f = &c.fixture;
    c.http
        .replace_scope(f, MACHINE_ID, &["full"], Some(false))
        .await;
    for a in [&c.root, &c.child] {
        assert_only_home(&c, a, &[OTHER_PROJECT, &first, &second]).await;
    }
    c.assert_refused(&second).await;
    c.reenroll().await;
    assert_eq!(candidate_ids(&agreed(&c, &c.root).await), [PROJECT]);
}
