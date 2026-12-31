/* Shared Ticket two-press edit triggers & New Ticket intent helpers (CL-864 T5: rows 31-36, 81, 83-88, 91, 118).
 * Sends only closed, capability-gated desktop intents (ticket_change, ticket_form, new_ticket).
 * Zero browser write authority: never imports host.js/write-view.js, never calls fetch, never renders dead controls in browsers. */
import {button, el, note} from "./dom.js";
import {ticketStateMark} from "./glyphs.js";
import {displayCategory} from "./ticket-groups.js";
import {buildTicketIntent} from "./ticket-intents.js";

const priorityLabels = Object.freeze({urgent: "↑ Urgent", high: "↑ High", normal: "Normal", low: "Low"});
const bidiPattern = /[\u200E\u200F\u061C\u202A-\u202E\u2066-\u2069\0]/g;
const closedCategories = new Set(["done", "canceled"]);

export const detailEditModule = Object.freeze({
  ticket: "T5",
  ready: true,
  fields: Object.freeze(["status", "priority", "tags", "assignee", "epic"]),
  forms: Object.freeze(["title", "brief", "acceptance", "links", "archive"]),
});

/** Strip Unicode bidirectional control marks and NUL before displaying any ticket text. */
export const stripBidi = value => String(value ?? "").replace(bidiPattern, "");

/** Measure an element's viewport box as a finite anchor hint for desktop quick panels. */
export function measureAnchor(element) {
  const rect = element?.getBoundingClientRect?.();
  if (!rect) return {x: 0, y: 0, width: 0, height: 0};
  const num = value => (Number.isFinite(value) ? Math.round(value) : 0);
  return {x: num(rect.left), y: num(rect.top), width: Math.max(0, num(rect.width)), height: Math.max(0, num(rect.height))};
}

/** True when the ticket has a displayed revision and is not in Trash (Row 88: Trash is read-only). */
export function canEditTicket(summary) {
  return Boolean(summary?.id && summary?.project_id && summary?.revision && !summary.trashed);
}

function askValidated(host, kind, rawPayload) {
  try { buildTicketIntent(kind, rawPayload); } catch (error) { return Promise.reject(error); }
  if (!host?.can?.(kind)) return Promise.reject(new Error(`The Checklist app does not offer ${kind}`));
  return Promise.resolve(host.ask(kind, rawPayload));
}

/** Ask the desktop host to open a native quick panel for one fact field (two-press change). */
export function askFactChange(host, summary, what, triggerEl = null) {
  if (!canEditTicket(summary)) return Promise.reject(new Error("This ticket cannot be changed here."));
  return askValidated(host, "ticket_change", {
    project_id: summary.project_id,
    task_id: summary.id,
    revision: String(summary.revision),
    what,
    anchor: measureAnchor(triggerEl),
  });
}

/** Ask the desktop host to open one native ticket sheet (Edit at field, Links, or Archive without preview). */
export function askTicketForm(host, summary, form) {
  if (!canEditTicket(summary)) return Promise.reject(new Error("This ticket cannot be changed here."));
  return askValidated(host, "ticket_form", {
    project_id: summary.project_id,
    task_id: summary.id,
    revision: String(summary.revision),
    form,
  });
}

/** Ask the desktop host to open the native New Ticket sheet with the active project and optional Epic. */
export function askNewTicket(host, {projectId, epicId = null} = {}) {
  const payload = epicId ? {project_id: projectId, epic_id: epicId} : {project_id: projectId};
  return askValidated(host, "new_ticket", payload);
}

// The owner form edits readiness separately. Embedded hosts use their existing Status panel.
export function stepField(host, step, field) {
  return host?.owner?.active && step.kind === "draft_with_brief" ? "readiness" : field;
}

/** Route next-step bar actions owned by T5 (`ticket_change:status`, `ticket_form:brief`, `ticket_form:archive`) to desktop intents. */
export function dispatchEditNextStep(host, summary, step, triggerEl = null) {
  const action = step?.action;
  if (action === "ticket_change:status") {
    return {handled: true, promise: askFactChange(host, summary, stepField(host, step, "status"), triggerEl)};
  }
  if (action === "ticket_form:brief") return {handled: true, promise: askTicketForm(host, summary, "brief")};
  if (action === "ticket_form:archive") return {handled: true, promise: askTicketForm(host, summary, "archive")};
  return {handled: false, promise: null};
}

