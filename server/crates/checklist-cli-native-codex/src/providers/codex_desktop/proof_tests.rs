//! Capability fixtures from the Codex source pinned for conversation proof.

use serde_json::Value;

fn pinned() -> Value {
    serde_json::from_str(include_str!("fixtures/pinned_app_capabilities.json")).unwrap()
}

#[test]
fn codex_proof_pinned_server_has_no_sharing_override() {
    let source = pinned();
    let config = &source["server_config_schema"];
    assert_eq!(config["additionalProperties"], false);
    assert!(config["properties"].get("mcp_connection_sharing").is_none());
    assert!(config["properties"].get("connection_sharing").is_none());
    let feature = source["sharing_feature"].as_str().unwrap();
    assert!(feature.contains("key: \"mcp_connection_sharing\""));
    assert!(feature.contains("default_enabled: true"));
}

#[test]
fn codex_proof_queue_race_has_no_atomic_empty_precondition() {
    let source = pinned();
    let request = source["queue_add_params"].as_str().unwrap();
    assert!(!request.contains("expected"));
    assert!(!request.contains("empty"));
    let enqueue = source["queue_enqueue"].as_str().unwrap();
    // The provider caps queue length. Another sender can enqueue after an
    // empty read because admission does not use the observed queue revision.
    assert!(enqueue.contains("COUNT(*) FROM queued_items WHERE thread_id = ?) < ?"));
    assert!(enqueue.contains(".bind(i64::try_from(MAX_QUEUE_ITEMS)?)"));
    assert!(!enqueue.contains("expected_revision"));
}

#[test]
fn codex_proof_stale_effect_has_no_provider_expiry() {
    let source = pinned();
    let request = source["queue_add_params"].as_str().unwrap();
    assert!(!request.contains("expiry"));
    assert!(!request.contains("expires"));
    assert!(!request.contains("deadline"));
    let enqueue = source["queue_enqueue"].as_str().unwrap();
    assert!(enqueue.contains("created_at_ms, updated_at_ms"));
    assert!(!enqueue.contains("expires"));
    assert!(!enqueue.contains("deadline"));
}

#[test]
fn codex_proof_template_labels_fallback_without_global_change() {
    let template = include_str!("../../../../../../deploy/clients/macos/codex.checklist.toml");
    assert!(template.contains("app-level conversation proof"));
    assert!(template.contains("Each tool call must carry its own thread ID from the host"));
    assert!(template.contains("command = \"/Library/ChecklistMachine/checklist\""));
    assert!(template.contains("6E composer"));
    assert!(template.contains(
        "Thread creation, native push, enrollment, and acknowledgment each need a receipt"
    ));
    let active_lines: Vec<_> = template
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();
    assert!(
        !active_lines
            .iter()
            .any(|line| line.contains("mcp_connection_sharing"))
    );
    assert!(!active_lines.iter().any(|line| line.contains("[features]")));
}
