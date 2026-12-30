import {revisionDraft} from "./ticket-drafts.js";
import {note} from "./dom.js";
import {action, field, reason, required} from "./owner-dialog.js";
import {messageForm, moveEpic} from "./owner-ticket-forms.js";
import {transitionForm} from "./owner-triage.js";

function content(group, record) {
  const property = group === "epic" ? "description" : "purpose";
  return [required("name", "Name", "text", record?.name ?? record?.title), field(property, group === "epic" ? "Brief" : "Purpose", "area", record?.[property] ?? record?.brief ?? record?.summary)];
}

export function newGroup(group) {
  return action(group === "epic" ? "New Epic" : "New Triage", group + "_create", content(group));
}

export function groupForms(group, record, members = []) {
  const {id, archived} = record;
  const expected_revision = Number(record.revision);
  const bind = fields => ({[group + "_id"]: id, expected_revision, ...fields});
  const name = group === "epic" ? "Epic" : "Triage";
  const forms = {
    edit: action("Edit " + name, group + "_edit", content(group, record), bind),
    archive: action((archived ? "Restore " : "Archive ") + name, group + "_edit", [], () => bind({archived: !archived})),
    members: action("Change membership", "group_membership", [required("task_id", "Ticket key or ID"),
      required("expected_task_revision", "Ticket revision", "number"), field("action", "Action", ["add", "remove"])],
    args => bind(args)),
  };
  if (group === "epic") {
    forms.edit = revisionDraft({...forms.edit, build: args => bind({description: "", ...args})}, record, "epic-edit");
    forms.move_in = moveEpic(null, null, record);
    forms.move_out = moveEpic(null, record);
    forms.delete = action("Delete unused Epic", "epic_delete", [], () => bind({}));
    return forms;
  }
  forms.status = transitionForm(record, members);
  const visibility = orchestration(record);
  forms.orchestrate = action("Orchestrate", "triage_orchestrate", [field("action", "Action",
    ["start", "checkpoint", "resume", "takeover", "finish"]), field("progress", "Progress", "area"), reason], bind, visibility);
  forms.finish = action("Finish orchestration", "triage_orchestrate", [required("reason", "Reason", "area")],
    args => bind({action: "finish", ...args}), visibility);
  forms.note = messageForm({triage_id: id});
  return forms;
}

// Owner proofs can finish a current orchestration. Other transitions are
// displayed for coordination and require an actual enrolled agent session.
function orchestration(record) {
  const state = record.orchestration?.connection === "recovery_required" ? "recovery_required" : record.orchestration?.state || (record.orchestrator?.current ? "active" : "plan");
  const offered = {
    plan: ["start"], unorchestrated: ["start"], finished: ["start"],
    active: ["checkpoint", "takeover", "finish"], recovery_required: ["resume", "takeover", "finish"],
  };
  const actions = record.archived ? [] : offered[state] ?? [];
  const canFinish = actions.includes("finish");
  return {
    prepare(form) {
      const {action, reason, progress} = form.elements;
      if (action) {
        for (const option of [...action.options]) {
          if (!actions.includes(option.value)) option.remove();
          else if (option.value !== "finish") {
            option.disabled = true;
            option.textContent += " (agent session required)";
          }
        }
        action.value = canFinish ? "finish" : "";
        progress.closest("label").hidden = true;
      }
      reason.required = canFinish;
      reason.closest("label").hidden = !canFinish;
      const worker = actions.filter(item => item !== "finish");
      form.prepend(note("Orchestration · " + state.replaceAll("_", " ") + " · revision " + record.revision, "hint"));
      if (worker.length) form.prepend(note("An agent session is required for " + worker.join(", ") + ".", "hint"));
      form.querySelector('[type="submit"]').hidden = !canFinish;
    },
    run(work, args, project) {
      if (!canFinish || args.action !== "finish" || !args.reason) throw new Error("Check the current orchestration and reason.");
      return work.send("triage_orchestrate", project, args);
    },
  };
}
