import {button, el} from "./dom.js";
import {supported} from "./desktop-workspace.js";
import {requestPicker} from "./owner-request-files.js";
import {exactRevision} from "./work-context.js";

function selectedFile(result, scope, prior) {
  const {project_id, task_id, request} = scope;
  if (result.project_id !== project_id || result.task_id !== task_id || !result.id ||
      !Object.keys(request).every(key => result.request?.[key] === request[key]) ||
      !/^[0-9a-f]{64}$/.test(result.sha256) || !["directory", "file"].includes(result.kind)) {
    throw new Error("The desktop did not confirm this file for the selected request.");
  }
  const revision = exactRevision(result.revision);
  if (prior && (prior.attachment_id !== result.id || revision !== prior.revision + 1)) throw new Error("The file changed. Choose it again.");
  return {attachment_id: result.id, revision, sha256: result.sha256, kind: result.kind, name: result.name};
}

// Only an enrolled host can select a path, prove the workspace and commit attachment_reference_save.
export async function linkReference(pane, field, index) {
  const {project_id, task_id, id, revision, form_revision} = pane.summary;
  const {items} = pane.draft.files(field.id), prior = items[index];
  const request = {request_id: id, expected_revision: exactRevision(revision),
    form_revision: exactRevision(form_revision), file_request_id: field.id};
  const scope = {project_id, task_id, request, kind: field.kind};
  if (prior) Object.assign(scope, {attachment_id: prior.attachment_id, expected_revision: prior.revision});
  const form = pane.draft.form;
  const result = await window.checklistDesktop.request("attachment_reference_save", scope);
  if (result?.cancelled) return;
  if (pane.draft?.form !== form || pane.newer || pane.summary.revision !== revision || pane.commands.isBusy ||
      JSON.stringify(items) !== JSON.stringify(pane.draft.files(field.id).items)) throw new Error("Reopen this request before linking a file.");
  const file = selectedFile(result, scope, prior);
  if (field.kind !== "either" && file.kind !== field.kind) throw new Error("Choose the requested file type.");
  const next = prior ? items.map((row, at) => at === index ? file : row) : [...(field.multiple ? items : []), file];
  pane.draft.add(field.id, next);
  pane.draw();
}

export function referencePicker(pane, field) {
  const {items} = pane.draft.files(field.id);
  if (!supported("attachment_reference_save")) return requestPicker(pane, field);
  const refs = items.some(item => item.attachment_id);
  const disabled = pane.commands.isBusy || Boolean(pane.newer);
  const choose = (label, index) => button(label, async event => {
    const trigger = event.currentTarget;
    trigger.disabled = true;
    try { await linkReference(pane, field, index); }
    catch (error) { pane.app.notify(error.message); }
    finally { trigger.disabled = disabled; }
  }, {attrs: {disabled}});
  const remove = index => { pane.draft.add(field.id, items.filter((_, at) => at !== index)); pane.draw(); };
  return el("div", {className: "ask-files"},
    !refs && field.kind !== "directory" ? el("div", {}, "Managed copy", requestPicker(pane, field)) : null,
    ...items.map((item, at) => item.attachment_id ? el("div", {}, item.name,
      choose("Relink…", at), button("Remove", () => remove(at), {attrs: {disabled}})) : null),
    !items.length || (refs && field.multiple) ? choose("Link external file or folder…") : null);
}

export function bindReferences(pane, args) {
  for (const row of args.files ?? []) {
    const {items} = pane.draft.files(row.file_request_id);
    if (!items.every(item => item.attachment_id)) continue;
    delete row.object_refs;
    row.reference_refs = items.map(({attachment_id, revision, sha256}) => ({attachment_id, revision, sha256}));
  }
}
