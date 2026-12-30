import {el, facts, note} from "./dom.js";
import {action, field, required} from "./owner-dialog.js";
import {confirm, detail, follow, inspect, integer, receipt, settingsStep} from "./owner-admin-controls.js";
import {exactRevision} from "./work-context.js";

function archiveSettings() {
  return settingsStep("Archive storage", ({archive_storage: policy, settings_revision}, expected_revision) => {
    const presets = [["clean_large_managed_on_archive", "Clean large managed originals"], ["keep_originals", "Keep originals"]];
    return action("Save archive storage", "archive_storage_settings", [
      required("preset", "On archive", presets, policy.preset),
      integer("large_original_bytes", "Large file threshold in bytes", policy.large_original_bytes),
      integer("retained_budget_bytes", "Retained budget in bytes", policy.retained_budget_bytes, 0),
    ], archive_storage => ({archive_storage, expected_revision, settings_revision: exactRevision(settings_revision)}), {
      hint: "Controls the files selected when archiving a ticket with cleanup. Protected files stay available.",
      present: (view, {result}) => receipt(view, result, "Archive storage saved.", archiveSettings()),
    });
  });
}

function schedule() {
  return settingsStep("Closed ticket cleanup", ({ticket_cleanup: cleanup, policy}, expected_revision) => {
    const rule = policy?.agent_rule_changes;
    if (rule !== "allowed" && rule !== "owner_only") throw new Error("Refresh the project settings.");
    return action("Save cleanup schedule", "project_settings_save", [
      field("done_evidence_enabled", "Delete eligible evidence from closed tickets", "checkbox", cleanup.done_evidence_enabled),
      field("closed_purge_enabled", "Purge eligible closed tickets", "checkbox", cleanup.closed_purge_enabled),
      integer("closed_days", "Days closed before cleanup", cleanup.closed_days, 1, 36500),
    ], ticket_cleanup => ({expected_revision, policy: {agent_rule_changes: rule}, ticket_cleanup}), {
      hint: "Evidence and ticket removal run separately. Check both choices before saving. Purged tickets cannot be restored here.",
      present: (view, {result}) => receipt(view, result, "Cleanup schedule saved.", schedule()),
    });
  });
}

function receipts(params = {}) {
  return inspect("Cleanup receipts", "ticket_cleanup_receipts", (work, _, project_id) =>
    work.readFresh("ticket_cleanup_receipts", {project_id, ...params}), (view, data) => {
    const {body} = view;
    body.replaceChildren(follow(view, receipts(params), "Refresh receipts"), detail("Maintenance", data.maintenance));
    if (params.receipt_id) {
      body.append(detail("Receipt", data.receipt), detail("Results", data[params.section]));
      for (const section of ["items", "objects", "source_build_cache"]) {
        body.append(follow(view, receipts({receipt_id: params.receipt_id, section}), "View " + section.replaceAll("_", " ")));
      }
    } else {
      if (!data.receipts.length) body.append(note("No cleanup runs recorded.", "hint"));
      for (const row of data.receipts) {
        body.append(follow(view, receipts({receipt_id: row.id, section: "items"}), [row.created_at, row.cause, row.id].join(" · ")));
      }
    }
    if (data.has_more && data.next_cursor) body.append(follow(view, receipts({...params, cursor: data.next_cursor}), "Next page"));
  });
}

function undoArchive(task_id) {
  return action("Undo archive", "task_context", [], undefined, {inspect: true, async next(work, _, project_id) {
    const {task, project_id: scope} = await work.readFresh("task_context", {project_id, task_id});
    if (scope !== project_id || task.project_id !== project_id || task.id !== task_id || !task.archived || task.trashed) {
      throw new Error("This ticket is no longer archived here.");
    }
    return confirm("Unarchive ticket", "task_archive", {task_id, action: "unarchive", expected_revision: exactRevision(task.revision)},
      "Return " + (task.key ?? task.title) + " to the ticket list. Removed files cannot be recovered by unarchiving.");
  }});
}

