use super::{BrokerBinding, SourceCapture};
use checklist_domain::identity::capability_allows;
pub(in super::super) fn source_enabled(
    binding: &BrokerBinding,
    source: &dyn SourceCapture,
) -> bool {
    let child = binding.subagent.is_some();
    (child == binding.parent_session.is_some() && (!child || binding.is_container()))
        && binding.roles.contains("worker")
        && ["work_submit", "attachment_add", "task_get"]
            .into_iter()
            .all(|capability| capability_allows(&binding.capabilities, capability, true))
        && (binding.is_container()
            || matches!(
                (binding.provider.as_str(), binding.binding_scope.as_str()),
                ("codex", "codex_cli") | ("claude", "claude_cli")
            ))
        && source.git_capture_available()
}

#[cfg(test)]
mod tests {
    use super::super::tests::binding;
    use super::*;
    use serde_json::Value;
    use std::io;
    use uuid::Uuid;

    struct Host(bool);

    impl SourceCapture for Host {
        fn git_capture_available(&self) -> bool {
            self.0
        }

        fn sign(&self, _: &str, _: Uuid, _: &str, report: Value) -> io::Result<Value> {
            Ok(report)
        }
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
    fn unpaired_sessions_and_workers_without_all_grants_cannot_capture() {
        let root = binding("codex", "codex_container");
        let mut binding = root.clone();
        binding.subagent = Some("fixture-child".into());
        assert!(!source_enabled(&binding, &Host(true)));
        let mut binding = root.clone();
        binding.parent_session = Some("fixture-parent".into());
        assert!(!source_enabled(&binding, &Host(true)));
        for missing in ["work_submit", "attachment_add", "task_get"] {
            let mut binding = root.clone();
            binding.capabilities.remove(missing);
            assert!(!source_enabled(&binding, &Host(true)));
        }
    }

    #[test]
    fn paired_container_workers_can_capture_and_cli_children_cannot() {
        for (provider, scope) in [
            ("claude", "claude_container"),
            ("codex", "codex_container"),
            ("gemini", "gemini_container"),
            ("codex", "codex_cli"),
            ("claude", "claude_cli"),
        ] {
            let mut child = binding(provider, scope);
            child.parent_session = Some(Uuid::new_v4().to_string());
            child.subagent = Some("fixture-child".into());
            assert_eq!(source_enabled(&child, &Host(true)), child.is_container());
            assert!(!source_enabled(&child, &Host(false)));
        }
    }
}
