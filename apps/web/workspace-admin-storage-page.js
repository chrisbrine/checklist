import {button, el} from "./dom.js";
import {storageView} from "./workspace-admin-storage-view.js";

const notices = {
  saved: "Draft saved.", stale: "Storage changed. Review the latest details.",
  refused: "The change was refused.", pending: "Waiting for the operation to finish.",
  cancelled: "Cancelled.", recorded: "Change recorded.",
};
const bytes = text => new TextEncoder().encode(text).length;

function same(left, right) {
  if (left === right) return true;
  if (!left || !right || typeof left !== "object" || typeof right !== "object") return false;
  const keys = Object.keys(left);
  return Array.isArray(left) === Array.isArray(right) && keys.length === Object.keys(right).length &&
    keys.every(key => Object.hasOwn(right, key) && same(left[key], right[key]));
}

// Only the acknowledged field values may change under an existing gesture.
// In particular the title is not a preview, selection or authority boundary.
function unchanged(before, after, name, values) {
  const groups = before.display.groups.map(group => group.editor === name ? {...group, values} : group);
  return after.status === "saved" && same(before.drafts, after.drafts) && same(before.proposals, after.proposals) &&
    same({...before.display, groups}, after.display);
}

const editorValues = (display, name) => display.groups.find(group => group.editor === name)?.values;
const amounts = ["threshold", "budget"];

// Keep only fields the user actually edited. A form sent over the bridge also
// contains untouched settings, which must always come from the latest reply.
function reconcile(local, before, next, sent) {
  if (!before?.scope || before.scope !== next.display.scope || before.title !== next.display.title) local.clear();
  for (const [name, draft] of local) {
    const current = editorValues(next.display, name), previous = editorValues(before, name);
    const accepted = ["ready", "saved"].includes(next.status) && sent?.name === name ? sent.values : null;
    reconcileFields(draft, current, previous, next.drafts[name], accepted);
    if (!Object.keys(draft.edits).length) local.delete(name);
  }
}

function reconcileAmount(draft, key, current, changed) {
  if (!amounts.includes(key) || draft.units[key] === current.unit) return false;
  // Even equal digits have different meanings. An explicit local unit
  // choice covers both amounts unless the amounts themselves changed.
  if (!draft.edits.unit || changed(key)) draft.conflicts.add(key);
  return true;
}

function reconcileSize(draft, key, current, changed) {
  if (key !== "unit") return reconcileAmount(draft, key, current, changed);
  // A unit edit applies to both numbers as displayed when the choice was
  // made. Seeing the same unit on another pair does not acknowledge it.
  if (amounts.every(name => current[name] === draft.sizes[name])) return false;
  if (!draft.conflicts.has(key) && !amounts.some(changed)) return false;
  draft.conflicts.add(key);
  return true;
}

function reconcileFields(draft, current, previous, limits, accepted) {
  const changed = key => current[key] !== accepted?.[key] && current[key] !== previous?.[key];
  for (const [key, value] of Object.entries(draft.edits)) {
    const offered = limits?.[key] && Object.hasOwn(current ?? {}, key);
    if (offered && reconcileSize(draft, key, current, changed)) continue;
    if (!offered || value === current[key]) {
      delete draft.edits[key];
      delete draft.units[key];
      if (key === "unit") delete draft.sizes;
      draft.conflicts.delete(key);
    } else if (changed(key)) {
      draft.conflicts.add(key);
    }
  }
}

function focusState(body) {
  const input = document.activeElement;
  if (!body.contains(input)) return null;
  return {key: input.dataset.key, start: input.selectionStart, end: input.selectionEnd};
}

function restoreFocus(body, focus) {
  if (!focus) return;
  const same = [...body.querySelectorAll("[data-key]")].find(node => node.dataset.key === focus.key);
  (same || body.querySelector("h1"))?.focus();
  if (same && focus.start != null) same.setSelectionRange(focus.start, focus.end);
}

