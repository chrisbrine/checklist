import {roundOptions} from "./workspace-admin-rounds-controls.js";

// A field may remain in edit_round after the action that uses it disappears.
const offers = {
  mode: "preview_group", group: "preview_group", filter: "preview_group", items: "preview_group",
  decision: "preview_group", note: "preview_group", operation: "load_operation",
  direction: "approve_direction", context_reason: "keep_context",
  successors: "create_successor", carry: "create_successor", title: "create_successor",
  epic: "preview_rework", rework: "preview_rework",
  query: "find_tickets", ticket: "find_tickets", item: "find_tickets",
};
const references = {item: "items", group: "groups", epic: "epics", ticket: "tickets"};
const collections = new Set(["items", "successors", "carry", "rework"]);
const list = value => value ? value.split(",") : [];

// Navigation saves the whole form but the new page only displays a slice.
// An off-page ref is authorized only by this field of the fresh native form.
function selection(display, name, value) {
  const allowed = new Set(list(display.fields[name]));
  for (const row of display.items ?? []) {
    if ((name === "carry" && !row.canCarry) || (name === "rework" && !row.canRework)) allowed.delete(row.ref);
    else allowed.add(row.ref);
  }
  return [...new Set(list(value))].filter(ref => allowed.has(ref)).join(",");
}

function recoverField(display, changes, name, value) {
  if (collections.has(name)) changes[name] = selection(display, name, value);
  else if (references[name]) {
    const rows = display[references[name]] ?? [];
    if (!value || rows.some(row => row.ref === value)) changes[name] = value;
  } else if (!roundOptions[name] || Object.hasOwn(roundOptions[name], value) || !value) changes[name] = value;
}

function dependents(display, changes, saved) {
  const {fields} = display;
  if ("successors" in changes || "carry" in changes) {
    const successors = new Set(list(changes.successors ?? fields.successors));
    const carry = changes.carry ?? selection(display, "carry", fields.carry);
    changes.carry = list(carry).filter(ref => successors.has(ref)).join(",");
  }
  const query = fields.query ?? "";
  if ("query" in changes && changes.query !== query) changes.ticket = "";
  if (changes.ticket && (saved.query !== query || (saved.changes.item && !changes.item))) changes.ticket = "";
}

function offered(fresh, name) {
  if (!fresh.drafts.edit_round?.[name]) return false;
  if (name === "reason") return fresh.proposals.some(action => ["cancel_round", "delete_round"].includes(action));
  return fresh.drafts[offers[name]] || fresh.proposals.includes(offers[name]);
}

export function rememberRound(body, display, section, changes) {
  if (!display.target) return;
  const active = document.activeElement;
  const focus = body.contains(active) && active.matches("input, select, textarea") ? {
    key: active.dataset.key, start: active.selectionStart, end: active.selectionEnd, direction: active.selectionDirection,
  } : null;
  return {target: display.target, scope: display.scope, section, changes, focus, query: display.fields?.query ?? "",
    scroll: body.querySelector(".round-items")?.scrollTop, linksOpen: body.querySelector("details[data-links]")?.open};
}

function sameEditor(saved, fresh) {
  const {display} = fresh;
  return saved && saved.target === display.target && saved.scope === display.scope && fresh.drafts.edit_round &&
    !display.preview?.length && !display.receipts?.length && !fresh.proposals.includes("check_receipt");
}

// Never bring a selection into a different visit, a preview or a receipt.
// Only use handles still offered by the new read, even for identical titles.
export function recoverRound(saved, fresh) {
  if (!sameEditor(saved, fresh)) return;
  const {display} = fresh;
  const changes = {};
  for (const [name, value] of Object.entries(saved.changes)) {
    if (offered(fresh, name)) recoverField(display, changes, name, value);
  }
  dependents(display, changes, saved);
  return {...saved, changes};
}

export function resumeRoundFocus(body, saved) {
  if (!saved) return;
  const list = body.querySelector(".round-items");
  if (list) list.scrollTop = saved.scroll ?? 0;
  const {focus} = saved;
  if (!focus) return;
  const field = [...body.querySelectorAll("input, select, textarea")].find(node => node.dataset.key === focus.key);
  if (!field) return body.querySelector("h1")?.focus();
  field.focus();
  if (focus.start != null) field.setSelectionRange(focus.start, focus.end, focus.direction);
}
