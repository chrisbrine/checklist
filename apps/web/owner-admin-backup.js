import {button, el, facts, note} from "./dom.js";
import {ownerAllowed} from "./owner-actions.js";
import {confirm, detail, digest, follow, inspect, integer, receipt, resultOf} from "./owner-admin-controls.js";
import {action, required} from "./owner-dialog.js";
import {verifiedBackup} from "./owner-export.js";
import {openInbox, openTicket} from "./workspace-browser.js";

function address(view, label, project, open) {
  return button(label, () => {
    if (!view.dialog.open || !ownerAllowed(view.app, project)) return;
    view.dialog.close();
    void Promise.resolve(open()).catch(() => view.app.notify("This item is no longer available."));
  });
}

async function openNote(app, project, task, id) {
  await openTicket(app, project, task);
  const {view, sections} = app.detail;
  if (view?.project !== project || view?.id !== task || view.kind !== "ticket") return;
  if (sections.get("history")?.status !== "ready") await app.detail.loadSection("history", false);
  if (app.detail.view !== view) return;
  app.detail.selectSegment("notes");
  const row = [...document.querySelectorAll("#detail .note-card")].find(node => node.dataset.key === "note:" + id);
  if (!row) return app.notify("The affected note is outside the loaded ticket history. Load earlier notes to find it.");
  row.tabIndex = -1;
  row.focus();
  row.scrollIntoView({block: "center"});
}

function failureCard(view, latest, attention) {
  const {project_id: project, task_id: task, request_id, note_id, backup_id} = latest;
  const card = el("section", {className: "warning"}, el("h3", {text: "Backup failed"}),
    note(latest.failure_code), note(attention?.next_step ?? "Check storage before trying another backup."));
  if (project && ownerAllowed(view.app, project)) {
    if (task) card.append(address(view, "Affected ticket", project, () => openTicket(view.app, project, task)));
    if (request_id) card.append(address(view, "Affected request", project, () => openInbox(view.app, project, "request", request_id)));
    if (task && note_id) card.append(address(view, "Affected note", project, () => openNote(view.app, project, task, note_id)));
  }
  if (backup_id && latest.failure_code === "NOT_FOUND") card.append(follow(view, confirm("Dismiss backup failure", "backup_attention_dismiss",
    {failure_id: backup_id}, "Hide this warning. The failed backup and its history stay available.", {
      global: true, present: (next, {result}) => receipt(next, result, "Warning dismissed.", storageStatus()),
    })));
  return card;
}

function storageStatus() {
  return inspect("Storage status", "storage_status", work => work.readFresh("storage_status", {}), (view, status) => {
    const {latest, last_verified_backup: backup, last_verified_rehearsal: rehearsal} = status;
    view.body.replaceChildren(follow(view, storageStatus(), "Refresh status"));
    if (latest?.failure_code && !latest.attention_dismissed_at) {
      view.body.append(failureCard(view, latest, status.backup_missing_attachment_attention));
    }
    if (status.backup_capacity_attention) view.body.append(note(status.backup_capacity_attention.next_step, "warning"));
    if (backup) view.app.owner.latestBackup = backup.backup_id;
    view.body.append(facts([["Managed bytes", status.managed_bytes], ["Retained bytes", status.retained_bytes ?? "Unknown"],
      ["Latest capture", latest?.state ?? "None"], ["Verified backup", backup?.verified_at ?? "None"],
      ["Last verified rehearsal", rehearsal?.verified_at ?? "None"], ["Automatic backup", status.automatic_backup?.status ?? "Unknown"]]),
      detail("Storage and failure history", status));
    if (backup) view.body.append(follow(view, restore(backup.backup_id)));
  });
}

function validRehearsal(result) {
  return result?.state === "complete" && result.backup_id && digest.test(result.manifest_sha256) &&
    result.existing_store_preserved === true && result.authority === "new_incarnation_recovery_required" && result.verified_at;
}

function restore(latest) {
  return action("Preview restore", "restore_preview", [required("backup_id", "Backup ID", "text", latest)], undefined, {
    hint: "Rehearse a restore on an isolated copy. The current installation stays in place.",
    async run(work, {backup_id}) {
      const checked = await verifiedBackup(work, backup_id);
      const {result} = await work.send("restore_preview", null, {backup_id});
      if (!validRehearsal(result) || result.backup_id !== backup_id || result.manifest_sha256 !== checked.manifest_sha256) {
        throw new Error("The rehearsal did not match this verified backup. No restore is available.");
      }
      return result;
    }, present: showRehearsal,
  });
}

