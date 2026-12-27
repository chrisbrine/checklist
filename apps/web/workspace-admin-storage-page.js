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
export function mountAdmin(root, port) {
  const status = el("p", {className: "status", attrs: {role: "status", "aria-atomic": "true"}});
  const body = el("div", {on: {keydown: event => {
    if (event.repeat && ["Enter", " "].includes(event.key)) event.preventDefault();
  }}});
  root.replaceChildren(el("div", {className: "storage-admin"}, status, body));
  let active = true, busy = false, snapshot, writing, paint = 0;
  const queued = new Map(), local = new Map();

  function lock(value) {
    busy = value;
    body.inert = value;
    body.setAttribute("aria-busy", String(value));
  }

  function fail() {
    if (!active) return;
    snapshot = null;
    paint++;
    queued.clear();
    local.clear();
    lock(false);
    status.textContent = "Storage unavailable. Use Native to continue.";
    body.replaceChildren();
    if (port?.area === "storage") body.append(button("Reload storage", read));
  }

  function recoverFields(next, old, recover) {
    if (!recover || old?.scope !== next.display.scope || old?.title !== next.display.title) local.clear();
    for (const name of local.keys()) {
      if (!next.drafts[name] || !next.display.groups.some(g => g.editor === name)) local.delete(name);
    }
  }

  function announce(next, recover) {
    status.textContent = next.message || notices[next.status] || "";
    if (recover && next.status === "saved") status.textContent = "Storage changed. Review before continuing.";
    if (local.size) status.textContent += " Your edits are still here. Edit a field to save the draft again.";
    status.dataset.state = next.status;
  }

  function render(next, focus, recover = false) {
    if (!active) return;
    if (!next?.version || !next.display || !next.drafts || !Array.isArray(next.proposals)) return fail();
    const old = snapshot?.display;
    snapshot = next;
    queued.clear();
    recoverFields(next, old, recover);
    const revision = ++paint;
    const current = () => active && !busy && revision === paint;
    body.replaceChildren(...storageView({snapshot, local, change: (name, values) => {
      if (current()) change(name, values);
    }, propose: name => {
      if (current() && snapshot.proposals.includes(name)) void request(name);
    }, select: (name, ref) => {
      if (current()) void request(name, {ref});
    }}));
    lock(false);
    announce(next, recover);
    restoreFocus(body, focus);
  }

  async function read() {
    if (!active || busy) return;
    if (port?.area !== "storage") return fail();
    lock(true);
    status.textContent = "Loading storage…";
    try { render(await port.read()); } catch { fail(); }
  }

  function change(name, values) {
    local.set(name, values);
    queued.delete(name);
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
        const saved = await port.draft(snapshot.version, name, values);
        if (!active) return false;
        const echoed = saved.display.groups.find(group => group.editor === name)?.values;
        if (saved.status === "saved" && same(values, echoed) && local.get(name) === values) local.delete(name);
        if (!unchanged(snapshot, saved, name, values)) {
          render(saved, focusState(body) ?? {key: name + "-" + Object.keys(values)[0]}, true);
          return false;
        }
        snapshot = saved;
        status.dataset.state = saved.status;
        status.textContent = saved.message || notices.saved;
      }
      if (local.size) status.textContent = "Fix the unsaved fields before continuing.";
      return active;
    } catch { fail(); return false; }
  }

  async function request(name, values) {
    lock(true);
    try {
      if (writing && !await writing) return;
      if (!active) return;
      if (local.size) {
        lock(false);
        status.textContent = "Edit the unsaved fields before continuing.";
        return;
      }
      status.textContent = "Working…";
      const {version, proposals, drafts} = snapshot;
      if (values ? !drafts[name]?.ref : !proposals.includes(name)) return fail();
      const result = values ? await port.draft(version, name, values) : await port.propose(version, name);
      render(result, {key: result.display.title === snapshot.display.title ? name : "storage-title"});
    } catch { fail(); }
  }

  void read();
  return {destroy() {
    active = false;
    snapshot = null;
    queued.clear();
    local.clear();
    body.replaceChildren();
    root.replaceChildren();
  }};
}
