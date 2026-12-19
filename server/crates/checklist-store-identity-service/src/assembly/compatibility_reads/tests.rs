use super::*;

#[test]
fn source_execution_metadata_never_contains_local_paths() {
    let record = json!({"id":"run","output_path":"private","working_directory":"private","state":"finished"});
    let projected = project_execution(record);
    assert!(projected.get("output_path").is_none());
    assert!(projected.get("working_directory").is_none());
    assert_eq!(projected["state"], "finished");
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

#[test]
fn diagnostics_service_build_id_uses_release_commit_when_present() {
    assert_eq!(service_build_id(None), "development");
    assert_eq!(service_build_id(Some("   ")), "development");
    assert_eq!(service_build_id(Some(" 18b1e45f ")), "18b1e45f");
}

#[test]
fn diagnostics_process_identity_exposes_self_executable_digest_and_start_time() {
    assert_eq!(
        hash_reader(&b""[..]).as_deref(),
        Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
    );
    assert_ne!(
        hash_reader(&b"release-v1"[..]),
        hash_reader(&b"release-v2"[..])
    );

    let first = process_identity();
    let second = process_identity();
    let digest = first
        .executable_sha256
        .as_deref()
        .expect("current_exe sha256");
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );
    assert_eq!(first.executable_sha256, second.executable_sha256);
    assert_eq!(first.started_at, second.started_at);

    let parsed = time::OffsetDateTime::parse(
        &first.started_at,
        &time::format_description::well_known::Rfc3339,
    )
    .expect("started_at must be valid RFC3339");
    assert!(parsed <= time::OffsetDateTime::now_utc());
}