/** Installation or project Storage. All authority, confirmations and recovery stay in the Mac desk. */
export function mountAdmin(root, port, resume) {
  const status = el("p", {className: "status", attrs: {role: "status", "aria-atomic": "true"}});
  const body = el("div", {on: {keydown: event => {
    if (event.repeat && ["Enter", " "].includes(event.key)) event.preventDefault();
  }}});
  root.replaceChildren(el("div", {className: "storage-admin"}, status, body));
  let active = true, busy = false, snapshot, writing, sending, paint = 0;
  const queued = new Map(), local = new Map();

  function lock(value) {
    busy = value;
    body.inert = value;
    body.setAttribute("aria-busy", String(value));
  }

  function fail() {
    if (!active) return;
    snapshot = resume = null;
    paint++;
    queued.clear();
    local.clear();
    lock(false);
    status.textContent = "Storage unavailable. Check your connection, then reload storage.";
    body.replaceChildren();
    if (port?.area === "storage") body.append(button("Reload storage", read));
  }

  function announce(next, recover) {
    status.textContent = next.message || notices[next.status] || "";
    if (recover && next.status === "saved") status.textContent = "Storage changed. Review before continuing.";
    if ([...local.values()].some(draft => draft.conflicts.size)) {
      const reason = next.status === "refused" ? notices.refused : "Storage changed.";
      status.textContent = (next.message || reason) + " Choose which edits to keep.";
    } else if (local.size) status.textContent += " Your edits are still here.";
    status.dataset.state = next.status;
  }

  function render(next, focus, before, sent) {
    if (!active) return;
    if (!next?.version || !next.display || !next.drafts || !Array.isArray(next.proposals)) return fail();
    if (before) reconcile(local, before, next, sent);
    else local.clear();
    snapshot = next;
    queued.clear();
    const revision = ++paint;
    const current = () => active && !busy && revision === paint;
    body.replaceChildren(...storageView({snapshot, local, change: (name, edits) => {
      if (current()) change(name, edits);
    }, propose: name => {
      if (current() && snapshot.proposals.includes(name)) void request(name);
    }, select: (name, ref) => {
      if (current()) void request(name, {ref});
    }}));
    lock(false);
    announce(next, Boolean(before));
    restoreFocus(body, focus);
  }

  function suspend() {
    if (!snapshot) return resume;
    if (!local.size || !snapshot.display.scope) return;
    return {before: snapshot.display, local: structuredClone(local), sending, focus: focusState(body)};
  }

  function loaded(next) {
    const saved = resume;
    resume = undefined;
    if (!saved || saved.before.scope !== next.display.scope || saved.before.title !== next.display.title) {
      return render(next);
    }
    for (const [name, draft] of saved.local) local.set(name, draft);
    render(next, saved.focus, saved.before, saved.sending);
  }

  async function read() {
    if (!active || busy) return;
    if (port?.area !== "storage") return fail();
    lock(true);
    status.textContent = "Loading storage…";
    try {
      const next = await port.read();
      if (active) loaded(next);
    } catch { fail(); }
  }

  function change(name, edits) {
    const draft = local.get(name) ?? {edits: {}, units: {}, conflicts: new Set()};
    const current = editorValues(snapshot.display, name);
    Object.assign(draft.edits, edits);
    if (edits.unit) draft.sizes = {};
    for (const key of amounts) {
      if (draft.sizes) draft.sizes[key] = draft.edits[key] ?? draft.sizes[key] ?? current[key];
      if (key in edits || (edits.unit && key in draft.edits)) draft.units[key] = draft.edits.unit ?? current.unit;
    }
    for (const key of Object.keys(edits)) draft.conflicts.delete(key);
    local.set(name, draft);
    queueDraft(name, draft);
  }

  function queueDraft(name, draft) {
    queued.delete(name);
    if (draft.conflicts.size) {
      status.textContent = "Review the conflicting edits before saving.";
      return;
    }
    const values = {...editorValues(snapshot.display, name), ...draft.edits};
    const limits = snapshot.drafts[name];
    if (Object.keys(values).some(key => bytes(values[key]) > limits[key]) || bytes(JSON.stringify(values)) > 65536) {
      status.textContent = "This value is too long. Use fewer digits.";
      status.dataset.state = "refused";
      return;
    }
    queued.set(name, values);
    writing ??= flush().finally(() => { writing = null; });
  }

  // A saved draft may change any part of the displayed authorization.
  // Never reissue edits or proposals after a refusal or a changed target.
  async function flush() {
    try {
      while (active && queued.size) {
        const [name, values] = queued.entries().next().value;
        queued.delete(name);
        status.textContent = "Saving draft…";
        const sent = {name, values};
        sending = sent;
        const saved = await port.draft(snapshot.version, name, values);
        sending = null;
        if (!active) return false;
        if (!unchanged(snapshot, saved, name, values)) {
          render(saved, focusState(body) ?? {key: name + "-" + Object.keys(values)[0]}, snapshot.display, sent);
          return false;
        }
        reconcile(local, snapshot.display, saved, sent);
        snapshot = saved;
        status.dataset.state = saved.status;
        status.textContent = saved.message || notices.saved;
      }
      if (local.size) status.textContent = "Fix the unsaved fields before continuing.";
      return active;
    } catch { fail(); return false; }
  }

  function prepareSave(name) {
    const editor = name.replace(/^save_/, "edit_");
    if (!writing && name.startsWith("save_") && local.has(editor)) queueDraft(editor, local.get(editor));
    return editor;
  }

  async function send(name, values) {
    const {version, proposals, drafts, display} = snapshot;
    if (values ? !drafts[name]?.ref : !proposals.includes(name)) return fail();
    const result = values ? await port.draft(version, name, values) : await port.propose(version, name);
    const key = result.display.title === display.title ? name : "storage-title";
    render(result, {key}, name === "refresh" ? display : null);
  }

  async function request(name, values) {
    lock(true);
    try {
      const editor = prepareSave(name);
      if (writing && !await writing) return;
      if (!active) return;
      if (local.size && name !== "refresh") {
        lock(false);
        if (!local.has(editor)) status.textContent = "Review and save your edits before continuing.";
        return;
      }
      status.textContent = "Working…";
      await send(name, values);
    } catch { fail(); }
  }

  void read();
  return {suspend, destroy() {
    active = false;
    snapshot = resume = sending = null;
    queued.clear();
    local.clear();
    body.replaceChildren();
    root.replaceChildren();
  }};
}
