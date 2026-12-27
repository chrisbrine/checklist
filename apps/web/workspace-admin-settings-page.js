import {button, el, note} from "./dom.js";
import {settingsView} from "./workspace-admin-settings-form.js";

const messages = {
  stale: "Settings changed. Review the latest version before continuing.",
  pending: "Waiting for the result. Check again before making another change.",
  cancelled: "Cancelled.", refused: "The change wasn’t made. Review the settings and try again.",
};

function focused(root) {
  const control = document.activeElement;
  if (!root.contains(control) || !control.dataset.key) return null;
  return {key: control.dataset.key, start: control.selectionStart, end: control.selectionEnd};
}

function restore(root, focus) {
  if (!focus) return;
  const node = [...root.querySelectorAll("[data-key]")].find(item => item.dataset.key === focus.key);
  if (!node) return root.querySelector("h1")?.focus();
  node.focus({preventScroll: true});
  if (focus.start != null) node.setSelectionRange(focus.start, focus.end);
}

function stillOffered(snapshot, name) {
  const {sections, groups} = snapshot.display;
  const shown = [...sections, ...groups.flatMap(group => group.actions ?? [])];
  return snapshot.proposals.includes(name) && shown.some(action => action.name === name);
}

/** A rejected call consumes the turn. Only a new read can restore controls. */
export function mountAdmin(root, port) {
  let active = true, inFlight = false, queued = null, timer, snapshot;
  const edits = new Map();
  const status = el("p", {className: "ps-status", attrs: {role: "status", "aria-atomic": "true"}});
  const content = el("div", {className: "ps-content"});
  root.replaceChildren(el("div", {className: "project-settings"}, status, content));

  function show() {
    const focus = focused(content);
    content.replaceChildren(settingsView(snapshot, change, press));
    status.textContent = snapshot.message || messages[snapshot.status] || "";
    status.dataset.state = snapshot.status;
    restore(content, focus);
  }

  function unavailable() {
    snapshot = null;
    edits.clear();
    queued = null;
    status.textContent = "";
    content.replaceChildren(note("Settings are unavailable. Switch to Native or try again."),
      button("Try again", read));
  }

  async function read() {
    if (!active || inFlight) return;
    inFlight = true;
    content.replaceChildren(note("Loading settings…"));
    try {
      if (port?.area !== "settings") throw Error();
      const next = await port.read();
      if (active) { snapshot = next; show(); }
    } catch { if (active) unavailable(); }
    finally { inFlight = false; }
  }

  function change(name, readValues) {
    if (!active || queued) return;
    edits.set(name, readValues);
    clearTimeout(timer);
    timer = setTimeout(flush, 300);
  }

  function press(name) {
    if (!active || queued || !snapshot || !stillOffered(snapshot, name)) return;
    clearTimeout(timer);
    queued = name;
    content.setAttribute("aria-busy", "true");
    content.querySelectorAll("input, select, textarea").forEach(field => { field.disabled = true; });
    void flush();
  }

  async function saveDrafts() {
    // A keystroke during a round trip replaces the reader for that group. Don't paint
    // an older response over the caret or commit before the newest edit reaches the desk.
    while (edits.size && active) {
      const [name, reader] = edits.entries().next().value;
      const values = reader();
      if (!values) return false;
      if (!Object.hasOwn(snapshot.drafts, name)) throw Error();
      const next = await port.draft(snapshot.version, name, values);
      if (!active) return false;
      snapshot = next;
      if (next.status !== "saved") {
        edits.clear();
        show();
        return false;
      }
      if (edits.get(name) === reader) edits.delete(name);
    }
    return active;
  }

  async function flush() {
    if (!active || inFlight || (!queued && !edits.size)) return;
    inFlight = true;
    try {
      if (!await saveDrafts() || !active) return;
      if (queued && stillOffered(snapshot, queued)) {
        status.textContent = "Checking settings…";
        const next = await port.propose(snapshot.version, queued);
        if (!active) return;
        snapshot = next;
      }
      show();
    } catch { if (active) unavailable(); }
    finally {
      inFlight = false;
      queued = null;
      content.removeAttribute("aria-busy");
      content.querySelectorAll(":disabled").forEach(field => { field.disabled = false; });
    }
  }

  void read();
  return {destroy() {
    active = false;
    clearTimeout(timer);
    edits.clear();
    queued = snapshot = null;
    root.replaceChildren();
  }};
}
