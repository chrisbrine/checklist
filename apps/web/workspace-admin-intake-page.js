import {button, el, note} from "./dom.js";
import {
  adminNotice, captureAdminFocus, deepEqual, findByKey, isValidAdminPort,
  readBoundedFormDraft, recoveryField, restoreAdminFocus,
} from "./workspace-admin-controller.js";
import {renderIntake} from "./workspace-admin-intake-view.js";

const submit = {round: "create_round", item: "create_item", links: "search", starter: "enable_starter", type: "save_type", plan: "include"};
const defaults = {
  refused: "Draft refused. Check the values and try again.", stale: "The selection changed. Check the current values.",
  pending: "Waiting for a receipt.", cancelled: "Cancelled.", recorded: "Recorded.",
};

function echoed(previous, values, next) {
  const fields = {...previous.display.fields, ...values};
  return next.status === "saved" && deepEqual(previous.proposals, next.proposals)
    && deepEqual(previous.drafts, next.drafts) && deepEqual({...previous.display, fields}, next.display);
}

function target({scope, section, typeName, roundName, choices, rows}) {
  const selected = Object.fromEntries(Object.entries(choices).map(([name, options]) => [name, options.find(c => c.selected)]));
  return {scope, section, typeName, roundName, selected, row: rows.find(value => value.selected)?.ref};
}

const editor = display => (typeof display.scope === "string" && display.scope ? {scope: display.scope, section: display.section} : target(display));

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

export const ownerSections = {
  media_type_list: "Review types", media_intake_preview: "Import items",
};

