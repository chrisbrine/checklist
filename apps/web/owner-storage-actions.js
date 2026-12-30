import {el, note} from "./dom.js";
import {createBackup, currentProject, portable, verifiedBackup} from "./owner-export.js";
import {action, read, required} from "./owner-dialog.js";

const global = {global: true};
function save(view, {name, data}) {
  const url = URL.createObjectURL(data);
  const link = el("a", {text: "Download " + name, attrs: {href: url, download: name}});
  globalThis.checklistDesktopExport?.(link, data);
  view.dialog.addEventListener("close", () => URL.revokeObjectURL(url), {once: true});
  view.body.replaceChildren(link);
  link.focus();
}

function receipt(view, {backup_id, manifest_sha256, verified_at}) {
  view.app.owner.latestBackup = backup_id;
  const record = {backup_id, manifest_sha256, verified_at};
  save(view, {name: "Checklist-backup-receipt.json", data: new Blob([JSON.stringify(record)], {type: "application/json"})});
  view.body.prepend(note("Verified backup · " + verified_at, "hint"),
    el("pre", {className: "owner-result", text: "Backup ID\n" + backup_id + "\nManifest SHA-256\n" + manifest_sha256}));
}

export function storageForms(project_id, latest) {
  const backup = required("backup_id", "Backup ID", "text", latest);
  return [
    read("Storage status", "storage_status"),
    read("Diagnostics", "diagnostics_summary"),
    action("Create backup", "backup_create", [], undefined, {run: createBackup, present: receipt,
      hint: "Back up this installation on the server and verify its receipt."}),
    action("Check backup receipt", "backup_get", [backup], undefined,
      {local: true, run: (work, {backup_id}) => verifiedBackup(work, backup_id), present: receipt}),
    action("Export from backup", "backup_export", [backup], undefined, {run: portable, present: save,
      hint: "Download this project’s portable manifest and verified files together in a TAR archive."}),
    action("Export project", "export_project", [], undefined, {run: currentProject, present: save,
      hint: "Download the current project as JSON."}),
    read("Backup retention", "backup_retention_get"),
    read("Retention history", "backup_retention_status"),
    action("Save backup retention", "backup_retention_set", [required("backup_keep_count", "Backups to keep", "number")], undefined, global),
    action("Apply retention answer", "backup_retention_apply_answer", [required("request_id", "Request"),
      required("response_id", "Answer")]),
    read("Missing files", "storage_missing_list", {project_id}),
    action("Confirm missing attachment", "attachment_missing_settle", [required("attachment_id", "Attachment")]),
    action("Confirm missing storage item", "storage_missing_settle", [required("family", "Family"),
      required("record_id", "Record"), required("relative_path", "Relative path")]),
  ];
}
