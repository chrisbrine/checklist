//! Optimistic-concurrency revision checks and actionable error details.

use crate::Fault;
use serde_json::{Value, json};

pub fn revision_required(field: &str, next_step: &str) -> Fault {
    Fault::Rule(
        "REVISION_REQUIRED",
        json!({"field": field, "next_step": next_step}),
    )
}

const READ_REVISION: &str =
    "Read the current record (for example task_get) and pass its revision as expected_revision.";

/// Revision guards whose absence is `REVISION_REQUIRED`, with the next step.
const REVISION_GUARDS: &[(&str, &str)] = &[
    ("expected_revision", READ_REVISION),
    (
        "expected_task_revisions",
        "Read each task's current revision and pass expected_task_revisions.",
    ),
    (
        "expected_member_revisions",
        "Read the Triage members and pass their current revisions as expected_member_revisions.",
    ),
];

/// The `REVISION_REQUIRED` refusal for a missing revision guard named in
/// [`REVISION_GUARDS`]; any other missing field is `INVALID_INPUT`.
pub fn guard_required(field: &str) -> Fault {
    match REVISION_GUARDS.iter().find(|(guard, _)| *guard == field) {
        Some((guard, next_step)) => revision_required(guard, next_step),
        None => Fault::Rule("INVALID_INPUT", json!({"field": field})),
    }
}

pub fn revision(args: &Value, current: i64) -> Result<(), Fault> {
    match args.get("expected_revision").and_then(Value::as_i64) {
        Some(expected) if expected > 0 && expected == current => Ok(()),
        Some(_) => Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision": current}),
        )),
        None => Err(revision_required("expected_revision", READ_REVISION)),
    }
}

/// Refuse a call that omits one of `fields` before any record is loaded, with
/// the refusal from [`guard_required`].
pub fn require_arguments(args: &Value, fields: &[&str]) -> Result<(), Fault> {
    match checklist_domain::catalog_rules::missing_argument(args, fields) {
        Some(field) => Err(guard_required(field)),
        None => Ok(()),
    }
}
