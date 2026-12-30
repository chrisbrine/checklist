/* Reuse the existing field, list, file, group and work triggers. The legacy host keeps its own strip. */
import {verifyTicket} from "./work-context.js";
import {ownerAllowed, ownerQuery} from "./owner-actions.js";
import {bulkForm} from "./owner-bulk.js";
import {openActions} from "./owner-dialog.js";
import {groupForms, newGroup} from "./owner-group-forms.js";
import {capture, manageFile, messageForm, priorityEditor, ticketForms} from "./owner-ticket-forms.js";
import {addFile} from "./owner-uploads.js";
import {workActions} from "./work-actions.js";

const shared = new Set(["ticket_change", "ticket_form", "new_ticket", "group_form", "note",
  "note_correct", "files_add", "file_manage", "bulk_form", "work_form", "review_form", "handoff_form"]);

function forGroup(app, args) {
  if (args.form === "new") return [newGroup(args.group)];
  const group = app.detail.extras.group;
  if (group?.record?.id !== args.group_id) throw new Error("Open the group again.");
  const forms = groupForms(args.group, group.record, group.panels.tickets?.rows);
  return [forms[args.form]];
}

function forTicket(app, kind, args) {
  const data = app.detail.data;
  if (data?.summary?.id !== args.task_id || data.summary.project_id !== args.project_id) throw new Error("Open the ticket again.");
  if (["work_form", "review_form", "handoff_form"].includes(kind)) return workActions(data, args);
  const forms = ticketForms(data);
  const name = args.what ?? args.form;
  if (name === "links") return [forms.links, forms.unlink];
  return [forms[name]];
}

function formsFor(app, kind, args) {
  switch (kind) {
    case "group_form": return forGroup(app, args);
    case "new_ticket": return [capture(app, args.project_id, args.epic_id)];
    case "note":
    case "note_correct": return [messageForm(args)];
    case "files_add": return [addFile(args.task_id, args.revision)];
    case "file_manage": return [manageFile(args.handle, args.row)];
    case "bulk_form": return [bulkForm(app, args)];
    default: return forTicket(app, kind, args);
  }
}

export function bindIntents(app, ticketHost, project) {
  ticketHost.owner = {
    get active() { return ownerAllowed(app, project()); },
    get canRestore() { return ownerAllowed(app); },
    restore: row => app.owner.restore(row),
    priority: row => priorityEditor(app, row),
    async requirements(row) {
      const project_id = row.project_id;
      if (!ownerAllowed(app, project_id)) throw new Error("Read-only");
      const context = await ownerQuery(app, "task_context", {project_id, task_id: row.id, detail_level: "summary"});
      verifyTicket(context, project_id, row);
      return context.task.acceptance;
    },
    can(kind) { return shared.has(kind) && this.active; },
    async ask(kind, args) {
      if (!this.can(kind) || !ownerAllowed(app, args.project_id)) throw new Error("Read-only");
      const forms = formsFor(app, kind, args);
      if (!forms[0]) throw new Error("This action is unavailable.");
      const title = forms.length === 1 ? forms[0].label : "Ticket actions";
      openActions(app, args.project_id, title, forms);
    },
  };
}
