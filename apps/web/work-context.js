import {action} from "./owner-dialog.js";

export function exactRevision(value) {
  const revision = Number(value);
  if (!Number.isSafeInteger(revision) || revision < 1) throw new Error("Refresh to check the revision.");
  return revision;
}

function verify(context, project, row) {
  const {task} = context;
  if (context.project_id !== project || task?.id !== row.id || task.project_id !== project ||
      exactRevision(task.revision) !== exactRevision(row.revision ?? task.revision) || task.archived || task.trashed) {
    throw new Error("The ticket changed. Open it again.");
  }
}

export function collection(context, family) {
  return (context.collections?.[family] ?? []).filter(r => r.project_id === context.project_id && r.task_id === context.task.id);
}

// Owner history is paged by record, across all families. Keep the revision and scope of the first page.
export async function currentTicket(work, project_id, row, until) {
  const params = {project_id, task_id: row.id, detail_level: "full"};
  const context = await work.readOwner("task_context", params);
  verify(context, project_id, row);
  const result = {...context, collections: {...context.collections}};
  const cursors = new Set();
  let cursor = context.next_history_cursor;
  while (cursor && until && !until(result)) {
    if (cursors.has(cursor)) throw new Error("Reload the ticket history.");
    cursors.add(cursor);
    const next = await work.readOwner("task_context", {...params, history_cursor: cursor});
    verify(next, project_id, context.task);
    for (const [key, rows] of Object.entries(next.collections)) {
      result.collections[key] = [...(result.collections[key] ?? []), ...rows];
    }
    cursor = next.next_history_cursor;
  }
  result.handler = collection(result, "attempts").find(a => a.id === result.task.active_attempt_id);
  return result;
}

export function foundAttempt(context) {
  return !context.task.active_attempt_id || collection(context, "attempts").some(a => a.id === context.task.active_attempt_id);
}

export function ticketStep(row, label, method, next) {
  return action(label, method, [], undefined, {
    inspect: true, next: async (work, _, project) => next(await currentTicket(work, project, row, foundAttempt), work),
  });
}

export function offered(context, method) {
  const {handler, task} = context;
  if (!handler || handler.state !== "active" || handler.session_id || handler.parent_attempt_id ||
      handler.id !== task.active_attempt_id || !context.direction_cursor) {
    throw new Error("This action needs an eligible active owner claim on this ticket.");
  }
  const review = method === "review_record";
  if (handler.phase !== (review ? "review" : "implementation")) throw new Error("The active claim has a different phase.");
  // The signed command verifies the caller's vaulted credential and contributor history.
  return {attempt_id: handler.id, review_request_id: handler.review_request_id,
    target_manifest_id: handler.manifest_id, gate: handler.gate};
}

export const ticketTarget = task => ({task_id: task.id, expected_revision: exactRevision(task.revision)});
