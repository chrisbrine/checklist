import {browserDrafts} from "./capture-session.js";
import {referenceFiles} from "./capture-handoff.js";
import {openTicket} from "./workspace-browser.js";
import {button, note} from "./dom.js";
import {captureReceipt, showRecovery} from "./capture-recovery.js";
import {floating, windowAction} from "./desktop-workspace.js";

const floatingKey = ["capture", "floating", "1", "form"];

export function captureFields(form, files = []) {
  const fields = [...form.elements].filter(field => field.name && field.type !== "file");
  const data = Object.fromEntries(fields.map(field => [field.name, field.value]));
  if (files.some(file => file.reference)) data.references = referenceFiles(files);
  return JSON.stringify(data);
}

export function restoreFields(form, saved, choices, files = []) {
  const fields = JSON.parse(saved);
  const project = form.elements.namedItem("project");
  choices?.include(fields.project);
  if (fields.project && ![...project.options].some(option => option.value === fields.project)) return false;
  if (fields.references?.length && !form.elements.file_mode) throw new Error("Local references unavailable.");
  files.push(...fields.references ?? []);
  for (const field of form.elements) {
    if (field.type === "file" || typeof fields[field.name] !== "string") continue;
    field.value = fields[field.name];
  }
  choices?.reset(fields.kind);
  if (choices) form.dispatchEvent(new Event("checklist:restored"));
  return true;
}

function inlineDraft(form, dialog, files, work, choices) {
  const {app} = work;
  const scope = JSON.stringify([form.elements.project.value, form.elements.epic_id.value]);
  const origin = form.elements.project.value;
  const drafts = browserDrafts(app.state);
  if (drafts.has(scope)) restoreFields(form, drafts.get(scope).text, choices, files);
  const save = () => {
    if (!work.locked && dialog.open) drafts.set(scope, {origin, project: form.elements.project.value, text: captureFields(form, files)});
  };
  form.addEventListener("input", save);
  form.addEventListener("change", save);
  dialog.addEventListener("checklist:sent", () => drafts.delete(scope));
}

export function showCreated({app, dialog, body}, {result}) {
  if (!floating()) return dialog.close();
  const open = button("Open ticket", async () => {
    open.disabled = true;
    try {
      await openTicket(app, result.project_id, result.id);
      if (app.detail.view?.id !== result.id || app.detail.view.project !== result.project_id) throw new Error();
      dialog.dataset.openedTicket = "true";
      dialog.close();
    } catch {
      open.disabled = false;
      status.textContent = "Ticket created. Could not open it. Try again.";
    }
  });
  const status = note("Created " + (result.key ?? result.id), "hint");
  body.replaceChildren(status, open);
  open.focus();
}

export function captureDraft(form, dialog, files, work, choices, clipboard) {
  const drafts = window.checklistDrafts;
  if (!drafts) return inlineDraft(form, dialog, files, work, choices);
  const panel = floating();
  if (panel) work.app.owner.captureOpened = true;
  const scope = JSON.stringify([form.elements.project.value, form.elements.epic_id.value]);
  const key = panel ? floatingKey : ["capture", scope, "1", "inline"];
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
    if (saved && !restoreFields(form, saved, choices, files)) {
      warning.textContent = "The saved project is unavailable. Select an accessible project before creating a ticket.";
    }
    submit.disabled = fieldset.disabled = false;
    if (dialog.open && document.activeElement === dialog.querySelector("header button")) form.elements.title.focus();
    if (panel) await clipboard().catch(() => { warning.textContent = "Could not import the clipboard. Paste it here."; });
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
    if (!work.inFlight && !recovering && !fieldset.disabled) void persist(captureFields(form, files)).catch(problem);
  }
  function checkpoint() {
    const fields = JSON.parse(captureFields(form, files));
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
  dialog.addEventListener("checklist:sent", () => {
    sent = true;
    pending = pending.then(async () => {
      if (saved) await drafts.clear(key, saved);
      saved = "";
    }).catch(problem);
  });
  if (panel) bindPanel(dialog, () => pending, ready);
  function ready() {
    if (sent) return true;
    if (work.inFlight) return false;
    if (work.locked) return window.confirm("Keep the receipt and pending work and close? File selections will need to be made again.");
    if (failed || files.some(file => !file.reference)) return window.confirm("Unsaved changes or attachments will be lost. Close anyway?");
    return true;
  }
  return {
    async begin() {
      if (recovering) throw new Error("Check the previous ticket first.");
      await checkpoint();
    },
    checkpoint,
    async failed() {
      if (recovering) return;
      if (work.locked) await checkpoint().catch(problem);
      else await persist(captureFields(form, files)).catch(problem);
    },
  };
}

function bindPanel(dialog, pending, ready) {
  let quit = false;
  window.checklistCloseCapture = async (quitting = false) => {
    await pending();
    if (ready()) { quit = quitting; dialog.close(); }
  };
  dialog.querySelector("header button").addEventListener("click", event => {
    event.stopImmediatePropagation();
    void window.checklistCloseCapture();
  }, true);
  dialog.addEventListener("cancel", event => { event.preventDefault(); void window.checklistCloseCapture(); });
  dialog.addEventListener("close", async () => {
    await pending();
    if (dialog.dataset.openedTicket) {
      window.checklistCloseCapture = quitting => windowAction(quitting ? "finish-quit" : "close");
    } else await windowAction(quit ? "finish-quit" : "close");
  }, {once: true});
}