export function mountAdmin(root, port, resume) {
  const desk = el("section", {className: "intake-desk", attrs: {"aria-label": "Media setup and intake"}});
  const status = el("p", {attrs: {role: "status"}}), content = el("div");
  desk.append(status, content);
  root.replaceChildren(desk);
  let active = true, snapshot, busy = false, saving, timer, dirty, sending;
  const changed = new Set(), available = isValidAdminPort(port, "intake");

  function paint(next, focus = null) {
    if (!active) return;
    const prior = snapshot?.display.section;
    snapshot = next; dirty = null; changed.clear(); clearTimeout(timer);
    const current = () => active && content.firstChild === view;
    const view = renderIntake({...next, edit: e => current() && edit(e), enter: e => current() && enter(e),
      act: name => current() && perform(name), select: (name, ref) => current() && perform(name, ref)});
    content.replaceChildren(view);
    status.textContent = adminNotice(next, defaults);
    status.setAttribute("role", ["refused", "stale"].includes(next.status) ? "alert" : "status");
    if (focus) ((prior === next.display.section && findByKey(view, focus)) || view.querySelector("h1")).focus();
  }

  function failed() {
    if (!active) return;
    snapshot = dirty = resume = null; clearTimeout(timer);
    content.replaceChildren(note("Check your connection and reopen Media setup.", "quiet"));
    status.setAttribute("role", "alert"); status.textContent = "Media setup is unavailable.";
    if (available) content.append(button("Read again", load));
  }

  function working(value) { busy = value; desk.setAttribute("aria-busy", String(value)); content.inert = value; }

  function suspend() {
    if (!snapshot) return resume;
    const name = dirty || sending;
    if (!name) return;
    return {name, target: editor(snapshot.display), limits: snapshot.drafts[name], edits: typing(content, name).filter(e => changed.has(e.key))};
  }

  function loaded(next) {
    const saved = resume; resume = undefined; paint(next);
    if (!saved || !deepEqual(saved.limits, next.drafts[saved.name]) || !deepEqual(saved.target, editor(next.display))) return;
    restoreTyping(content, saved.edits);
    saved.edits.forEach(e => changed.add(e.key));
    dirty = saved.name; status.textContent += " Review your unsaved edits before continuing.";
  }

  async function load() {
    if (!available) return failed();
    if (!active || busy) return;
    working(true); status.textContent = "Loading media setup…";
    try { const next = await port.read(); working(false); if (active) loaded(next); }
    catch { working(false); failed(); }
  }

  function edit(event) {
    const name = event.target.dataset.draft;
    if (!name || !snapshot?.drafts[name] || !active || busy) return;
    event.target.setCustomValidity(""); event.target.removeAttribute("aria-invalid");
    changed.add(event.target.dataset.key); schedule(name);
  }

  function schedule(name) { dirty = name; clearTimeout(timer); timer = setTimeout(() => void flush(), 250); }

  async function save() {
    const name = dirty, values = readBoundedFormDraft(content, name, snapshot.drafts[name]);
    if (!values) { status.textContent = "Shorten this draft to save it on the Mac."; return false; }
    dirty = null; sending = name;
    const next = await port.draft(snapshot.version, name, values);
    sending = null;
    if (!active) return false;
    if (echoed(snapshot, values, next)) {
      if (!dirty) changed.clear();
      snapshot = next; status.textContent = next.message; status.setAttribute("role", "status");
      return true;
    }
    reconcile(next, name);
    return false;
  }

  function reconcile(next, name) {
    const edits = typing(content, name), pending = [...changed];
    const same = deepEqual(target(snapshot.display), target(next.display)) && deepEqual(snapshot.drafts[name], next.drafts[name]);
    const unsaved = dirty || next.status !== "saved";
    paint(next, document.activeElement?.dataset.key);
    if (!status.textContent) status.textContent = "The details changed. Check them before continuing.";
    if (same && unsaved) {
      pending.forEach(key => changed.add(key)); restoreTyping(content, edits);
      if (next.status === "saved") schedule(name); else dirty = name;
    } else if (unsaved) {
      const text = edits.map(e => e.value).filter(Boolean).join("\n");
      if (text) content.append(recoveryField("Unsaved text from the previous selection", text));
    } else if (same) {
      const orig = edits.find(e => e.focused), input = document.activeElement;
      if (orig?.from != null && input.dataset.key === orig.key) input.setSelectionRange(orig.from, orig.to);
    }
  }

  async function flush() {
    try {
      while (active && (dirty || saving)) { saving ??= save().finally(() => { saving = null; }); if (!await saving) return false; }
      return active && Boolean(snapshot);
    } catch { failed(); return false; }
  }

  const send = (name, ref) => (ref !== undefined ? (snapshot.drafts[name] ? port.draft(snapshot.version, name, {ref}) : snapshot)
    : (snapshot.proposals.includes(name) ? port.propose(snapshot.version, name) : snapshot));

  async function perform(name, ref) {
    if (busy || !active || !snapshot) return;
    if (ref !== undefined ? !snapshot.drafts[name] : !snapshot.proposals.includes(name)) return;
    const remembered = captureAdminFocus(content, {extra: {target: target(snapshot.display)}});
    clearTimeout(timer); working(true);
    try {
      if (!await flush()) {
        working(false);
        const allow = Boolean(snapshot?.display && remembered && deepEqual(remembered.target, target(snapshot.display)));
        restoreAdminFocus(content, remembered, {invalidFirst: true, allow});
        return;
      }
      status.textContent = "Checking with the Mac…";
      const next = await send(name, ref);
      working(false); paint(next, name === "select_row" ? "row-" + ref : name);
    } catch { failed(); } finally { working(false); }
  }

  function enter(event) {
    if (event.key !== "Enter" || event.isComposing || event.repeat || event.target.tagName !== "INPUT") return;
    const name = submit[snapshot.display.section];
    if (name && snapshot.proposals.includes(name)) { event.preventDefault(); void perform(name); }
  }

  void load();
  return {suspend, destroy() {
    active = false; changed.clear(); clearTimeout(timer);
    snapshot = dirty = resume = sending = null;
    content.replaceChildren(); status.textContent = ""; desk.remove();
  }};
}
