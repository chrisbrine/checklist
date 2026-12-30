import {button, el} from "./dom.js";
import {action, openActions, required, revision} from "./owner-dialog.js";
import {fileField, upload} from "./owner-uploads.js";

function choose(pane, field) {
  const {project_id, task_id} = pane.summary;
  const form = pane.draft.form;
  const directory = field.kind === "directory";
  const fields = directory ? [required("attachment_id", "Folder reference"), revision(), required("sha256", "Folder digest")] : [fileField];
  const run = async (work, input) => {
    const result = directory ? input : (await upload(work, project_id, input.file, task_id)).result;
    if (pane.draft.form !== form || pane.newer) throw new Error("The request changed. Add the file again.");
    const {object_id, object_version, sha256} = result;
    const item = directory ? {...input, revision: input.expected_revision, name: input.attachment_id}
      : {object_id, object_version: Number(object_version), sha256, name: input.file.name};
    const keep = field.multiple ? pane.draft.files(field.id).items : [];
    pane.draft.add(field.id, [...keep, item]);
    pane.draw();
    return {result: {}};
  };
  const label = directory ? "Add folder reference" : "Upload file";
  openActions(pane.app, project_id, field.label, [action(label, "request_file", fields, undefined, {run, local: true})]);
}

export function requestPicker(pane, field) {
  const {items} = pane.draft.files(field.id);
  const remove = index => {
    pane.draft.add(field.id, items.filter((_, at) => index !== at));
    pane.draw();
  };
  return el("div", {className: "ask-files"}, ...items.map((item, at) => el("div", {}, item.name,
    button("Remove", () => remove(at), {className: "link", attrs: {disabled: pane.commands.isBusy}}))),
  button(field.kind === "directory" ? "Add folder reference…" : "Choose file…", () => choose(pane, field),
    {attrs: {disabled: pane.commands.isBusy || Boolean(pane.newer)}}));
}

export function fileAnswers(draft, fields) {
  const result = [];
  for (const field of fields) {
    const {items} = draft.files(field.id);
    if (!items.length) continue;
    const row = {file_request_id: field.id};
    if (field.kind === "directory") row.reference_refs = items.map(({attachment_id, revision, sha256}) => ({attachment_id, revision, sha256}));
    else row.object_refs = items.map(({object_id, object_version, sha256}) => ({object_id, object_version, sha256}));
    if (field.explains_file && draft.text(field.id)) row.explanation = draft.text(field.id);
    result.push(row);
  }
  return result;
}

export function inspection(pane) {
  if (!pane.commands.full || !pane.detail.files?.length) return null;
  const toggle = (id, event) => {
    pane.draft.inspect(id, event.currentTarget.checked);
    pane.draw();
  };
  return el("div", {}, ...pane.detail.files.map(file =>
    el("label", {className: "owner-check"}, "I inspected " + file.name, el("input", {attrs: {type: "checkbox",
      disabled: !file.kept || !file.sha256 || !file.version, checked: pane.draft.values.inspected.includes(file.attachment_id)},
    on: {change: event => toggle(file.attachment_id, event)}}))));
}

export function bindEvidence(pane, args) {
  const {detail, draft} = pane;
  const files = fileAnswers(draft, detail.fields);
  if (files.length) args.files = files;
  if (detail.target?.attachment_id) {
    args.target_attachment_id = detail.target.attachment_id;
    args.target_sha256 = detail.target.sha256;
  }
  const seen = detail.files?.filter(file => draft.values.inspected.includes(file.attachment_id));
  if (seen?.length) args.inspected_evidence = seen.map(({attachment_id, version, sha256}) => ({attachment_id, object_version: Number(version), sha256}));
}