function showRehearsal(view, result) {
  const {backup_id, manifest_sha256} = result;
  const prepare = action("Prepare restored copy", "restore_create", [required("hash", "Confirm manifest SHA-256")],
    ({hash}) => {
      if (hash !== manifest_sha256) throw new Error("Enter the exact manifest shown above.");
      return {backup_id, manifest_sha256};
    }, {
      prepare: form => form.prepend(el("pre", {className: "owner-result", text: backup_id + "\n" + manifest_sha256})),
      hint: "The copy has a new identity. Dispatch stays quarantined until separate recovery.",
      async run(work, args) {
        await verifiedBackup(work, backup_id, manifest_sha256);
        const {result: copy} = await work.send("restore_create", null, args);
        if (copy.status !== "complete" || copy.backup_id !== backup_id || copy.manifest_sha256 !== manifest_sha256 ||
            copy.existing_store_preserved !== true || copy.dispatch !== "quarantined" || !copy.restore_id || !copy.store_incarnation) {
          throw new Error("Could not confirm a fenced copy. Check Recent changes before retrying.");
        }
        return copy;
      }, present: (next, copy) => receipt(next, copy, "Copy prepared. Dispatch is quarantined. Existing store preserved.", storageStatus()),
    });
  view.body.replaceChildren(note("Restore rehearsal verified", "notice"),
    facts([["Projects", result.project_count], ["Managed files", result.managed_files], ["Unavailable", result.unavailable_count],
      ["External references", result.external_reference_count]]),
    detail("Projects, unavailable content and manifest", result), follow(view, prepare));
}

function pin(row) {
  const {backup_id, upgrade_protection: protection, keep_reasons: reasons} = row;
  if (protection && protection !== "historical") return null;
  const historical = protection === "historical";
  if (historical && reasons.includes("newest")) return null;
  const pinned = !historical && !reasons.includes("owner_pinned");
  const label = historical ? "Retire historical protection" : pinned ? "Pin backup" : "Unpin backup";
  const args = {backup_id, pinned};
  if (historical) args.retire_upgrade_protection = true;
  const hint = historical ? "Remove the old upgrade protection and owner pin. Pruning requires a fresh preview." :
    pinned ? "Keep this backup during pruning." : "Allow future retention passes to consider this backup.";
  return confirm(label, "backup_pin", args, backup_id + " · " + hint, {
    global: true, present: (view, {result}) => receipt(view, result, "Backup protection updated.", inventory(false)),
  });
}

function validDecision(row, incomplete) {
  if (!row.backup_id || !row.state || !Array.isArray(row.keep_reasons) || row.prune !== !row.keep_reasons.length) return false;
  return !row.prune || (!row.upgrade_protection && (row.state !== "complete") === incomplete);
}

function planValid(plan, incomplete) {
  const rows = plan.snapshots;
  if (!digest.test(plan.preview_sha256) || !Array.isArray(rows) || rows.length !== plan.snapshot_count ||
      rows.filter(row => row.prune).length !== plan.prune_count || plan.retained_count !== rows.length - plan.prune_count ||
      new Set(rows.map(r => r.backup_id)).size !== rows.length) return false;
  return rows.every(row => validDecision(row, incomplete));
}

function showPlan(view, plan, incomplete) {
  const {body} = view;
  const mode = incomplete ? "incomplete backups" : "backups";
  body.replaceChildren(note("Preview only. No backups have been removed.", "notice"),
    facts([["Selected", plan.prune_count], ["Retained", plan.retained_count], ["Keep newest", plan.backup_keep_count]]));
  for (const row of plan.snapshots) {
    const reason = row.prune ? "Selected" : "Keep · " + row.keep_reasons.join(", ").replaceAll("_", " ");
    const control = row.state === "complete" && pin(row);
    body.append(el("section", {}, note(row.backup_id + " · " + row.state), note(reason, "hint"),
      control ? follow(view, control) : null));
  }
  if (plan.orphan_staging_directories?.length) body.append(detail("Unrecorded copies kept", plan.orphan_staging_directories));
  body.append(detail("Full plan and preview digest", plan));
  if (plan.prune_count) {
    const method = incomplete ? "backup_incomplete_retire" : "backup_prune";
    body.append(follow(view, confirm(incomplete ? "Retire incomplete backups" : "Apply prune", method,
      {preview_sha256: plan.preview_sha256}, "Retire " + plan.prune_count + " selected " + mode + ". This cannot be undone.", {
        global: true, present: (next, {result}) => receipt(next, result, "Retirement result recorded.", inventory(incomplete)),
      })));
  }
}

function inventory(incomplete) {
  const label = incomplete ? "Inspect incomplete backups" : "Retained backups and prune preview";
  const method = incomplete ? "backup_incomplete_preview" : "backup_prune_preview";
  return action(label, method, [], undefined, {
    hint: "Create a reviewable inventory on the server. Protected copies are kept.",
    async run(work) {
      const {result} = await work.send(method, null, {});
      if (!planValid(result, incomplete)) throw new Error("The preview is incomplete. No retirement is available.");
      return result;
    }, present: (view, plan) => showPlan(view, plan, incomplete),
  });
}

// Long previews can finish after the original form closes. Never start another preview just to read its result.
export function recoveredPreview(method, result) {
  if (method === "restore_preview" && validRehearsal(result)) {
    return inspect("Review restore rehearsal", method, () => result, showRehearsal);
  }
  const incomplete = method === "backup_incomplete_preview";
  if ((incomplete || method === "backup_prune_preview") && result && planValid(result, incomplete)) {
    return inspect("Review backup plan", method, () => result, view => showPlan(view, result, incomplete));
  }
  return null;
}

export function backupControls(latest) {
  return [storageStatus(), restore(latest), inventory(false), inventory(true),
    action("Save backup retention", "backup_retention_set", [integer("backup_keep_count", "Backups to keep", undefined, 1, 2147483647)],
      undefined, {global: true, hint: "Reducing this installation-wide count queues an automatic prune. Pinned backups stay protected.", show: resultOf})];
}
