import {action, field, required} from "./owner-dialog.js";
import {selectNextStep} from "./next-step.js";
import {workForms} from "./owner-work.js";
import {exactRevision, offered, ticketStep, ticketTarget} from "./work-context.js";
import {evidenceStep} from "./work-evidence.js";
import {historyStep, waiveStep} from "./review-history.js";
import {reviewSteps} from "./review-actions.js";
import {continuationStep, instructionView, routingStep} from "./agents-instructions.js";
import {connectionStep} from "./agents-connections.js";

function acknowledge(context) {
  const {handler, task} = context;
  const args = ticketTarget(task);
  if (!task.pending_policy_revision) throw new Error("No workflow change is waiting for acknowledgment.");
  if (task.active_attempt_id) {
    const {attempt_id} = offered(context);
    Object.assign(args, {attempt_id, expected_attempt_revision: exactRevision(handler.revision),
      policy_revision: exactRevision(task.pending_policy_revision)});
  }
  return action("Acknowledge workflow", "policy_acknowledge", [required("reason", "Reason", "area")],
    input => ({...args, ...input}), {hint: "Accept workflow revision " + task.pending_policy_revision + " for this work."});
}

function healthStep(row) {
  return ticketStep(row, "Respond to health check", "work_health_respond", async ({task}, work) => {
    const target = ticketTarget(task);
    const health = await work.readFresh("work_health_get", {project_id: task.project_id, task_id: task.id});
    if (!health.request_id || health.revision !== target.expected_revision || health.reconciliation_needed) {
      throw new Error("No current health check is waiting for a response.");
    }
    const recipient = health.current_target?.session_id;
    if (!recipient) throw new Error("No current handler can respond to this check.");
    return action("Prepare health reply", "work_health_respond", [field("progress", "Progress", "area"), field("known_wait", "Waiting for")],
      input => {
        if (!input.progress && !input.known_wait) throw new Error("Describe progress or the current wait.");
        return {...target, request_id: health.request_id, ...input};
      }, {local: true, present: instructionView,
        hint: "Only the assigned agent can respond. Check " + health.state.replaceAll("_", " ") + " · " + recipient,
        run: (_, args) => ({instruction: "For the current handler " + recipient +
          ". Read work_health_get and verify the request, progress and wait. Only if still accurate, use work_health_respond with " +
          JSON.stringify({project_id: task.project_id, ...args})})});
  });
}

function recoverClaim(row) {
  return ticketStep(row, "Recover my claim", "work_claim_recover", context => {
    const {handler, task} = context;
    if (handler?.state !== "active" || handler.session_id || handler.parent_attempt_id) throw new Error("No active owner claim.");
    return action("Recover my claim", "work_claim_recover", [required("original_command_id", "Original claim command")],
      input => ({...ticketTarget(task), ...input, attempt_id: handler.id, expected_attempt_revision: exactRevision(handler.revision)}),
      {hint: "Use the original device and session. Recovery replaces the previous claim credential."});
  });
}

function recoveryStep(row, spec) {
  return ticketStep(row, "Check stopped handler", "work_recover", ({handler, task}) => {
    if (!handler || handler.id !== task.active_attempt_id || handler.state !== "active") throw new Error("No active handler to recover.");
    return {...spec, label: "Confirm stopped handler", fields: spec.fields.filter(f => f.name !== "attempt_id"),
      hint: "Check the native process and host registry for " + handler.id + ". Silence alone cannot release work.",
      build: input => spec.build({...input, attempt_id: handler.id, expected_attempt_revision: exactRevision(handler.revision)})};
  });
}

export function workActions(data, args) {
  const row = data.summary, original = workForms(row);
  // The work menu omits the revision. The next-step button carries the displayed one.
  if (args.form === "start" && args.revision != null) {
    if (exactRevision(args.revision) !== exactRevision(row.revision) ||
        selectNextStep(data.step)?.kind !== "owner_can_start" || row.trashed || row.archived || row.active_attempt_id) {
      throw new Error("Refresh the ticket to check who can start.");
    }
    const claim = original.find(item => item.method === "work_claim");
    return [{...claim, fields: [], build: () => claim.build({phase: "implementation"})}];
  }
  const recovery = original.find(item => item.method === "work_recover");
  const actions = {acknowledge: ticketStep(row, "Acknowledge workflow change", "policy_acknowledge", acknowledge),
    submit: evidenceStep(row, false), decision: evidenceStep(row, true), check_stopped: recoveryStep(row, recovery),
    health: healthStep(row), continue: continuationStep(row), readiness: connectionStep(row.id, false), access: connectionStep(row.id, true)};
  const [requirements, prepare, retry, verdict] = reviewSteps(row, args.request_id);
  const history = historyStep(row, args.request_id);
  const direct = {...actions, requirements, prepare, retry, verdict,
    manual: actions.continue, codex: continuationStep(row, "codex"), inspect: history,
    waive: waiveStep(row, args.finding_id), recover_claim: recoverClaim(row),
    checkpoint: original.find(s => s.method === "work_checkpoint"), release: original.find(s => s.method === "work_release"),
    complete: original.find(s => s.method === "task_complete")};
  if (Object.hasOwn(direct, args.form)) return [direct[args.form]];
  return [...original, ...Object.values(actions), requirements, prepare, retry, verdict, history, direct.recover_claim, routingStep()];
}
