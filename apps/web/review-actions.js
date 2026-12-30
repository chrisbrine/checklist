import {action, field, required} from "./owner-dialog.js";
import {exactRevision, ticketStep, ticketTarget} from "./work-context.js";
import {providerLabel} from "./conversations-view.js";
import {choices, instructionView} from "./agents-instructions.js";
import {verdict} from "./review-verdict.js";

const types = ["test", "installed", "native", "owner"];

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

function targets(context, states) {
  const rows = context.open_review_requests.filter(r => states.includes(r.state) && r.gate !== "human_approval");
  if (!rows.length) throw new Error("There is no eligible independent review for this submission.");
  return rows;
}

const requestField = rows => required("request", "Review", rows.map(r => [r.id, r.gate + " · " + r.manifest_id]));

function validRef(row) {
  return row && typeof row.artifact_id === "string" && row.artifact_id.trim() &&
    new TextEncoder().encode(row.artifact_id).length <= 512 && typeof row.sha256 === "string" && /^[0-9a-f]{64}$/.test(row.sha256);
}

function retry(context) {
  const rows = targets(context, ["blocked", "evidence_requested"]);
  const selected = id => rows.find(row => row.id === id);
  const fields = [requestField(rows), required("reason", "What changed?", "area")];
  if (rows.some(row => row.state === "evidence_requested")) {
    fields.push(field("supplemental_evidence_refs", "Additional evidence (array of artifact_id and sha256 objects)", "json"));
  }
  return action("Retry review", "review_request", fields, ({request, reason, supplemental_evidence_refs: refs}) => {
    const row = selected(request);
    if (!row) throw new Error("Choose a current review request.");
    const args = {...ticketTarget(context.task), gate: row.gate, target_manifest_id: row.manifest_id,
      supersedes_request_id: row.id, reason};
    if (row.state === "evidence_requested" && refs !== undefined) {
      if (!Array.isArray(refs) || !refs.length || refs.length > 50 || !refs.every(validRef)) {
        throw new Error("Include 1 to 50 evidence objects, each with an artifact ID and SHA-256 digest.");
      }
      args.supplemental_evidence_refs = refs;
    }
    return args;
  }, {prepare(form) {
    const {request, supplemental_evidence_refs: refs} = form.elements;
    if (!refs) return;
    const update = () => {
      refs.closest("label").hidden = selected(request.value)?.state !== "evidence_requested";
      refs.value = "";
    };
    request.addEventListener("change", update);
    update();
  }});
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
          reply.task?.id !== args.task_id || reply.task?.project_id !== args.project_id || !reply.instruction) {
        throw new Error("The review target changed.");
      }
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
    ticketStep(row, "Prepare independent verdict", "review_record", verdict),
  ];
}
