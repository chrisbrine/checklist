import {retainCreation, resumeCreation} from "./capture-session.js";
import {bindEditDraft} from "./desktop-restored.js";
/* One accessible dialog for short forms, related actions, and read-only receipts. */
import {button, el, note} from "./dom.js";
import {bindNoteDraft} from "./owner-drafts.js";
import {OwnerActions, ownerAllowed} from "./owner-actions.js";

export const field = (name, label, type = "text", value, required = false) => ({name, label, type, value, required});
export const required = (name, label, type, value) => field(name, label, type, value, true);
export const revision = row => required("expected_revision", "Revision", "number", row?.revision);
export const reason = field("reason", "Reason", "area");
export const action = (label, method, fields = [], build = args => args, extra = {}) => ({label, method, fields, build, ...extra});
export const read = (label, query, params = {}) => ({label, method: query, fields: [], inspect: true,
  run: async work => ({result: await work.readOwner(query, params)})});

function option(entry) {
  const [value, text] = Array.isArray(entry) ? entry : [entry, String(entry).replaceAll("_", " ")];
  return el("option", {text, attrs: {value}});
}

function control({name, label, type, value, required, min = 0, max, step}) {
  const attrs = {name, required, autocomplete: "off"};
  let input;
  if (Array.isArray(type)) input = el("select", {attrs}, ...type.map(option));
  else if (["area", "json", "lines"].includes(type)) input = el("textarea", {attrs: {...attrs, rows: 4}});
  else input = el("input", {attrs: {...attrs, type: type === "list" ? "text" : type, min: type === "number" ? min : null, max, step}});
  if (type === "checkbox") input.checked = Boolean(value);
  else if (value != null) input.value = type === "json" ? JSON.stringify(value, null, 2) : value;
  const hint = {list: "Separate with commas", lines: "One per line", json: "JSON"}[type];
  return el("label", {className: type === "checkbox" ? "owner-check" : "owner-field"},
    el("span", {text: label + (required ? " *" : "")}), input, hint ? note(hint, "small quiet") : null);
}

function numeric(raw, spec) {
  const value = Number(raw);
  if (!Number.isFinite(value) || value < (spec.min ?? 0) || value > spec.max) throw new Error("Check " + spec.label + ".");
  return value;
}

export function valueOf(input, spec) {
  if (spec.type === "file") return input.files[0];
  if (spec.type === "checkbox") return input.checked;
  const raw = input.value.trim();
  if (spec.required && !raw) throw new Error("Enter " + spec.label.toLowerCase() + ".");
  if (spec.type === "list" || spec.type === "lines") return raw.split(spec.type === "list" ? "," : "\n").map(v => v.trim()).filter(Boolean);
  if (!raw) return undefined;
  if (spec.type === "number") return numeric(raw, spec);
  if (spec.type === "json") {
    try { return JSON.parse(raw); } catch { throw new Error("Check the JSON in " + spec.label + "."); }
  }
  return raw;
}

function values(form, fields) {
  const args = {};
  for (const spec of fields) {
    const value = valueOf(form.elements.namedItem(spec.name), spec);
    if (value !== undefined) args[spec.name] = value;
  }
  return args;
}

export function modal(app, title) {
  const dialog = el("dialog", {className: "owner-dialog", attrs: {"aria-label": title}});
  const close = button("Close", () => dialog.close(), {className: "quiet-button"});
  const body = el("div", {className: "owner-body"});
  dialog.append(el("header", {}, el("h2", {text: title}), close), body);
  document.body.append(dialog);
  dialog.addEventListener("close", () => { if (!dialog.open) dialog.remove(); });
  dialog.addEventListener("cancel", event => { if (close.disabled) event.preventDefault(); });
  dialog.showModal();
  return {dialog, body, close, app};
}

function receipt(view, result) {
  const text = typeof result === "string" ? result : JSON.stringify(result, null, 2);
  view.body.replaceChildren(el("pre", {className: "owner-result", text, attrs: {tabindex: "0"}}));
  view.close.focus();
}

