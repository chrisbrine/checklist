import {ticketFiles} from "./ticket-attachments.js";
import {el, note} from "./dom.js";
import {action, field} from "./owner-dialog.js";

function impact(plan, names) {
  const {attachment_ids, holds, clean_bytes, retained_bytes, held_bytes} = plan;
  const rows = attachment_ids.map(id => el("li", {text: (names.get(id) ?? id) + " · eligible for cleanup"}));
  for (const hold of holds) {
    rows.push(el("li", {text: (names.get(hold.attachment_id) ?? hold.attachment_id) + " · protected · " + hold.reasons.join(", ")}));
  }
  return el("section", {attrs: {"aria-label": "Archive impact"}},
    el("h3", {text: "Attachments and evidence"}),
    note(clean_bytes + " bytes eligible for cleanup · " + retained_bytes + " retained · " + held_bytes + " protected", "hint"),
    el("ul", {}, ...rows),
    note("Archiving keeps the ticket. Unarchiving cannot restore cleaned files.", "warning"));
}

export async function archivePreview(work, args, project) {
  const {result: plan} = await work.send("attachment_cleanup_preview", project, {task_id: args.task_id});
  validatePlan(plan, project, args);
  const names = new Map();
  if (plan.attachment_ids.length || plan.holds.length) {
    const page = await ticketFiles(work, project, args.task_id).catch(() => null);
    for (const row of page?.rows ?? []) names.set(row.id, row.display_name);
  }
  const fields = plan.clean_bytes ? [field("cleanup", "Also clean eligible attachments", "checkbox")] : [];
  return action("Confirm archive", "task_archive", fields,
    ({cleanup = false}) => ({...args, cleanup, cleanup_preview_id: plan.cleanup_preview_id}),
    {prepare: form => form.prepend(impact(plan, names))});
}

function validatePlan(plan, project, args) {
  const sizes = [plan.clean_bytes, plan.retained_bytes, plan.held_bytes];
  if (plan.project_id !== project || plan.task_id !== args.task_id || Number(plan.task_revision) !== args.expected_revision ||
      !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(plan.cleanup_preview_id) || !sizes.every(size => Number.isSafeInteger(size) && size >= 0) ||
      !Array.isArray(plan.attachment_ids) || !Array.isArray(plan.holds)) {
    throw new Error("The archive preview changed. Refresh the ticket first.");
  }
}