function runTrigger(promise, {onIntent, onError}, meta) {
  onIntent?.(meta);
  void promise.catch(error => onError?.(error));
}

function factChip({host, summary, what, label, placeholder, tone = "", ariaLabel, onIntent, onError}) {
  const editable = Boolean(host?.can?.("ticket_change") && canEditTicket(summary));
  const clean = stripBidi(label).trim();
  if (!editable) return clean ? el("span", {className: `edit-fact-text ${tone}`.trim(), text: clean, data: {fact: what}}) : null;
  const text = clean || placeholder;
  return button(text, event => runTrigger(askFactChange(host, summary, what, event.currentTarget), {onIntent, onError}, {kind: "ticket_change", what}), {
    className: `edit-fact-btn ${clean ? tone : "is-placeholder"}`.trim(),
    data: {key: `edit-fact:${what}`, fact: what},
    attrs: {"aria-label": ariaLabel || `${what}: ${text}`, "aria-haspopup": "dialog"},
  });
}

function statusFactControl(summary, {host, onIntent, onError}) {
  const category = displayCategory(summary);
  const label = stripBidi(summary.status_name) || category;
  const mark = ticketStateMark(category, label);
  if (!host?.can?.("ticket_change") || !canEditTicket(summary)) return mark;
  return el("button", {
    className: "edit-fact-btn edit-status-btn",
    data: {key: "edit-fact:status", fact: "status"},
    attrs: {type: "button", "aria-label": `Change status: ${label}`, "aria-haspopup": "dialog"},
    on: {click: event => runTrigger(askFactChange(host, summary, "status", event.currentTarget), {onIntent, onError}, {kind: "ticket_change", what: "status"})},
  }, mark);
}

function readyQuickButton(summary, {host, onIntent, onError}) {
  const category = displayCategory(summary);
  const isOpenDraft = summary.readiness === "draft" && !summary.archived && !closedCategories.has(category);
  if (!isOpenDraft || !host?.can?.("ticket_change") || !canEditTicket(summary)) return null;
  return button("Mark Ready", event => runTrigger(host.owner?.active ? host.ask("ticket_change", {project_id: summary.project_id, task_id: summary.id, what: "readiness"}) : askFactChange(host, summary, "status", event.currentTarget), {onIntent, onError}, {kind: "ticket_change", what: "status", quick: "ready"}), {
    className: "edit-fact-btn edit-ready-btn",
    data: {key: "edit-fact:ready", fact: "ready"},
    attrs: {"aria-label": "Mark ticket Ready", "aria-haspopup": "dialog"},
  });
}

function tagsFactControl(summary, {host, onIntent, onError}) {
  const names = (summary.tags ?? []).map(tag => stripBidi(tag?.name ?? "")).filter(Boolean);
  const editable = Boolean(host?.can?.("ticket_change") && canEditTicket(summary));
  if (!editable) {
    return names.length ? el("span", {className: "edit-tags-plain", data: {fact: "tags"}}, ...names.map(name => el("span", {className: "edit-tag-chip micro", text: name}))) : null;
  }
  const content = names.length ? names.map(name => el("span", {className: "edit-tag-chip micro", text: name})) : [el("span", {text: "Tag…"})];
  return el("button", {
    className: `edit-fact-btn edit-tag-btn ${names.length ? "" : "is-placeholder"}`.trim(),
    data: {key: "edit-fact:tags", fact: "tags"},
    attrs: {type: "button", "aria-label": names.length ? `Change tags: ${names.join(", ")}` : "Add tags", "aria-haspopup": "dialog"},
    on: {click: event => runTrigger(askFactChange(host, summary, "tags", event.currentTarget), {onIntent, onError}, {kind: "ticket_change", what: "tags"})},
  }, ...content);
}

function priorityFact(summary, opts) {
  if (opts.host?.owner?.active && canEditTicket(summary)) return opts.host.owner.priority(summary);
  const label = priorityLabels[summary.priority] ?? "";
  const urgent = summary.priority === "urgent" || summary.priority === "high";
  const ariaLabel = label ? `Change priority: ${label}` : "Set priority";
  return factChip({...opts, summary, what: "priority", label, placeholder: "Priority…", tone: urgent ? "change" : "", ariaLabel});
}

function assigneeFact(summary, opts) {
  const label = summary.actual_assignee || summary.planned_assignee || "";
  const tone = !summary.actual_assignee && summary.planned_assignee ? "is-planned" : "";
  const ariaLabel = label ? `Change assignee: ${stripBidi(label)}` : "Assign ticket";
  return factChip({...opts, summary, what: "assignee", label, placeholder: "Assign…", tone, ariaLabel});
}

