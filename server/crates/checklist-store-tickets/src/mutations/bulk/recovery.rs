//! Keep a refused bulk Triage addition's recovery details on its row (CL-779).

use serde_json::Value;

const RECOVERY_CODE: &str = "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED";
const RECOVERY_FIELDS: [&str; 4] = [
    "triage_id",
    "orchestrator_session_id",
    "expected_revision",
    "resume_command",
];

/// Copy the ready resume details onto the row, so a preview row and `BULK_CONFLICT`
/// `details.rows` carry the same recovery as a single `group_membership` add.
pub(super) fn copy_details(code: &str, details: &Value, row: &mut Value) {
    if code != RECOVERY_CODE {
        return;
    }
    for field in RECOVERY_FIELDS {
        if let Some(value) = details.get(field) {
            row[field] = value.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_recovery_refusal_copies_its_resume_details() {
        let details = json!({"triage_id": "t-1", "orchestrator_session_id": "s-1",
            "expected_revision": 9, "reason": "text", "resume_command": {"method": "triage_orchestrate"}});
        let mut row = json!({"task_id": "task-1", "code": RECOVERY_CODE});
        copy_details(RECOVERY_CODE, &details, &mut row);
        assert_eq!(
            row,
            json!({"task_id": "task-1", "code": RECOVERY_CODE, "triage_id": "t-1",
                "orchestrator_session_id": "s-1", "expected_revision": 9,
                "resume_command": {"method": "triage_orchestrate"}})
        );
        let mut other = json!({"task_id": "task-2"});
        copy_details("TRIAGE_ORCHESTRATED", &details, &mut other);
        assert_eq!(other, json!({"task_id": "task-2"}));
    }
}
