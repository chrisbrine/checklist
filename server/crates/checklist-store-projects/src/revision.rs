//! Optimistic-concurrency revision checks and actionable error details.

use crate::Fault;
use serde_json::{Value, json};

pub fn revision_required(field: &str, next_step: &str) -> Fault {
    Fault::Rule(
        "REVISION_REQUIRED",
        json!({"field": field, "next_step": next_step}),
    )
}

pub fn revision(args: &Value, current: i64) -> Result<(), Fault> {
    match args.get("expected_revision").and_then(Value::as_i64) {
        Some(expected) if expected > 0 && expected == current => Ok(()),
        Some(_) => Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision": current}),
        )),
        None => Err(revision_required(
            "expected_revision",
            "Read the current record (for example task_get) and pass its revision as expected_revision.",
        )),
    }
}
