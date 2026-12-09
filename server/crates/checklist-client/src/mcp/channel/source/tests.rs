use super::*;

struct Host(bool);

impl SourceCapture for Host {
    fn git_capture_available(&self) -> bool {
        self.0
    }
}

fn binding(provider: &str, scope: &str) -> BrokerBinding {
    serde_json::from_value(json!({
        "provider": provider, "native_installation": "fixture-machine", "conversation": "fixture-conversation",
        "workspace_id": "fixture-workspace", "root_ref": "fixture-root", "root_fingerprint": "ab".repeat(32),
        "binding_scope": scope, "roles": ["worker"], "capabilities": ["work_submit", "attachment_add"],
    })).unwrap()
}

#[test]
fn native_and_container_workers_need_a_matching_scope_and_available_git() {
    for (provider, scope) in [
        ("codex", "codex_cli"),
        ("claude", "claude_cli"),
        ("claude", "claude_container"),
        ("codex", "codex_container"),
    ] {
        let binding = binding(provider, scope);
        assert!(source_enabled(&binding, &Host(true)));
        assert!(!source_enabled(&binding, &Host(false)));
    }
    assert!(!source_enabled(
        &binding("claude", "codex_container"),
        &Host(true)
    ));
    assert!(!source_enabled(
        &binding("claude", "claude_desktop"),
        &Host(true)
    ));
}

#[test]
fn child_sessions_and_workers_without_both_grants_cannot_capture() {
    let root = binding("codex", "codex_container");
    let mut binding = root.clone();
    binding.subagent = Some("fixture-child".into());
    assert!(!source_enabled(&binding, &Host(true)));
    let mut binding = root.clone();
    binding.parent_session = Some("fixture-parent".into());
    assert!(!source_enabled(&binding, &Host(true)));
    for missing in ["work_submit", "attachment_add"] {
        let mut binding = root.clone();
        binding.capabilities.remove(missing);
        assert!(!source_enabled(&binding, &Host(true)));
    }
}
