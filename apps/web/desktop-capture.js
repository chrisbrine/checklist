import {floating, windowAction} from "./desktop-workspace.js";

const key = ["capture", "floating", "1", "form"];

export function captureFields(form) {
  const fields = [...form.elements].filter(field => field.name && field.type !== "file");
  return JSON.stringify(Object.fromEntries(fields.map(field => [field.name, field.value])));
}

export function restoreFields(form, saved) {
  const fields = JSON.parse(saved);
  const project = form.elements.namedItem("project");
  if (fields.project && ![...project.options].some(option => option.value === fields.project)) return false;
  for (const field of form.elements) {
    if (field.type === "file" || typeof fields[field.name] !== "string") continue;
    field.value = fields[field.name];
  }
  return true;
}

export function captureDraft(form, dialog, files) {
  if (!floating()) return;
  const drafts = window.checklistDrafts;
  const warning = form.querySelector('[role="alert"]');
  let saved = "", changed = false, sent = false, failed = false;
  function problem() {
    failed = true;
    warning.textContent = "Could not save this capture. Copy your work before closing.";
  }
  const restore = drafts.get(key).then(value => {
    if (!value || changed) return;
    if (!restoreFields(form, value)) {
      warning.textContent = "The saved project is unavailable. Select an accessible project before creating a ticket.";
      return;
    }
    saved = value;
  }).catch(problem);
  let pending = restore;
  function save() {
    changed = true;
    const text = captureFields(form);
    pending = pending.then(() => drafts.set(key, text)).then(() => {
      saved = text;
      failed = false;
    }).catch(problem);
  }
  form.addEventListener("input", save);
  form.addEventListener("change", save);
  form.addEventListener("keydown", event => {
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      form.requestSubmit();
    }
  });
  dialog.addEventListener("checklist:sent", () => { sent = true; });
  function ready() {
    if (sent) return true;
    if (form.querySelector("fieldset").disabled) return false;
    if (failed || files.length) return window.confirm("Unsaved changes or attachments will be lost. Close anyway?");
    return true;
  }
  let quit = false;
  window.checklistCloseCapture = async (quitting = false) => {
    await pending;
    if (ready()) { quit = quitting; dialog.close(); }
  };
  dialog.querySelector("header button").addEventListener("click", event => {
    event.stopImmediatePropagation();
    void window.checklistCloseCapture();
  }, true);
  dialog.addEventListener("cancel", event => { event.preventDefault(); void window.checklistCloseCapture(); });
  dialog.addEventListener("close", async () => {
    await pending;
    if (sent && saved) await drafts.clear(key, saved);
    await windowAction(quit ? "finish-quit" : "close");
  }, {once: true});
}
