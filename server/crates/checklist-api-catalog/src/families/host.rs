use super::Tool;

pub(super) fn extend(tools: &mut Vec<Tool>) {
    tools.extend([
        Tool::read("service_info", &[], &[])
            .described("Read Checklist connection status.")
            .with_actions([]),
        Tool::command("codex_thread_start", &["task_id"], &[])
            .described("Prepare one call to the agent's own codex_app.create_thread in its enrolled workspace."),
        Tool::read("diagnostics_summary", &["project_id"], &["project_id"]),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_diagnostics_and_preparation_keep_separate_authority() {
        let mut tools = Vec::new();
        extend(&mut tools);
        let diagnostics = &tools[0];
        assert_eq!(diagnostics.name, "service_info");
        assert!(diagnostics.actions.is_empty());
        assert!(diagnostics.read_only);
        let start = &tools[1];
        assert_eq!(start.actions.len(), 1);
        assert_eq!(start.actions[0].role, "worker");
        assert_eq!(start.actions[0].capability, "codex_thread_start");
        let definition = start.definition();
        let properties = &definition["inputSchema"]["properties"];
        for forbidden in ["outcome", "thread_id", "detail"] {
            assert!(properties.get(forbidden).is_none());
        }
        let required = definition["inputSchema"]["required"].as_array().unwrap();
        assert!(required.iter().any(|name| name == "task_id"));
        assert!(required.iter().any(|name| name == "command_id"));
        assert_eq!(definition["annotations"]["idempotentHint"], true);
    }
}