function finishForm(view, spec, result) {
  if (!spec.inspect && !spec.local) view.refresh = view.app.owner?.refresh(spec.method);
  if (spec.method === "task_create") view.dialog.dispatchEvent(new Event("checklist:sent"));
  if (spec.present) return spec.present(view, result);
  if (spec.inspect || spec.show) receipt(view, spec.show?.(result) ?? result.result);
  else view.dialog.close();
}

async function execute(view, spec, work, input, project) {
  const {dialog} = view;
  const args = spec.build ? spec.build({...input}) : {...input};
  if (spec.next) {
    const next = await spec.next(work, args, project);
    if (dialog.open) showForm({...view, project}, next);
    return;
  }
  const result = spec.run ? await spec.run(work, args, project)
    : await work.send(spec.method, spec.global ? null : project, args, spec.http);
  work.keepRetry?.(false);
  if (dialog.open) finishForm(view, spec, result);
}

async function runForm(view, spec, controls, work, input) {
  const {status, submit, fieldset} = controls;
  const project = input.project ?? view.project;
  const {dialog} = view;
  work.inFlight = true;
  submit.disabled = fieldset.disabled = view.close.disabled = true;
  status.textContent = spec.inspect || spec.next ? "Loading…" : "Saving…";
  try {
    await work.capture?.begin();
    await execute(view, spec, work, input, project);
    controls.confirmDraft?.();
  } catch (error) {
    if (!dialog.open) return;
    status.textContent = error.message || "Could not save this change.";
    await work.capture?.failed();
    fieldset.disabled = work.locked;
    submit.textContent = work.locked ? "Retry exact request" : "Try again";
    view.close.textContent = work.locked ? "Discard and close" : "Close";
    work.keepRetry?.(work.locked, submit);
    status.focus();
  } finally {
    work.inFlight = false;
    submit.disabled = view.close.disabled = false;
  }
}

function showForm(view, spec) {
  const fieldset = el("fieldset", {}, ...spec.fields.map(control));
  const submit = el("button", {className: "primary", text: spec.label, attrs: {type: "submit"}});
  const status = el("p", {className: "warning", attrs: {role: "alert", tabindex: "-1"}});
  const form = el("form", {attrs: {"aria-label": spec.label}, data: {owner: spec.method}},
    spec.hint ? note(spec.hint, "hint") : null, fieldset, status, submit);
  const work = new OwnerActions(view.app, "owner:" + crypto.randomUUID());
  if (!retainCreation(view, form, work, spec.method)) {
    view.dialog.addEventListener("close", () => work.close(), {once: true});
  }
  const snapshot = spec.editRow ? bindEditDraft(form, spec.editRow) : bindNoteDraft(form, view.project, spec.draftScope, view.app.writes);
  let input, confirmDraft;
  form.addEventListener("submit", event => {
    event.preventDefault();
    if (submit.disabled) return;
    try {
      if (!work.locked) {
        input = values(form, spec.fields);
        confirmDraft = snapshot?.();
      }
      void runForm(view, spec, {status, submit, fieldset, confirmDraft}, work, input);
    } catch (error) { status.textContent = error.message; }
  });
  view.body.replaceChildren(form);
  spec.prepare?.(form, view.dialog, work);
  (form.querySelector("[data-initial-focus]") ?? form.querySelector("input,select,textarea,button"))?.focus();
  if (spec.inspect) form.requestSubmit();
}

export function openActions(app, project, title, actions, sections = {}) {
  if (!ownerAllowed(app, project)) return;
  if (actions.length === 1 && resumeCreation(app, actions[0].method)) return;
  const view = {...modal(app, title), project};
  if (actions.length === 1) return showForm(view, actions[0]);
  const buttons = actions.map(spec => button(spec.label, () => {
    if (resumeCreation(app, spec.method)) view.dialog.close();
    else showForm(view, spec);
  },
    {className: "owner-option", data: {action: spec.method}}));
  for (const [index, node] of buttons.entries()) {
    const heading = sections[actions[index].method];
    if (heading) view.body.append(el("h3", {text: heading}));
    view.body.append(node);
  }
  buttons[0]?.focus();
}
