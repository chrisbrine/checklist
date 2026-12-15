//! The row projection of an agent list read (CL-639). `task_list`, `triage_list` and
//! `project_list` take `detail_level`: `compact` returns the short named projection and
//! `full` the complete rows. The store default is `full`, so owner and HTTP query reads keep
//! their rows; the MCP call path asks for `compact` when an agent omits the argument.

use crate::Fault;
use serde_json::{Value, json};

/// The value a compact list reply reports beside its rows.
pub const COMPACT: &str = "compact";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    Compact,
    Full,
}

impl Detail {
    /// Read `detail_level`; an absent or null value is `full`.
    pub fn parse(value: Option<&Value>) -> Result<Self, Fault> {
        match value {
            None | Some(Value::Null) => Ok(Self::Full),
            Some(value) if value == COMPACT => Ok(Self::Compact),
            Some(value) if value == "full" => Ok(Self::Full),
            Some(_) => Err(Fault::Rule(
                "INVALID_INPUT",
                json!({"field":"detail_level","expected":"compact or full"}),
            )),
        }
    }

    /// The compact projection applies unless named `fields` replace it.
    pub fn compact(self, named_fields: bool) -> bool {
        self == Self::Compact && !named_fields
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused_field(value: &Value) -> Option<Value> {
        match Detail::parse(Some(value)) {
            Err(Fault::Rule("INVALID_INPUT", details)) => Some(details["field"].clone()),
            _ => None,
        }
    }

    #[test]
    fn detail_level_is_compact_or_full_and_named_fields_replace_it() {
        assert_eq!(Detail::parse(None).unwrap(), Detail::Full);
        assert_eq!(Detail::parse(Some(&Value::Null)).unwrap(), Detail::Full);
        assert_eq!(Detail::parse(Some(&json!("full"))).unwrap(), Detail::Full);
        assert_eq!(
            Detail::parse(Some(&json!("compact"))).unwrap(),
            Detail::Compact
        );
        for bad in [json!("summary"), json!(""), json!(true), json!(["compact"])] {
            assert_eq!(refused_field(&bad), Some(json!("detail_level")), "{bad}");
        }
        assert!(Detail::Compact.compact(false));
        assert!(!Detail::Compact.compact(true));
        assert!(!Detail::Full.compact(false));
    }
}