function epicFact(summary, epicName, opts) {
  const label = epicName || summary.epic_name || "";
  const ariaLabel = label ? `Change primary Epic: ${stripBidi(label)}` : "Choose primary Epic";
  return factChip({...opts, summary, what: "epic", label, placeholder: "Epic…", ariaLabel});
}

/** Render the detail fact line: two-press native triggers on desktop, plain facts in browsers, read-only for Trash (Row 88). */
export function renderFactEditBar(summary, {host = null, epicName = "", onIntent = null, onError = null, readyInStep = false} = {}) {
  const opts = {host, onIntent, onError};
  const nodes = [
    statusFactControl(summary, opts),
    readyInStep ? null : readyQuickButton(summary, opts),
    priorityFact(summary, opts),
    assigneeFact(summary, opts),
    epicFact(summary, epicName, opts),
    tagsFactControl(summary, opts),
    summary.trashed ? el("span", {className: "edit-trash-note micro quiet", text: "In Trash · Read only"}) : null,
  ].filter(Boolean);
  return el("div", {className: "edit-facts-bar", attrs: {role: "group", "aria-label": "Ticket facts"}}, ...nodes);
}

/** Render desktop-only Edit, Links, and Archive/Unarchive sheet triggers (Row 88: omitted for Trash and browsers). */
export function renderTicketEditActions(summary, {host = null, onIntent = null, onError = null} = {}) {
  if (!host?.can?.("ticket_form") || !canEditTicket(summary)) return null;
  const trigger = (label, form, className = "") => button(label, () => runTrigger(askTicketForm(host, summary, form), {onIntent, onError}, {kind: "ticket_form", form}), {
    className: `edit-action-btn ${className}`.trim(),
    data: {key: `edit-form:${form}`, form},
    attrs: {"aria-haspopup": "dialog"},
  });
  return el("div", {className: "edit-actions-bar", attrs: {role: "group", "aria-label": "Ticket edit actions"}},
    trigger("Edit…", "title"),
    host.owner?.active ? trigger("Acceptance…", "acceptance") : null,
    trigger("Links…", "links"),
    trigger(summary.archived ? "Unarchive…" : "Archive…", "archive", summary.archived ? "" : "danger"));
}

/** Render the desktop-only New Ticket trigger button (Rows 31-36); returns null in browsers. */
export function renderNewTicketTrigger({host = null, projectId = null, epicId = null, onIntent = null, onError = null} = {}) {
  if (!host?.can?.("new_ticket") || !projectId) return null;
  const shortcut = `${host.modifier ?? "⌘"}N`.trim();
  return el("button", {
    className: "primary edit-new-ticket",
    data: {key: "edit:new-ticket"},
    attrs: {type: "button", "aria-label": `New ticket (${shortcut})`, "aria-haspopup": "dialog"},
    on: {click: () => runTrigger(askNewTicket(host, {projectId, epicId}), {onIntent, onError}, {kind: "new_ticket", projectId, epicId})},
  }, el("span", {text: "New ticket…"}), el("kbd", {className: "edit-kbd", text: shortcut, attrs: {"aria-hidden": "true"}}));
}

/** Single-line browser-mode footer notice; never rendered inside the desktop app. */
export function renderBrowserEditNotice(host = null) {
  if (host?.available) return null;
  return note("Everything else is changed in the Checklist desktop app.", "edit-browser-note small quiet");
}

/** Build ready-to-wire detail-pane and toolbar handlers bound to `TicketHost` and the current ticket summary. */
export function createDetailEditHandlers(host, getSummary, {onError = null} = {}) {
  const report = promise => void promise.catch(error => onError?.(error));
  return {
    onFactChange: (what, triggerEl) => { const s = getSummary?.(); if (s) report(askFactChange(host, s, what, triggerEl)); },
    onEditForm: form => { const s = getSummary?.(); if (s) report(askTicketForm(host, s, form)); },
    onNewTicket: (projectId, epicId = null) => report(askNewTicket(host, {projectId, epicId})),
    onNextStepAction: (step, triggerEl) => {
      const s = getSummary?.();
      if (!s) return false;
      const result = dispatchEditNextStep(host, s, step, triggerEl);
      if (result.handled) report(result.promise);
      return result.handled;
    },
  };
}
