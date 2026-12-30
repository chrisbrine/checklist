import {button, el, note} from "./dom.js";
import {action, field, openActions, reason, required} from "./owner-dialog.js";
import {assignee, assigneeFields, statusActions} from "./owner-ticket-forms.js";

const statuses = [...statusActions, ["ready", "Mark Ready"], ["draft", "Return to Draft"]];
const inputs = {
  status: [field("action", "Status or readiness", statuses), reason],
  readiness: [required("to", "Readiness", statuses.slice(-2))],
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

function changeSet(kind, args) {
  if (kind === "status" && ["draft", "ready"].includes(args.action)) return {kind: "readiness", to: args.action};
  return {kind, ...(kind === "assignee" ? assignee(args) : args)};
}

function matchedRows(tasks, result) {
  const rows = new Map(result.rows.map(row => [row.task_id, row]));
  if (rows.size !== tasks.length || result.rows.length !== tasks.length || tasks.some(task => !rows.has(task.task_id))) {
    throw new Error("The ticket selection changed. Refresh before continuing.");
  }
  return tasks.map(task => rows.get(task.task_id));
}

async function applyBulk(work, project, args) {
  const applied = await work.send("task_bulk_edit", project, {...args, preview: false});
  const rows = matchedRows(args.tasks, applied.result);
  const tasks = rows.map(({task_id, after_revision}) => ({task_id, expected_revision: Number(after_revision)}));
  if (!applied.command_id || tasks.some(t => !Number.isSafeInteger(t.expected_revision) || t.expected_revision < 1)) {
    throw new Error("Review the applied revisions before undoing this change.");
  }
  const undo = {original_command_id: applied.command_id, tasks};
  work.app.owner.bulk.set(project, undo);
  return {applied, undo};
}

function summary(rows, tickets) {
  const names = new Map(tickets.map(row => [row.id, row.key ?? row.title]));
  return el("ul", {}, ...rows.map(row => {
    const state = row.eligible ? "Eligible" : row.reason ?? row.code ?? "Refused";
    return el("li", {text: (names.get(row.task_id) ?? row.task_id) + " · " + state});
  }));
}

function showReceipt({app, body, dialog, project}, {undo}, skipped, tickets) {
  const open = button("Undo changes", () => {
    dialog.close();
    const spec = action("Confirm Undo", "task_bulk_undo", [], () => ({...undo, preview: false}), {
      hint: "Undo only the " + undo.tasks.length + " changes in this receipt.",
      present(view) { if (app.owner.bulk.get(project) === undo) app.owner.bulk.delete(project); view.dialog.close(); },
    });
    openActions(app, project, "Undo changes", [spec]);
  });
  body.replaceChildren(note(undo.tasks.length + " changed · " + skipped.length + " skipped", "hint"),
    el("ul", {}, ...undo.tasks.map(t => el("li", {text: t.task_id + " · revision " + t.expected_revision}))),
    summary(skipped, tickets), open);
  open.focus();
}

function confirmation(args, rows, tickets) {
  const skipped = rows.length - args.tasks.length;
  const label = skipped ? "Apply eligible only" : "Apply changes";
  const change = args.changes.to ?? args.changes.action ?? args.changes.kind;
  return action(label, "task_bulk_edit", [], () => args, {
    hint: "Preview · " + change + " · " + args.tasks.length + " eligible · " + skipped + " refused",
    prepare(form) {
      form.querySelector("fieldset").append(summary(rows, tickets));
      if (skipped) form.querySelector("fieldset").append(note("Skip refused tickets and apply only the eligible changes.", "hint"));
    },
    run: (work, input, project) => applyBulk(work, project, input),
    present: (view, receipt) => showReceipt(view, receipt, rows.filter(row => !row.eligible), tickets),
  });
}

async function previewBulk(work, project, args, tickets) {
  const {result} = await work.send("task_bulk_edit", project, {...args, preview: true}, null, "preview");
  const rows = matchedRows(args.tasks, result);
  const tasks = [];
  for (const [index, row] of rows.entries()) {
    if (row.eligible !== true) continue;
    const task = {...args.tasks[index]};
    if (args.changes.kind === "triage") task.expected_membership = row.current_membership;
    tasks.push(task);
  }
  if (!tasks.length) throw new Error("A selected ticket cannot change. " + (rows[0].reason ?? "Check the selection and try again."));
  const eligible = {...args, tasks};
  if (tasks.length !== rows.length || ["status", "readiness"].includes(args.changes.kind)) {
    return {confirm: confirmation(eligible, rows, tickets.filter(t => t.project_id === project))};
  }
  return applyBulk(work, project, eligible);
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
    tasks: checkedTasks(task_ids, tickets, project_id), changes: changeSet(change, args),
  }), {
    local: true,
    run: (work, args, project) => previewBulk(work, project, args, tickets),
    present({dialog}, {confirm}) {
      dialog.close();
      if (confirm) openActions(app, project_id, "Preview changes", [confirm]);
      else app.owner.refresh("task_bulk_edit");
    },
  });
}
