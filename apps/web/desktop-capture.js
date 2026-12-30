import {captureReceipt, showRecovery} from "./capture-recovery.js";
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

export function captureDraft(form, dialog, files, work) {
  if (!floating()) return;
  const drafts = window.checklistDrafts;
  const warning = form.querySelector('[role="alert"]');
  let saved = "", sent = false, failed = false, recovering = false;
  const submit = form.querySelector('[type="submit"]');
  submit.disabled = true;
  const fieldset = form.querySelector("fieldset");
  fieldset.disabled = true;
  function problem() {
    failed = true;
    warning.textContent = "Could not save this capture. Copy your work before closing.";
  }
  async function archive() {
    const id = crypto.randomUUID();
    await drafts.set(["capture", "receipt", "1", id], JSON.stringify(JSON.parse(saved).captureRecovery));
    await drafts.clear(key, saved);
    saved = "";
    recovering = false;
  }
  async function restore() {
    saved = await drafts.get(key);
    if (saved && JSON.parse(saved).captureRecovery) {
      recovering = true;
      showRecovery(form, JSON.parse(saved), archive);
      return;
    }
    if (saved && !restoreFields(form, saved)) {
      warning.textContent = "The saved project is unavailable. Select an accessible project before creating a ticket.";
    }
    submit.disabled = fieldset.disabled = false;
  }
  let pending = restore().catch(problem);
  function persist(text) {
    const operation = pending.then(() => drafts.set(key, text)).then(() => {
      saved = text;
      failed = false;
    });
    pending = operation.catch(problem);
    return operation;
  }
  function save() {
    if (!work.inFlight && !recovering && !fieldset.disabled) void persist(captureFields(form));
  }
  function checkpoint() {
    const fields = JSON.parse(captureFields(form));
    return persist(JSON.stringify({...fields, captureRecovery: captureReceipt(work, files)}));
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
    if (work.inFlight) return false;
    if (work.locked) return window.confirm("Keep the receipt and pending work and close? File selections will need to be made again.");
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
    try {
      if (sent && saved) await drafts.clear(key, saved);
    } finally {
      await windowAction(quit ? "finish-quit" : "close");
    }
  }, {once: true});
  return {
    async begin() {
      if (recovering) throw new Error("Check the previous ticket first.");
      await checkpoint();
    },
    checkpoint,
    async failed() {
      if (recovering) return;
      if (work.locked) await checkpoint().catch(problem);
      else await persist(captureFields(form)).catch(problem);
    },
  };
}
