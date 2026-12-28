import {button, el, note} from "./dom.js";
import {renderIntake} from "./workspace-admin-intake-view.js";

const size = text => new TextEncoder().encode(text).length;
const submit = {round: "create_round", item: "create_item", links: "search", starter: "enable_starter",
  type: "save_type", plan: "include"};

function readDraft(view, name, limits) {
  const values = {};
  for (const field of view.querySelectorAll("[data-draft]")) {
    if (field.dataset.draft !== name) continue;
    const key = field.dataset.field;
    const value = field.type === "checkbox" ? String(field.checked) : field.value;
    if (size(value) > limits[key]) {
      field.setCustomValidity("Shorten this value before continuing.");
      field.setAttribute("aria-invalid", "true");
      return;
    }
    values[key] = value;
  }
  if (Object.keys(values).length !== Object.keys(limits).length || size(JSON.stringify(values)) > 65536) return;
  return values;
}

const defaults = {
  refused: "Draft refused. Check the values and try again.", stale: "The selection changed. Check the current values.",
  pending: "Waiting for a receipt.", cancelled: "Cancelled.", recorded: "Recorded.",
};

// Ignore object key order, including the order of Swift dictionary fields.
function equivalent(a, b) {
  if (a === b) return true;
  if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
  return Object.keys(a).length === Object.keys(b).length && Object.keys(a).every(k => Object.hasOwn(b, k) && equivalent(a[k], b[k]));
}

function echoed(previous, values, next) {
  const fields = {...previous.display.fields, ...values};
  return next.status === "saved" && equivalent(previous.proposals, next.proposals) &&
    equivalent(previous.drafts, next.drafts) && equivalent({...previous.display, fields}, next.display);
}

function target({scope, section, typeName, roundName, choices, rows}) {
  const selected = Object.fromEntries(Object.entries(choices).map(([name, options]) =>
    [name, options.find(choice => choice.selected)]));
  return {scope, section, typeName, roundName, selected, row: rows.find(value => value.selected)?.ref};
}

// The desk compares native selections and remints their action refs on read.
// Older desks without this identity must still match the exact handles.
function editor(display) {
  const {scope, section} = display;
  return typeof scope === "string" && scope ? {scope, section} : target(display);
}

function typing(content, name) {
  return [...content.querySelectorAll("[data-draft]")].filter(input => input.dataset.draft === name).map(input => ({
    key: input.dataset.key, value: input.value, checked: input.checked, from: input.selectionStart, to: input.selectionEnd,
    direction: input.selectionDirection, focused: input === document.activeElement,
  }));
}

function restoreTyping(content, edits) {
  for (const edit of edits) {
    const input = content.querySelector('[data-key="' + edit.key + '"]');
    if (!input) continue;
    input.value = edit.value;
    if (input.type === "checkbox") input.checked = edit.checked;
    if (edit.focused) input.focus({preventScroll: true});
    if (edit.from != null) input.setSelectionRange(edit.from, edit.to, edit.direction);
  }
}

// Making the form inert can move keyboard focus to the document before
// the outstanding save returns. Capture the selection before that happens.
function rememberFocus(content, display) {
  const field = document.activeElement;
  if (!content.contains(field)) return;
  return {key: field.dataset.key, from: field.selectionStart, to: field.selectionEnd,
    direction: field.selectionDirection, target: target(display)};
}

function resumeFocus(content, remembered, display) {
  const invalid = content.querySelector('[aria-invalid="true"]');
  if (invalid) return invalid.focus();
  if (!remembered || !display) return;
  const same = equivalent(remembered.target, target(display));
  const field = same && [...content.querySelectorAll("[data-key]")].find(node => node.dataset.key === remembered.key);
  if (!field) return content.querySelector("h1")?.focus();
  field.focus({preventScroll: true});
  if (remembered.from != null) field.setSelectionRange(remembered.from, remembered.to, remembered.direction);
}

