use super::{readiness, triage};

const ROW_FAILURES: &[(&str, &str, &str)] = &[
    ("SOURCE_EXECUTION_ACTIVE", "This ticket has an active or unverified source execution.",
     "Verify the source execution stopped and recover it before retrying this bulk operation."),
    ("REVISION_CONFLICT", "This record changed. Review the current version before saving.",
     "Read the ticket with task_get to inspect the new revision, then retry with the current expected_revision."),
    ("REVISION_REQUIRED", "Read the current record before editing it.",
     "Read the ticket with task_get and pass its current revision as expected_revision."),
    ("NOT_FOUND", "This record is not available in this project.",
     "Remove this ticket from tasks or verify its ID or key in this project."),
    ("INVALID_TRANSITION", "This ticket cannot move to the requested status or state.",
     "Check the ticket's status, archive, and trash state, or exclude it from tasks."),
    ("TASK_SUPERSEDED", "This ticket is superseded by a duplicate target and cannot be queued directly.",
     "Reopen the superseded ticket explicitly or exclude it from tasks."),
    ("POLICY_DENIED", "Project policy denies this change for the current caller.",
     "Run this change as the owner or update project policy before retrying."),
    ("HUMAN_CHANNEL_REQUIRED", "This action requires the verified owner channel.",
     "Have the owner apply this action from the Checklist app."),
    ("UNDO_CONFLICT", "The changed field was edited again. Undo preserves that newer value.",
     "Review the ticket's newer state and exclude it from tasks to undo the remaining rows."),
    ("UNDO_UNAVAILABLE",
     "Undo is unavailable because this ticket advanced after the original bulk change or was not in that receipt.",
     "Inspect the ticket's current state and apply an explicit follow-up edit instead of undo."),
];

const TRIAGE_NEXT_STEPS: &[(&str, &str)] = &[
    ("MEMBERSHIP_CONFLICT",
     "Run task_bulk_edit with preview=true and pass each row's fresh current_membership as expected_membership."),
    ("UNDO_TRIAGE_ARCHIVED",
     "Unarchive the prior Triage first or exclude this ticket from task_bulk_undo."),
    ("TRIAGE_ORCHESTRATED",
     "Have the Triage orchestrator or the owner apply this membership change."),
    ("TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED",
     "Resume your orchestration with triage_orchestrate action=resume, then preview again."),
    ("TRIAGE_MEMBERSHIP_CONFLICT",
     "Have an orchestrator of either Triage or the owner move this ticket, or exclude it from tasks."),
    ("INVALID_TRANSITION",
     "Choose an active Triage and open, non-trashed tickets, then preview again."),
];

pub(super) fn row_failure(code: &str, kind: &str, undo: bool) -> (&'static str, &'static str) {
    if kind == "triage" && let Some(reason) = triage::failure_reason(code, undo) {
        return (reason, lookup_triage_next_step(code));
    }
    if kind == "readiness" && let Some(pair) = readiness::failure_reason(code, undo) {
        return pair;
    }
    if code == "CLAIM_CONFLICT" { return claim_conflict_failure(undo); }
    if code == "INVALID_INPUT" && kind == "assignee" && !undo {
        return (
            "assignment_reason is required to change an existing planned assignee.",
            "Provide changes.assignment_reason or exclude already-assigned tickets.",
        );
    }
    ROW_FAILURES.iter().find(|(entry, _, _)| *entry == code).map_or(
        ("The ticket could not be changed.",
         "Inspect the ticket with task_get and adjust the selection or parameters before retrying."),
        |(_, reason, next)| (*reason, *next),
    )
}

fn claim_conflict_failure(undo: bool) -> (&'static str, &'static str) {
    if undo {
        ("This ticket has active work or review. Undo cannot apply.",
         "Release or finish the active work or review claim on this ticket, then retry task_bulk_undo.")
    } else {
        ("This ticket has active work or review. Release it first.",
         "Release or finish the active work or review claim on this ticket, or exclude it from tasks and retry.")
    }
}

fn lookup_triage_next_step(code: &str) -> &'static str {
    TRIAGE_NEXT_STEPS.iter().find(|(entry, _)| *entry == code)
        .map_or("Preview again with current Triage memberships before retrying.", |(_, next)| *next)
}