function jobStatus(id, ticket) {
  return inspect("Cleanup job", "cleanup_job_get", async (work, _, project_id) => {
    const row = await work.readFresh("cleanup_job_get", {project_id, cleanup_job_id: id});
    if (row.id !== id || row.task_id !== ticket || row.project_id !== project_id) throw new Error("The cleanup job changed.");
    return row;
  }, (view, row) => {
    const reload = jobStatus(id, ticket);
    view.body.replaceChildren(note(row.state, "notice"), follow(view, reload, "Refresh job"),
      facts([["Last error", row.last_error_code], ["Removed bytes", row.removed_logical_original_bytes],
        ["Next run", row.not_before]]), detail("Result receipt", row));
    const args = {cleanup_job_id: id, expected_revision: exactRevision(row.revision)};
    const present = (next, {result}) => receipt(next, result, "Cleanup updated.", reload);
    if (row.can_cancel_remaining) view.body.append(follow(view, confirm("Cancel remaining cleanup", "cleanup_job_cancel",
      args, "Stop further cleanup. Already removed files stay removed.", {present})));
    if (row.can_retry) view.body.append(follow(view, confirm("Retry cleanup", "cleanup_job_retry",
      args, "Retry after resolving the reported problem.", {present})));
    if (row.kind === "archive_cleanup" && ticket) view.body.append(follow(view, undoArchive(ticket)));
  });
}

function jobs(ticket) {
  return action("Ticket cleanup jobs", "cleanup_job_list", [required("task_id", "Ticket ID or key", "text", ticket)], undefined, {
    local: true, run: (work, {task_id}, project_id) => work.readFresh("cleanup_job_list", {project_id, task_id}),
    present(view, data) {
      const rows = data.cleanup_jobs;
      view.body.replaceChildren(note(rows.length + " of " + data.total_count + " cleanup jobs", "hint"));
      for (const row of rows) {
        if (row.project_id === view.project && row.id && row.task_id) {
          view.body.append(follow(view, jobStatus(row.id, row.task_id), [row.kind, row.state, row.id].join(" · ")));
        }
      }
      view.body.append(follow(view, jobs(rows[0]?.task_id), "Look up a ticket"));
    },
  });
}

function storageTarget(row, project) {
  const global = row.project_id == null && row.settlement_available === true;
  return row.relative_path && row.family && (row.project_id === project || global);
}

function settlement(row, attachment, project) {
  if (row.state !== "unsettled" || row.settlement_available === false || !row.revision) return null;
  const expected_revision = exactRevision(row.revision);
  const target = attachment ? row.attachment_id : row.record_id;
  if (!target) return null;
  const args = {expected_revision};
  if (attachment) args.attachment_id = target;
  else {
    if (!storageTarget(row, project)) return null;
    Object.assign(args, {family: row.family, record_id: target, relative_path: row.relative_path});
    if (row.authority_record_id) args.authority_record_id = row.authority_record_id;
  }
  const label = attachment ? "Confirm missing attachment" : "Confirm missing storage item";
  const method = attachment ? "attachment_missing_settle" : "storage_missing_settle";
  return confirm(label, method, args, "Record the loss of " + (row.relative_path ?? target) + ". History stays available. This does not recover the file.",
    {present: (view, {result}) => receipt(view, result, "Loss recorded.", missing(attachment))});
}

function missing(attachment, after) {
  const method = attachment ? "attachment_missing_list" : "storage_missing_list";
  const label = attachment ? "Missing attachments" : "Missing files";
  return inspect(label, method, async (work, _, project_id) => {
    const params = {project_id, limit: 50};
    if (!attachment) params.include_global = true;
    if (after) params[attachment ? "after_attachment_id" : "after"] = after;
    const result = await work.readFresh(method, params);
    if (result.project_id !== project_id) throw new Error("The storage scope changed.");
    return result;
  }, (view, result) => {
    const next = attachment ? result.next_after_attachment_id : result.next_after;
    view.body.replaceChildren(follow(view, missing(attachment), "Refresh list"),
      facts([["Examined on this page", result.examined_count], ["Missing", result.missing_count],
        ["Uncheckable", result.uncheckable_count], ["Unsettled", result.unsettled_count]]));
    for (const row of attachment ? result.attachments : result.files) {
      const spec = settlement(row, attachment, view.project);
      view.body.append(el("section", {}, note([row.family, row.attachment_id ?? row.record_id, row.state].filter(Boolean).join(" · ")),
        detail("Inspect record", row), spec ? follow(view, spec) : null));
    }
    if (next) view.body.append(follow(view, missing(attachment, next), "Next page"));
  });
}

export function retentionControls() {
  return [archiveSettings(), schedule(), jobs(), receipts(), missing(false), missing(true)];
}
