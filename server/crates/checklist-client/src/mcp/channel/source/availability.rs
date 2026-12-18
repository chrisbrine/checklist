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
#[path = "availability_tests.rs"]
mod tests;
