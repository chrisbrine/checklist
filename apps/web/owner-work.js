import {action, field, reason, required, revision} from "./owner-dialog.js";

export function workForms(row) {
  const task_id = row.id, expected_revision = Number(row.revision);
  const ticket = args => ({task_id, expected_revision, ...args});
  const attempt = required("attempt_id", "Attempt", "text", row.active_attempt_id ?? row.attempt_id);
  const finding = [required("finding_id", "Finding"), revision(), required("reason", "Reason", "area")];
  return [
    action("Claim work", "work_claim", [field("phase", "Phase", ["implementation", "review"]),
      field("review_request_id", "Review request"), field("target_manifest_id", "Review package"), field("gate", "Gate")], ticket, {show: receipt => "Claim recorded. Attempt " + receipt.result.id}),
    action("Save checkpoint", "work_checkpoint", [attempt, required("progress", "Progress", "area"), field("next_step", "Next step")]),
    action("Release work", "work_release", [attempt, reason, field("continuation", "Return to", ["queue", "blocked", "changes_requested", "review"])]),
    action("Submit work", "work_submit", [attempt, required("acceptance_revision", "Acceptance revision", "number", row.acceptance_revision), required("final_report", "Report", "area"),
      required("evidence_manifest", "Evidence manifest", "json"), required("acceptance_evidence", "Proof for each acceptance item", "json")],
    ticket),
    action("Recover stopped work", "work_recover", [attempt, required("reason", "Why this work stopped", "area"),
      required("observation_refs", "Stop observations", "json"), required("file_state_refs", "File checks", "json"),
      field("source_execution_ids", "Source executions", "list"), field("expected_source_execution_revisions", "Execution revisions", "json")],
    args => ticket({action: "confirm_stopped_revoke", ...args})),
    action("Take over", "work_takeover", [required("reason", "Reason for taking over", "area")], ticket),
    action("Complete ticket", "task_complete", [required("current_manifest_id", "Current package"),
      field("accepted_verdict_ids", "Passing reviews", "list")], ticket),
    action("Request review", "review_request", [required("target_manifest_id", "Package to review"),
      required("gate", "Review gate"), reason], ticket),
    action("Waive finding", "finding_waive", finding),
    action("Change severity", "finding_severity_set", [...finding, required("severity", "Severity", ["blocker", "major", "minor", "advice"])]),
  ];
}
