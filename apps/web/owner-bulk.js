import {action, field, reason, required} from "./owner-dialog.js";
import {assignee, assigneeFields, statusActions} from "./owner-ticket-forms.js";

const inputs = {
  status: [field("action", "Status", statusActions), reason],
  tags: [field("add", "Add tags", "list"), field("remove", "Remove tags", "list")],
  assignee: assigneeFields,
  epic: [required("epic_id", "Epic")],
  triage: [required("triage_id", "Triage"), field("action", "Membership", ["add", "remove"])],
  archive: [field("action", "Action", ["archive", "unarchive"])],
};

function checkedTasks(ids, rows, project) {
  const known = new Map(rows.filter(row => row.project_id === project).map(row => [row.id, row]));
  return ids.map(task_id => {
    const row = known.get(task_id);
    if (!row?.revision) throw new Error("Refresh the list and select these tickets again.");
    return {task_id, expected_revision: Number(row.revision)};
  });
}

async function applyBulk(work, project, args) {
  const {result} = await work.send("task_bulk_edit", project, {...args, preview: true}, null, "preview");
  const rows = new Map(result.rows.map(row => [row.task_id, row]));
  const tasks = args.tasks.map(task => {
    const row = rows.get(task.task_id);
    if (!row?.eligible) throw new Error("A selected ticket cannot change. Check the selection and try again.");
    return {...task, expected_membership: args.changes.kind === "triage" ? row.current_membership : undefined};
  });
  const applied = await work.send("task_bulk_edit", project, {...args, tasks, preview: false});
  work.app.owner.bulk.set(project, {original_command_id: applied.command_id,
    tasks: applied.result.rows.map(({task_id, after_revision}) => ({task_id, expected_revision: Number(after_revision)}))});
  return applied;
}

export function bulkForm(app, {task_ids, project_id, change}) {
  const last = app.owner.bulk.get(project_id);
  if (change === "undo" || change === "recover") {
    return action(change === "undo" ? "Undo changes" : "Recover bulk edit", "task_bulk_undo", [
      required("original_command_id", "Original command", "text", last?.original_command_id),
      required("tasks", "Tickets and revisions after the change", "json", last?.tasks)],
    args => ({...args, preview: change === "recover"}), {show: change === "recover" ? receipt => receipt.result : undefined});
  }
  const tickets = app.main.orderedTickets;
  return action("Change " + change + " on " + task_ids.length + " tickets", "task_bulk_edit", inputs[change], args => ({
    tasks: checkedTasks(task_ids, tickets, project_id), changes: {kind: change, ...(change === "assignee" ? assignee(args) : args)},
  }), {run: (work, args, project) => applyBulk(work, project, args)});
}
