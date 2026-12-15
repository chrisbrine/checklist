//! CL-638 catalog differences from the recorded Swift catalog in a connected scope: each
//! description starts with its tool set label, and ignored compatibility arguments are no
//! longer published. Both checks use the server's own rules, so a description without its
//! set label or a published field that the service still reads stays unexplained. The unit
//! tests are in `tests/catalog_discovery.rs`.
use checklist_domain::catalog_rules::{ignored_field, tool_set};
use serde_json::Value;

pub(crate) const SETS: &str = "docs/mcp-contract.md#tool-sets-and-descriptions-cl-638";
pub(crate) const HIDDEN: &str = "docs/mcp-contract.md#hidden-compatibility-arguments-cl-638";

pub(super) fn reason(
    connected: bool,
    tool: &str,
    field: &str,
    (swift, rust): (Option<&Value>, Option<&Value>),
    definition: Option<&Value>,
) -> Option<&'static str> {
    if !connected {
        return None;
    }
    match field {
        "/description" => labelled(tool, swift?, rust?).then_some(SETS),
        "/inputSchema/properties/command_id" | "/inputSchema/properties/expected_revision" => {
            let read_only = definition?["annotations"]["readOnlyHint"] == true;
            let name = field.rsplit('/').next()?;
            (swift.is_some() && rust.is_none() && ignored_field(tool, read_only, name))
                .then_some(HIDDEN)
        }
        _ => None,
    }
}

fn labelled(tool: &str, swift: &Value, rust: &Value) -> bool {
    let (Some(set), Some(text)) = (tool_set(tool), rust.as_str()) else {
        return false;
    };
    swift.is_string()
        && text
            .strip_prefix(set.label())
            .and_then(|rest| rest.strip_prefix(": "))
            .is_some_and(|rest| !rest.trim().is_empty())
}
