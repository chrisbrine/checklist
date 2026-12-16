use super::{CANDIDATE_LIMIT, Candidate, resolution};
use checklist_store_core::Error;
use serde_json::{Value, json};

fn row(id: &str, prefix: &str, home: bool) -> Candidate {
    Candidate {
        id: id.into(),
        generation: 3,
        name: format!("Project {id}"),
        key_prefix: prefix.into(),
        archived: false,
        revision: 7,
        storage_order: 1,
        home,
        all_projects: false,
        folder: false,
        container: true,
        permission: "read".into(),
        roles: json!(["worker"]),
        attested: json!([]),
        owner_capabilities: None,
        agent: json!([]),
        workspace: json!([]),
        machine: json!([]),
    }
}

fn resolve(rows: Vec<Candidate>, explicit: Option<&str>) -> Value {
    resolution(rows, explicit).unwrap().value
}

fn ids(value: &Value) -> Vec<&str> {
    let rows = value["candidates"].as_array().unwrap();
    rows.iter().map(|row| row["id"].as_str().unwrap()).collect()
}

#[test]
fn a_verified_folder_binding_selects_its_project_among_other_candidates() {
    let mut home = row("b", "FB", true);
    home.folder = true;
    let value = resolve(vec![row("a", "CL", false), home], None);
    assert_eq!(value["state"], "registered");
    assert_eq!(value["binding_source"], "folder");
    assert_eq!(value["selected_by"], "binding");
    assert_eq!(value["project_id"], "b");
    assert_eq!(value["home_project_id"], "b");
    assert_eq!(ids(&value), ["b", "a"]);
    assert_eq!(value["candidates"][0]["access"], "binding");
    assert_eq!(value["candidates"][1]["access"], "workspace");
}

#[test]
fn a_non_container_workspace_binding_is_verified() {
    let mut home = row("a", "CL", true);
    home.container = false;
    let value = resolve(vec![home], None);
    assert_eq!(value["binding_source"], "workspace");
    assert_eq!(value["selected_by"], "binding");
    assert_eq!(value["project_id"], "a");
}

#[test]
fn a_container_home_with_other_choices_is_ambiguous_and_exposes_no_default() {
    let mut fallback = row("c", "ME", false);
    fallback.all_projects = true;
    let value = resolve(
        vec![row("a", "CL", true), row("b", "VF", false), fallback],
        None,
    );
    assert_eq!(value["state"], "ambiguous");
    assert_eq!(value["binding_source"], "home");
    assert_eq!(value["project_id"], Value::Null);
    assert_eq!(value["selected_by"], Value::Null);
    assert_eq!(value["home_project_id"], "a");
    assert_eq!(value["candidate_count"], 3);
    assert_eq!(value["candidates"][2]["access"], "all_projects");
    for candidate in value["candidates"].as_array().unwrap() {
        let keys: Vec<_> = candidate.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            ["access", "archived", "id", "key_prefix", "name", "revision"]
        );
        assert_eq!(candidate["revision"], 7);
    }
}

#[test]
fn a_single_container_candidate_is_the_only_scope() {
    let value = resolve(vec![row("a", "CL", true)], None);
    assert_eq!(value["state"], "registered");
    assert_eq!(value["binding_source"], "home");
    assert_eq!(value["selected_by"], "only_candidate");
}

#[test]
fn fallback_only_access_without_a_binding_is_unregistered() {
    let value = resolve(Vec::new(), None);
    assert_eq!(value["state"], "unregistered");
    assert_eq!(value["binding_source"], "none");
    assert_eq!(value["home_project_id"], Value::Null);
    assert_eq!(value["candidates"], json!([]));
    assert!(matches!(
        resolution(Vec::new(), Some("a")),
        Err(Error::Unauthorized)
    ));
}

#[test]
fn explicit_selection_picks_an_accessible_project_and_refuses_others() {
    let rows = || vec![row("a", "CL", true), row("b", "VF", false)];
    let selected = resolution(rows(), Some("b")).unwrap();
    assert_eq!(selected.selected, Some(("b".into(), 3)));
    assert_eq!(selected.value["state"], "registered");
    assert_eq!(selected.value["selected_by"], "explicit");
    assert_eq!(selected.value["binding_source"], "home");
    assert_eq!(ids(&selected.value), ["b", "a"]);
    assert!(matches!(
        resolution(rows(), Some("z")),
        Err(Error::Unauthorized)
    ));
}

#[test]
fn shared_key_prefixes_are_reported_once() {
    let rows = vec![
        row("a", "CL", true),
        row("b", "CL", false),
        row("c", "VF", false),
        row("d", "CL", false),
    ];
    let value = resolve(rows, None);
    assert_eq!(value["duplicate_key_prefixes"], json!(["CL"]));
}

#[test]
fn candidates_stop_at_the_limit_and_keep_the_home_first() {
    let mut rows: Vec<_> = (0..=CANDIDATE_LIMIT)
        .map(|n| row(&format!("p{n:03}"), "P", false))
        .collect();
    rows.push(row("zz", "H", true));
    let value = resolve(rows, None);
    assert_eq!(value["candidate_count"], CANDIDATE_LIMIT + 2);
    assert_eq!(value["candidates_truncated"], true);
    assert_eq!(
        value["candidates"].as_array().unwrap().len(),
        CANDIDATE_LIMIT
    );
    assert_eq!(value["candidates"][0]["id"], "zz");
}
