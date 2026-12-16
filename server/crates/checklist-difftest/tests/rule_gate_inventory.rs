//! CL-638: the reviewed inventory of every agent `agent_rule_changes` gate keeps the gate
//! table (`checklist-wire` `catalog_gates.rs`) complete. A new check of the switch, a new
//! call on a recorded route to a check, or a command that a route names without a table
//! entry fails until the table is reviewed. The registry unit test
//! `every_gated_command_is_published_and_carries_its_marker` checks the published markers.
#[path = "rule_gate_inventory/inventory.rs"]
mod inventory;
#[path = "rule_gate_inventory/source.rs"]
mod source;

use checklist_domain::catalog_rules::{RULE_CHANGE_GATES, tool_set};
use inventory::{GATES, Gate, OTHER_FILES};
use std::collections::BTreeSet;

const SWITCH: &str = "agent_rule_changes";

/// Every production file that names the switch outside its test items is a reviewed gate
/// file or a reviewed file that only stores, shows or describes the switch.
#[test]
fn every_agent_rule_changes_source_file_is_reviewed() {
    let found: BTreeSet<&str> = source::files()
        .iter()
        .filter(|(_, text)| text.contains(SWITCH))
        .map(|(path, _)| path.as_str())
        .collect();
    let known: BTreeSet<&str> = GATES
        .iter()
        .map(|gate| gate.file)
        .chain(OTHER_FILES)
        .collect();
    let new: Vec<_> = found.difference(&known).collect();
    let gone: Vec<_> = known.difference(&found).collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "review RULE_CHANGE_GATES and the gate inventory: new {new:?}, gone {gone:?}"
    );
}

/// In each gate file the switch is read only inside the reviewed gate functions.
#[test]
fn every_gate_check_sits_in_a_reviewed_function() {
    for gate in &GATES {
        let text = &source::files()[gate.file];
        let functions = source::functions_naming(text, SWITCH);
        let reviewed: BTreeSet<String> = gate.functions.iter().map(|f| (*f).to_owned()).collect();
        assert_eq!(functions, reviewed, "review the gates in {}", gate.file);
    }
}

/// Each recorded call on the route to a gate keeps its production call lines, so a new
/// caller of a gate function fails until its commands are in the table.
#[test]
fn every_gate_route_keeps_its_reviewed_calls() {
    for gate in &GATES {
        for (prefix, call, count) in gate.calls {
            let lines = source::call_lines(prefix, call);
            assert_eq!(
                lines.len(),
                *count,
                "review the callers of {call}: {lines:#?}"
            );
        }
    }
}

/// The gates together refuse exactly the table's commands, and every published command
/// that a gate function or a recorded route call names is one that its gate refuses.
#[test]
fn every_named_route_command_is_in_the_table() {
    let table: BTreeSet<&str> = RULE_CHANGE_GATES.iter().map(|(name, _)| *name).collect();
    let refused: BTreeSet<&str> = GATES
        .iter()
        .flat_map(|gate| gate.commands)
        .copied()
        .collect();
    assert_eq!(refused, table);
    for gate in &GATES {
        let named = route_text(gate);
        let unlisted: Vec<&str> = source::literals(&named)
            .filter(|literal| tool_set(literal).is_some() && !gate.commands.contains(literal))
            .collect();
        assert!(unlisted.is_empty(), "{}: {unlisted:?}", gate.file);
    }
}

/// The project service refuses each registry `PROJECT_COMMANDS` entry that its gate names
/// by prefix or by name. `project_create` creates the project before that gate.
#[test]
fn project_gate_covers_its_named_registry_commands() {
    let gate = gate_in("checklist-store-project-service/src/projects/mod.rs");
    let named: Vec<String> = source::literals(&route_text(gate))
        .map(str::to_owned)
        .collect();
    let actions = &source::files()["checklist-api-registry/src/registry/commands/actions.rs"];
    let list = actions
        .split("PROJECT_COMMANDS: &[&str] = &[")
        .nth(1)
        .unwrap();
    let refused: BTreeSet<&str> = source::literals(&list[..list.find("];").unwrap()])
        .filter(|name| *name != "project_create")
        .filter(|name| named.iter().any(|literal| names(literal, name)))
        .collect();
    assert_eq!(refused, gate.commands.iter().copied().collect());
}

/// The media gates follow the domain's own method lists.
#[test]
fn media_gates_follow_the_domain_methods() {
    use checklist_domain::{media_decisions, media_intake};
    let decisions = gate_in("checklist-store-media-service/src/media_decisions/mod.rs");
    let setting: BTreeSet<&str> = media_decisions::METHODS
        .iter()
        .filter(|method| method.setting())
        .map(|method| method.name())
        .collect();
    assert_eq!(setting, decisions.commands.iter().copied().collect());
    let intake = gate_in("checklist-store-media-intake/src/engine.rs");
    assert_eq!(intake.commands, [media_intake::Method::Publish.name()]);
}

fn gate_in(file: &str) -> &'static Gate {
    GATES.iter().find(|gate| gate.file == file).unwrap()
}

/// The gate functions and the recorded route call lines of one gate.
fn route_text(gate: &Gate) -> String {
    let text = &source::files()[gate.file];
    let bodies = gate
        .functions
        .iter()
        .map(|function| source::function_body(text, function).to_owned());
    let calls = gate
        .calls
        .iter()
        .flat_map(|(prefix, call, _)| source::call_lines(prefix, call));
    bodies.chain(calls).collect::<Vec<_>>().join("\n")
}

/// Whether a literal names `command`, exactly or as a prefix ending in `_`.
fn names(literal: &str, command: &str) -> bool {
    literal == command || (literal.ends_with('_') && command.starts_with(literal))
}
