//! Iterative raw-credential guard for direct HTTP/MCP `external_item_*` arguments (§7.1).

use checklist_integration_core::{IntegrationRefusalCode, contains_raw_credential};
use serde_json::{Map, Value};

use crate::error::IntakeError;

const MAX_SCAN_DEPTH: usize = 64;

/// Reject any JSON value containing raw provider credentials at any key or string depth,
/// without echoing the offending secret value.
pub fn reject_raw_credentials_in_json(root: &Value) -> Result<(), IntakeError> {
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        if depth > MAX_SCAN_DEPTH {
            return Err(IntakeError::invalid("JSON nesting exceeds maximum depth"));
        }
        visit_node(node, depth, &mut stack)?;
    }
    Ok(())
}

fn visit_node<'a>(
    node: &'a Value,
    depth: usize,
    stack: &mut Vec<(&'a Value, usize)>,
) -> Result<(), IntakeError> {
    match node {
        Value::String(text) if contains_raw_credential(text) => Err(credential_refusal()),
        Value::Array(items) => {
            stack.extend(items.iter().map(|item| (item, depth + 1)));
            Ok(())
        }
        Value::Object(map) => push_object(map, depth, stack),
        _ => Ok(()),
    }
}

fn push_object<'a>(
    map: &'a Map<String, Value>,
    depth: usize,
    stack: &mut Vec<(&'a Value, usize)>,
) -> Result<(), IntakeError> {
    for (key, val) in map {
        if contains_raw_credential(key) {
            return Err(credential_refusal());
        }
        stack.push((val, depth + 1));
    }
    Ok(())
}

fn credential_refusal() -> IntakeError {
    IntakeError::refusal(
        IntegrationRefusalCode::IntegrationCredentialInMcpArg,
        "raw credentials are forbidden in MCP or API arguments",
    )
}
