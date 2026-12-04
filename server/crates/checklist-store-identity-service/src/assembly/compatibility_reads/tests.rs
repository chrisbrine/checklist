use super::*;

#[test]
fn source_execution_projection_removes_worker_and_reviewer_paths() {
    let record = json!({"id":"run","output_path":"private","working_directory":"private","state":"finished"});
    let projected = project_execution(record.clone(), false);
    assert!(projected.get("output_path").is_none());
    assert!(projected.get("working_directory").is_none());
    assert_eq!(projected["state"], "finished");
    assert_eq!(project_execution(record.clone(), true), record);
}

#[test]
fn diagnostics_labels_never_expose_dynamic_record_families() {
    let mut counts = serde_json::Map::new();
    add_family_counts(
        &mut counts,
        vec![("private label".into(), 2), ("source_capture".into(), 3)],
    );
    assert!(counts.get("private label").is_none());
    assert_eq!(counts["other"], 2);
    assert_eq!(counts["source_capture"], 3);
    assert_eq!(counts["source_execution"], 0);
}

#[test]
fn compatibility_read_roles_are_explicit() {
    assert_eq!(compatibility_actions("diagnostics_summary").len(), 1);
    assert_eq!(
        compatibility_actions("diagnostics_summary")[0].role,
        "worker"
    );
    let actions = compatibility_actions("source_execution_get");
    assert_eq!(
        actions.iter().map(|action| action.role).collect::<Vec<_>>(),
        ["worker", "reviewer"]
    );
    for action in actions {
        assert_eq!(action.capability, "source_execution_get");
        assert!(matches!(action.permission, Permission::Read));
    }
    assert!(compatibility_actions("unknown").is_empty());
}

#[test]
fn compatibility_routes_keep_snapshot_grants_before_projection() {
    let source = include_str!("../compatibility_reads.rs");
    let body = source
        .split("pub async fn compatibility_read(")
        .nth(1)
        .unwrap();
    assert!(body.find("scoped_snapshot").unwrap() < body.find("compatibility_grant(").unwrap());
    assert!(
        body.find("compatibility_grant(").unwrap() < body.find("let data = match method").unwrap()
    );
    assert!(body.contains("agent_rule_changes='allowed'"));
    assert!(body.contains("WHERE project_id=$1 AND id=$2 AND family='source_execution'"));
}
