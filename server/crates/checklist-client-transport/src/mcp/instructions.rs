//! The MCP `initialize` instructions that every Checklist shim sends. They hold, once,
//! the route rules that every tool shares, so tool descriptions need not repeat them
//! (CL-638). The conversation-proof steps appear only on a channel that still needs one.

const INSTRUCTIONS: &str = "Checklist coordinates project-scoped tickets, reviews and notes between agents. Use only discovered tools. Each tool description starts with its set: Work (routine ticket work, notes, attachments and operations), Coordination (Triages, batches, assignment, completion and handoffs), Review (independent reviews and findings) or Admin (project settings, rules, storage, backups, imports and media). Most turns need only Work tools; search by set name for the others. When a command returns command_outcome=accepted with an operation_id, call operation_wait with that ID and project_id for the final reply (checklist call --wait on the command line). Omit command_id on new writes; reuse the original ID with identical input only to recover an unknown outcome. \"Needs agent_rule_changes\" marks a command that works only while the owner allows agent rule changes; otherwise it returns HUMAN_CHANNEL_REQUIRED. Cite tickets and groups as KEY \"Title\" in notes and reports, and pass IDs or keys in arguments. For workflow rules load the installed checklist skill; service_info worker_skill reports its version, per-host availability and one recovery command with absolute paths.";
const PROOF: &str = "Until Checklist links this conversation, it offers only checklist_conversation_proof. Checklist then sends this conversation a message named \"Checklist\" with a one-time sealed challenge. Call checklist_conversation_proof at once with that exact value. The value goes back only to Checklist on this machine.";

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
        // The labels of checklist_wire::catalog_contract::ToolSet.
        for rule in [
            "Work (",
            "Coordination (",
            "Review (",
            "Admin (",
            "operation_wait",
            "Omit command_id on new writes",
            "Needs agent_rule_changes",
            "KEY \"Title\"",
            "service_info worker_skill",
        ] {
            assert!(INSTRUCTIONS.contains(rule), "{rule}");
        }
    }
}