// One in-flight port call per page, including autosaves. Edits made during
// a save stay in the editor and are flushed before the next user action.
export function mountAdmin(root, port, resume) {
  const desk = el("section", {className: "intake-desk", attrs: {"aria-label": "Media setup and intake"}});
  const status = el("p", {attrs: {role: "status"}});
  const content = el("div");
  desk.append(status, content);
  root.replaceChildren(desk);
  let active = true, snapshot, busy = false, saving, timer, dirty, sending;
  const changed = new Set();
  const available = port?.area === "intake" && ["read", "draft", "propose"].every(key => typeof port[key] === "function");

  function paint(next, focus = null) {
    if (!active) return;
    const prior = snapshot?.display.section;
    snapshot = next;
    dirty = null;
    changed.clear();
    clearTimeout(timer);
    const current = () => active && content.firstChild === view;
    const view = renderIntake({...next, edit: e => current() && edit(e), enter: e => current() && enter(e),
      act: name => current() && perform(name), select: (name, ref) => current() && perform(name, ref)});
    content.replaceChildren(view);
    status.textContent = next.message || defaults[next.status] || "";
    status.setAttribute("role", ["refused", "stale"].includes(next.status) ? "alert" : "status");
    if (focus) {
      const same = prior === next.display.section && [...view.querySelectorAll("[data-key]")].find(node => node.dataset.key === focus);
      (same || view.querySelector("h1")).focus();
    }
  }

  function failed() {
    if (!active) return;
    snapshot = dirty = resume = null;
    clearTimeout(timer);
    content.replaceChildren(note("Check your connection and reopen Media setup.", "quiet"));
    status.setAttribute("role", "alert");
    status.textContent = "Media setup is unavailable.";
    if (available) content.append(button("Read again", load));
  }

  function working(value) {
    busy = value;
    desk.setAttribute("aria-busy", String(value));
    content.inert = value;
  }

  function suspend() {
    if (!snapshot) return resume;
    const name = dirty || sending;
    if (!name) return;
    const edits = typing(content, name).filter(edit => changed.has(edit.key));
    return {name, target: editor(snapshot.display), limits: snapshot.drafts[name], edits};
  }

  function loaded(next) {
    const saved = resume;
    resume = undefined;
    paint(next);
    if (!saved || !equivalent(saved.limits, next.drafts[saved.name]) ||
        !equivalent(saved.target, editor(next.display))) return;
    restoreTyping(content, saved.edits);
    saved.edits.forEach(edit => changed.add(edit.key));
    dirty = saved.name;
    status.textContent += " Review your unsaved edits before continuing.";
  }

  async function load() {
    if (!available) return failed();
    if (!active || busy) return;
    working(true);
    status.textContent = "Loading media setup…";
    try {
      const next = await port.read();
      working(false);
      if (active) loaded(next);
    } catch { working(false); failed(); }
  }

  function edit(event) {
    const name = event.target.dataset.draft;
    if (!name || !snapshot?.drafts[name] || !active || busy) return;
    event.target.setCustomValidity("");
    event.target.removeAttribute("aria-invalid");
    changed.add(event.target.dataset.key);
    schedule(name);
  }

  function schedule(name) {
    dirty = name;
    clearTimeout(timer);
    timer = setTimeout(() => void flush(), 250);
  }

  async function save() {
    const name = dirty;
    const values = readDraft(content, name, snapshot.drafts[name]);
    if (!values) {
      status.textContent = "Shorten this draft to save it on the Mac.";
      return false;
    }
    dirty = null;
    sending = name;
    const next = await port.draft(snapshot.version, name, values);
    sending = null;
    if (!active) return false;
    if (echoed(snapshot, values, next)) {
      if (!dirty) changed.clear();
      snapshot = next;
      status.textContent = next.message;
      status.setAttribute("role", "status");
      return true;
    }
    reconcile(next, name);
    return false;
  }

  function reconcile(next, name) {
    const edits = typing(content, name);
    const pending = [...changed];
    const same = equivalent(target(snapshot.display), target(next.display)) &&
      equivalent(snapshot.drafts[name], next.drafts[name]);
    const unsaved = dirty || next.status !== "saved";
    const focused = document.activeElement?.dataset.key;
    paint(next, focused);
    if (!status.textContent) status.textContent = "The details changed. Check them before continuing.";
    if (same && unsaved) {
      pending.forEach(key => changed.add(key));
      restoreTyping(content, edits);
      if (next.status === "saved") schedule(name);
      else dirty = name;
    } else if (unsaved) {
      const text = edits.map(edit => edit.value).filter(Boolean).join("\n");
      if (text) content.append(el("label", {className: "field"}, "Unsaved text from the previous selection",
        el("textarea", {text, attrs: {readonly: true}})));
    } else if (same) {
      const original = edits.find(edit => edit.focused);
      const input = document.activeElement;
      if (original?.from != null && input.dataset.key === original.key) input.setSelectionRange(original.from, original.to);
    }
  }

  async function flush() {
    try {
      while (active && (dirty || saving)) {
        saving ??= save().finally(() => { saving = null; });
        if (!await saving) return false;
      }
      return active && Boolean(snapshot);
    } catch { failed(); return false; }
  }

  function send(name, ref) {
    if (ref !== undefined) return snapshot.drafts[name] ? port.draft(snapshot.version, name, {ref}) : snapshot;
    return snapshot.proposals.includes(name) ? port.propose(snapshot.version, name) : snapshot;
  }

  async function perform(name, ref) {
    if (busy || !active || !snapshot) return;
    const selection = ref !== undefined;
    if (selection ? !snapshot.drafts[name] : !snapshot.proposals.includes(name)) return;
    const remembered = rememberFocus(content, snapshot.display);
    clearTimeout(timer);
    working(true);
    try {
      if (!await flush()) {
        working(false);
        resumeFocus(content, remembered, snapshot?.display);
        return;
      }
      status.textContent = "Checking with the Mac…";
      const next = await send(name, ref);
      working(false);
      paint(next, name === "select_row" ? "row-" + ref : name);
    } catch { failed(); }
    finally { working(false); }
  }

  function enter(event) {
    if (event.key !== "Enter" || event.isComposing || event.repeat || event.target.tagName !== "INPUT") return;
    const name = submit[snapshot.display.section];
    if (name && snapshot.proposals.includes(name)) {
      event.preventDefault();
      void perform(name);
    }
  }

  void load();
  return {suspend, destroy() {
    active = false;
    changed.clear();
    clearTimeout(timer);
    snapshot = dirty = resume = sending = null;
    content.replaceChildren();
    status.textContent = "";
    desk.remove();
  }};
}
