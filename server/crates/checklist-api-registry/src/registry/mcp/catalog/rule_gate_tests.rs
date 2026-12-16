//! CL-638: the `Needs agent_rule_changes (else CODE).` markers follow the one gate table.
//! The difftest target `rule_gate_inventory` keeps that table complete against the
//! reviewed inventory of every gate in the server source.
use super::*;
use checklist_domain::catalog_rules::{RULE_CHANGE_GATES, rule_change_marker};

#[test]
fn every_gated_command_is_published_and_carries_its_marker() {
    for (name, _) in RULE_CHANGE_GATES {
        assert!(
            find_tool(name).is_some(),
            "{name} is gated but not published"
        );
    }
    for tool in tools() {
        let definition = tool.definition();
        let description = definition["description"].as_str().unwrap();
        match rule_change_marker(tool.name) {
            Some(marker) => assert!(
                description.contains(&marker),
                "{}: {description}",
                tool.name
            ),
            None => assert!(
                !description.contains("agent_rule_changes (else"),
                "{} is marked but not gated",
                tool.name
            ),
        }
    }
}
