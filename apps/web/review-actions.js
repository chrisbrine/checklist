import {action, field, required} from "./owner-dialog.js";
import {exactRevision, offered, ticketStep, ticketTarget} from "./work-context.js";
import {providerLabel} from "./conversations-view.js";
import {choices, instructionView} from "./agents-instructions.js";

const types = ["test", "installed", "native", "owner"];
const blank = ["", "Choose…"];

async function requirements({task}, work) {
  const {policy} = await work.readFresh("policy_get", {project_id: task.project_id});
  const rows = task.acceptance.map(item => typeof item === "string" ? {text: item} : item);
  if (!rows.length) throw new Error("Add acceptance criteria before choosing required proof.");
  const fields = rows.flatMap((item, i) => types.map(type =>
    field(i + "_" + type, item.text + " · " + type, "checkbox", item.required_proof?.includes(type))));
  const rules = policy.review_requirements;
  const rule = rules?.kind_overrides?.find(item => item.kind === task.kind)?.requirement ?? rules?.default;
  const hint = ["Changing proof on this ticket invalidates its current submission.", ...(rule?.checks ?? []).map(check => check.text), rule?.reject_bar].filter(Boolean).join(" ");
  return action("Save review requirements", "task_edit", fields, choices => {
    const acceptance = rows.map((row, i) => ({...row, required_proof: types.filter(type => choices[i + "_" + type])}));
    return {...ticketTarget(task), patch: {acceptance}};
  }, {hint});
}

function verdict(context) {
  const {attempt_id, review_request_id, target_manifest_id, gate} = offered(context, "review_record");
  if (!review_request_id || !target_manifest_id || !gate || context.handler.phase !== "review") {
    throw new Error("An independent reviewer claim is required.");
  }
  const fields = [required("verdict", "Verdict", [blank, "pass", "reject", "blocked", "evidence_missing", "not_run"]),
    required("reason", "Rationale", "area"), required("final_report", "Review report", "area"),
    field("blocked_on", "Blocked on", ["", "implementation", "reviewer"]),
    field("hold_reason", "Reason for hold"), field("checks", "Checks performed", "json"),
    field("findings", "Findings and evidence", "json"), field("finding_resolutions", "Finding resolutions", "json"),
    field("review_assessment", "Assessment against the review contract", "json"),
    field("inspected_images", "Inspected image references", "json"), field("supersedes_verdict_id", "Previous verdict")];
  return action("Record verdict", "review_record", fields, input => ({
    attempt_id, review_request_id, target_manifest_id, gate, expected_revision: exactRevision(context.task.revision),
    direction_cursor: context.direction_cursor, ...input,
  }), {hint: "Reviewing " + gate + " · " + target_manifest_id + ". Recording a verdict ends your review claim."});
}

function targets(context, states) {
  const rows = context.open_review_requests.filter(r => states.includes(r.state) && r.gate !== "human_approval");
  if (!rows.length) throw new Error("There is no eligible independent review for this submission.");
  return rows;
}

const requestField = rows => required("request", "Review", rows.map(r => [r.id, r.gate + " · " + r.manifest_id]));

function retry(context) {
  const rows = targets(context, ["blocked", "evidence_requested"]);
  return action("Retry review", "review_request", [requestField(rows), required("reason", "What changed?", "area"),
    field("supplemental_evidence_refs", "Additional evidence", "list")], ({request, ...args}) => {
    const row = rows.find(r => r.id === request);
    return {...ticketTarget(context.task), gate: row.gate, target_manifest_id: row.manifest_id,
      supersedes_request_id: row.id, ...args};
  });
}

export async function prepareReview(context, work) {
  const rows = targets(context, ["queued"]);
  const providers = await choices(context, "reviewer", work);
  if (!providers.length) throw new Error("No reviewer is available under this project's policy.");
  return action("Prepare instruction", "review_prepare", [requestField(rows),
    required("provider", "Independent reviewer", providers.map(p => [p, providerLabel(p)]))], undefined, {
    local: true, present: instructionView,
    async run(work, {request, provider}) {
      const row = rows.find(r => r.id === request);
      if (!row || !providers.includes(provider)) throw new Error("Choose an eligible reviewer.");
      const args = {project_id: context.project_id, task_id: context.task.id, review_request_id: row.id,
        target_manifest_id: row.manifest_id, gate: row.gate, expected_revision: exactRevision(row.revision), provider};
      const reply = await work.readFresh("review_prepare", args);
      if (reply.provider !== provider || reply.review_request?.id !== request || reply.review_request.manifest_id !== row.manifest_id ||
          reply.task?.id !== args.task_id || !reply.instruction) throw new Error("The review target changed.");
      return {instruction: reply.instruction, provider};
    },
  });
}

export function reviewSteps(row, request) {
  const scoped = context => request ? {...context, open_review_requests: context.open_review_requests.filter(r => r.id === request)} : context;
  return [
    ticketStep(row, "Edit review requirements", "task_edit", requirements),
    ticketStep(row, "Prepare independent review", "review_prepare", (context, work) => prepareReview(scoped(context), work)),
    ticketStep(row, "Retry independent review", "review_request", context => retry(scoped(context))),
    ticketStep(row, "Record independent verdict", "review_record", verdict),
  ];
}
