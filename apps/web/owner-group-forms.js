import {action, field, reason, required} from "./owner-dialog.js";
import {messageForm, moveEpic} from "./owner-ticket-forms.js";

function content(group, record) {
  const property = group === "epic" ? "description" : "purpose";
  return [required("name", "Name", "text", record?.name ?? record?.title), field(property, "Purpose", "area", record?.[property] ?? record?.brief)];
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
    forms.move_in = moveEpic(null, null, record);
    forms.move_out = moveEpic(null, record);
    forms.delete = action("Delete unused Epic", "epic_delete", [], () => bind({}));
    return forms;
  }
  const revisions = Object.fromEntries(members.map(row => [row.id, Number(row.revision)]));
  forms.status = action("Transition Triage", "triage_transition", [required("target_status_id", "New status"),
    required("expected_member_revisions", "Current ticket revisions", "json", revisions), reason], bind);
  forms.orchestrate = action("Orchestrate", "triage_orchestrate", [field("action", "Action",
    ["start", "checkpoint", "resume", "takeover", "finish"]), field("progress", "Progress", "area"), reason], bind);
  forms.finish = action("Finish orchestration", "triage_orchestrate", [required("reason", "Reason", "area")],
    args => bind({action: "finish", ...args}));
  forms.note = messageForm({triage_id: id});
  return forms;
}
