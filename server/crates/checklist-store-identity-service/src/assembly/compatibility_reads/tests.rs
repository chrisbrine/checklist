use super::process_identity::{ExecutableSource, ProcessIdentity, ProcessIdentityCache};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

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
fn diagnostics_response_reads_cached_identity_without_hashing_or_db_access() {
    let cache = ProcessIdentityCache::new();
    let hash_calls = AtomicUsize::new(0);
    let make_snapshot = || DiagnosticsSnapshot {
        observed_at: "2026-12-19T20:05:00.000000Z".into(),
        record_counts: serde_json::Map::from_iter([("project".into(), json!(1))]),
        backup: Some(json!({"generations": 2})),
    };

    // Before startup init, reading the cache for diagnostics triggers zero hashing.
    let uninitialized = build_diagnostics_response(make_snapshot(), cache.get());
    assert_eq!(hash_calls.load(Ordering::SeqCst), 0);
    assert!(uninitialized["service"]["executable_sha256"].is_null());
    assert!(uninitialized["service"]["started_at"].is_null());
    assert_eq!(uninitialized["backup"]["generations"], 2);

    // Startup computes and caches once.
    let expected_digest = "a".repeat(64);
    cache.init_with(|| {
        hash_calls.fetch_add(1, Ordering::SeqCst);
        ProcessIdentity {
            executable_sha256: Some(expected_digest.clone()),
            started_at: "2026-12-19T20:00:00Z".into(),
            executable_source: ExecutableSource::ProcSelfExe,
        }
    });
    assert_eq!(hash_calls.load(Ordering::SeqCst), 1);

    // Repeated diagnostics responses read cached values with zero hashing and no DB connection.
    for _ in 0..3 {
        let body = build_diagnostics_response(make_snapshot(), cache.get());
        assert_eq!(body["service"]["executable_sha256"], expected_digest);
        assert_eq!(body["service"]["started_at"], "2026-12-19T20:00:00Z");
        assert_eq!(body["service"]["state"], "responsive");
        assert_eq!(body["record_counts"]["project"], 1);
    }
    assert_eq!(hash_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn diagnostics_summary_releases_db_transaction_before_reading_process_identity() {
    let source = include_str!("../compatibility_reads.rs");
    let read_body = source
        .split("pub async fn compatibility_read(")
        .nth(1)
        .unwrap()
        .split("async fn compatibility_grant(")
        .next()
        .unwrap();
    let snapshot_pos = read_body.find("diagnostics(&mut tx").unwrap();
    let commit_pos = read_body.find("tx.commit().await?").unwrap();
    let cached_pos = read_body
        .find("process_identity::cached_process_identity()")
        .unwrap();
    assert!(snapshot_pos < commit_pos);
    assert!(commit_pos < cached_pos);

    let snapshot_body = source
        .split("async fn diagnostics(")
        .nth(1)
        .unwrap()
        .split("fn build_diagnostics_response(")
        .next()
        .unwrap();
    assert!(!snapshot_body.contains("process_identity"));
    assert!(!source.contains("init_process_identity"));
    assert!(!source.contains("hash_reader"));
}
