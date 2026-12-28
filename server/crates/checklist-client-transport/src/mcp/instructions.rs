//! The MCP `initialize` instructions that every Checklist shim sends. They hold, once,
//! the route rules that every tool shares, so tool descriptions need not repeat them
//! (CL-638). The conversation-proof steps appear only on a channel that still needs one.

const INSTRUCTIONS: &str = "Checklist coordinates project-scoped tickets, reviews and notes. Use only discovered tools. Search Work (tickets), Coordination (Triages), Review (independent checks), Admin (settings). For status use task_list with keys and fields. Use checklist call --wait only on the initial call. On command_outcome=accepted use operation_wait with operation_id and project_id. Do not resend. Omit command_id on new writes. Reuse the same ID and identical input only to recover an unknown outcome. \"Needs agent_rule_changes (else CODE)\" means agent_rule_changes=owner_only refuses with CODE. Cite KEY \"Title\" in reports and notes, pass IDs or keys. See checklist skill and service_info worker_skill for version, availability and recovery.";
const PROOF: &str = "Until Checklist links this conversation, it offers only checklist_conversation_proof. Checklist then sends this conversation a message named \"Checklist\" with a one-time sealed challenge. Call checklist_conversation_proof at once with that exact value. The value goes back only to Checklist on this machine.";

/// The description of a broker-local tool: its set label from the catalog, then `text`.
pub fn labelled(name: &str, text: &str) -> String {
    checklist_domain::catalog_rules::tool_set(name)
        .map_or_else(|| text.to_owned(), |set| format!("{}: {text}", set.label()))
}

/// The session instructions; `proof` adds the conversation-proof steps.
pub fn session_instructions(proof: bool) -> String {
    if proof {
        [INSTRUCTIONS, PROOF].join(" ")
    } else {
        INSTRUCTIONS.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_domain::catalog_rules::{ToolSet, rule_change_marker, tool_set};

    #[test]
    fn proof_steps_appear_only_when_a_proof_is_due() {
        assert_eq!(session_instructions(false), INSTRUCTIONS);
        assert!(!INSTRUCTIONS.contains("checklist_conversation_proof"));
        assert_eq!(
            session_instructions(true),
            format!("{INSTRUCTIONS} {PROOF}")
        );
        assert!(PROOF.contains("checklist_conversation_proof"));
    }

    #[test]
    fn instructions_name_every_tool_set_and_the_shared_route_rules() {
        for set in ToolSet::ALL {
            let label = format!("{} (", set.label());
            assert!(INSTRUCTIONS.contains(&label), "{label}");
        }
        for rule in [
            "Use only discovered tools",
            "task_list with keys and fields",
            "Use checklist call --wait only on the initial call.",
            "On command_outcome=accepted use operation_wait with operation_id and project_id. Do not resend.",
            "same ID and identical input only to recover an unknown outcome",
            "agent_rule_changes=owner_only",
            "Omit command_id on new writes",
            "KEY \"Title\"",
            "service_info worker_skill",
        ] {
            assert!(INSTRUCTIONS.contains(rule), "{rule}");
        }
        // The marker that the catalog appends to every gated command.
        let marker = rule_change_marker("backup_create").unwrap();
        let generic = marker.replace("FORBIDDEN", "CODE");
        assert!(
            INSTRUCTIONS.contains(generic.trim_end_matches('.')),
            "{generic}"
        );
    }

    #[test]
    fn broker_tools_carry_their_set_labels() {
        for name in [crate::mcp::SOURCE_TOOL, "project_workspace_bind"] {
            let set = tool_set(name).unwrap();
            assert_eq!(labelled(name, "Text."), format!("{}: Text.", set.label()));
        }
        let tool = crate::mcp::source_tool();
        let description = tool["description"].as_str().unwrap();
        assert!(description.starts_with("Work: Capture"), "{description}");
    }
}
