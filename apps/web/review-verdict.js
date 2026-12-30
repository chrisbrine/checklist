import {action, field, required} from "./owner-dialog.js";
import {currentTicket, exactRevision, foundAttempt} from "./work-context.js";
import {instructionView} from "./agents-instructions.js";

const outcomes = ["pass", "reject", "blocked", "evidence_missing", "not_run"];
const bytes = new TextEncoder();
const object = row => row !== null && typeof row === "object" && !Array.isArray(row);
const text = (value, max) => typeof value === "string" && value.trim() && bytes.encode(value).length <= max;

function target({handler, task, project_id, open_review_requests}) {
  if (!handler?.session_id || handler.parent_attempt_id || handler.phase !== "review" ||
      handler.state !== "active" || handler.id !== task.active_attempt_id) return null;
  const gate = open_review_requests.find(row => row.id === handler.review_request_id);
  if (!gate || gate.state !== "active" || gate.gate !== "review" || handler.gate !== gate.gate ||
      !gate.manifest_id || handler.manifest_id !== gate.manifest_id) return null;
  return {project_id, attempt_id: handler.id, review_request_id: gate.id, target_manifest_id: gate.manifest_id,
    gate: gate.gate, expected_revision: exactRevision(task.revision)};
}

function objects(input, name, limit) {
  const rows = input[name];
  if (rows === undefined) return [];
  if (!Array.isArray(rows) || rows.length > limit || !rows.every(object)) throw new Error("Check the objects in " + name + ".");
  return rows;
}

function checkFindings(input) {
  const findings = objects(input, "findings", 100), resolutions = objects(input, "finding_resolutions", 100);
  if (["evidence_missing", "not_run"].includes(input.verdict) && (findings.length || resolutions.length)) {
    throw new Error("Remove findings and resolutions for this verdict.");
  }
  if (input.verdict === "pass" && findings.some(row => row.severity !== "advice")) {
    throw new Error("A passing review can only include advice.");
  }
  if (findings.some(row => !text(row.client_ref, 512) || typeof row.description !== "string" || !row.description.trim() ||
      !["blocking", "advice"].includes(row.severity ?? "blocking") || !Array.isArray(row.evidence_refs))) {
    throw new Error("Check each finding, severity and its evidence.");
  }
  if (resolutions.some(row => !text(row.finding_id, 512) || !text(row.reason, 8000) || !["resolved", "rejected"].includes(row.disposition) ||
      !Array.isArray(row.evidence_refs))) throw new Error("Check each finding resolution and its evidence.");
}

function checkAssessment({review_assessment: assessment, verdict}, manifest) {
  if (assessment === undefined && verdict !== "pass") return;
  const lists = ["acceptance", "project_requirements", "additional_requirements", "instruction_coverage", "evidence_refs"];
  if (!object(assessment) || assessment.target_manifest_id !== manifest || Object.keys(assessment).length !== 8 ||
      !/^[0-9a-f]{64}$/.test(assessment.contract_sha256) || !lists.every(key => Array.isArray(assessment[key])) ||
      typeof assessment.all_applicable_project_requirements_assessed !== "boolean") {
    throw new Error("Include a complete assessment for this submission from the review contract.");
  }
}

function checkHold(input) {
  if (input.verdict !== "pass") {
    delete input.release_set;
    delete input.hold_reason;
  } else if ((input.release_set || input.hold_reason) && (!text(input.release_set, 120) || !text(input.hold_reason, 4000))) {
    throw new Error("A release hold needs both the set and its reason.");
  }
}

function validate(input, manifest) {
  if (!outcomes.includes(input.verdict) || !text(input.reason, 8000)) throw new Error("Check the verdict and rationale.");
  if (!text(input.final_report, 64000)) throw new Error("Include a review report of up to 64,000 bytes.");
  if (input.verdict !== "not_run") delete input.check;
  else if (!text(input.check, 200)) throw new Error("Name the check that did not run in at most 200 UTF-8 bytes.");
  if (input.verdict !== "blocked") delete input.blocked_on;
  checkFindings(input);
  objects(input, "checks", 100);
  checkAssessment(input, manifest);
  checkHold(input);
  if (objects(input, "inspected_images", 1000).some(row => row.target_manifest_id !== manifest ||
      !text(row.artifact_id, 512) || !/^[0-9a-f]{64}$/.test(row.sha256))) {
    throw new Error("Check the submission for each inspected image.");
  }
  return input;
}

function conditionalFields(form) {
  const {verdict, check, blocked_on, release_set, hold_reason} = form.elements;
  const update = () => {
    check.closest("label").hidden = verdict.value !== "not_run";
    blocked_on.closest("label").hidden = verdict.value !== "blocked";
    for (const field of [release_set, hold_reason]) field.closest("label").hidden = verdict.value !== "pass";
    check.setAttribute("aria-required", String(verdict.value === "not_run"));
  };
  verdict.addEventListener("change", update);
  update();
}

function fields() {
  return [required("verdict", "Verdict", [["", "Choose…"], ...outcomes]),
    field("check", "Check that did not run (required, up to 200 UTF-8 bytes)"),
    required("reason", "Rationale", "area"), required("final_report", "Review report", "area"),
    field("blocked_on", "Blocked on", ["", "implementation", "reviewer"]),
    field("release_set", "Release set (when project holds are enabled)"),
    field("hold_reason", "Reason for hold"), field("checks", "Checks performed", "json"),
    field("findings", "Findings and evidence", "json"), field("finding_resolutions", "Finding resolutions", "json"),
    field("review_assessment", "Assessment against the review contract (required to pass)", "json"),
    field("inspected_images", "Inspected image references", "json"), field("supersedes_verdict_id", "Previous verdict")];
}

export function verdict(context) {
  const bound = target(context);
  if (!bound) throw new Error("No active independent reviewer. An eligible non-contributor must read task_context, claim the queued review with work_claim, then use review_context and review_record in that same session.");
  const session = context.handler.session_id;
  const hint = "Only the independent non-contributor in reviewer session " + session +
    " can record this verdict using its own claim token. This prepares a draft for submission " + bound.target_manifest_id + ".";
  return action("Prepare reviewer instruction", "review_record", fields(), input => validate(input, bound.target_manifest_id), {
    local: true, hint, prepare: conditionalFields, present: instructionView,
    async run(work, input) {
      const fresh = await currentTicket(work, context.project_id, context.task, foundAttempt);
      if (fresh.handler?.session_id !== session || JSON.stringify(target(fresh)) !== JSON.stringify(bound)) {
        throw new Error("The review claim changed. Reopen this ticket.");
      }
      return {instruction: hint + "\nRead task_context for ticket " + context.task.id +
        " and review_context. Verify the claim and reach your own conclusion. If accurate, use review_record with your own claim token and current direction cursor. Recording ends the claim.\n" +
        JSON.stringify({...bound, ...input}, null, 2)};
    },
  });
}
