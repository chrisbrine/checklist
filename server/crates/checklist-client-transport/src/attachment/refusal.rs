use crate::mcp::tool_error_details;
use serde_json::{Value, json};

pub(super) const LEASE_MISMATCH: &str = "ATTACHMENT_LEASE_MISMATCH";

/// A broker refusal. Every lease mismatch names the check that failed, so an
/// agent can tell a malformed lease from a transient server reply.
#[derive(Debug, PartialEq)]
pub(super) struct Refusal {
    pub(super) code: &'static str,
    pub(super) details: Value,
}

impl Refusal {
    /// A lease field that differs from the request or the first lease.
    pub(super) fn mismatch(check: &str, field: &str, expected: Value, got: Value) -> Self {
        Self {
            code: LEASE_MISMATCH,
            details: json!({"check":check,"field":field,"expected":expected,"got":got}),
        }
    }

    /// A required lease part is absent or unusable. Secret values (signed URLs and
    /// grants) are never echoed; only their field names are.
    pub(super) fn malformed(check: &str, field: &str, problem: &str) -> Self {
        Self {
            code: LEASE_MISMATCH,
            details: json!({"check":check,"field":field,"problem":problem}),
        }
    }
}

impl Refusal {
    /// The tool error for this refusal. A mismatch also names the lease command,
    /// so its receipt can be inspected.
    pub(super) fn reply(self, id: Value, lease_command: Value) -> Value {
        let Self { code, mut details } = self;
        if code == LEASE_MISMATCH {
            details["lease_command_id"] = lease_command;
        }
        tool_error_details(id, code, code, details, None)
    }
}

impl From<&'static str> for Refusal {
    fn from(code: &'static str) -> Self {
        Self {
            code,
            details: json!({}),
        }
    }
}

/// The first field where two values differ, with both values.
pub(super) fn first_difference(check: &str, pairs: &[(&str, Value, Value)]) -> Result<(), Refusal> {
    match pairs.iter().find(|(_, expected, got)| expected != got) {
        Some((field, expected, got)) => Err(Refusal::mismatch(
            check,
            field,
            expected.clone(),
            got.clone(),
        )),
        None => Ok(()),
    }
}
