import {button, el} from "./dom.js";
import {storageView} from "./workspace-admin-storage-view.js";

/** Installation or project Storage. All authority, confirmations and recovery stay in the Mac desk. */
export function mountAdmin(root, port) {
  const status = el("p", {className: "status", attrs: {role: "status", "aria-atomic": "true"}});
  const body = el("div", {on: {keydown: event => {
    if (event.repeat && ["Enter", " "].includes(event.key)) event.preventDefault();
  }}});
  root.replaceChildren(el("div", {className: "storage-admin"}, status, body));
  let active = true, busy = false, snapshot, writing;
  const queued = new Map();

  function lock(value) {
    busy = value;
    body.inert = value;
    body.setAttribute("aria-busy", String(value));
  }

  function fail() {
    if (!active) return;
    snapshot = null;
    queued.clear();
    lock(false);
    status.textContent = "Storage unavailable. Use Native to continue.";
    body.replaceChildren();
    if (port?.area === "storage") body.append(button("Reload storage", read));
  }

  function render(next, focus) {
    if (!active) return;
    if (!next?.version || !next.display || !next.drafts || !Array.isArray(next.proposals)) return fail();
    const previous = snapshot;
    snapshot = {...next};
    const displayed = snapshot;
    queued.clear();
    const current = () => active && !busy && displayed === snapshot;
    body.replaceChildren(...storageView({snapshot, change: (name, values) => {
      if (current()) change(name, values);
    }, propose: name => {
      if (current() && next.proposals.includes(name)) void request(name);
    }, select: (name, ref) => {
      if (current()) void request(name, {ref});
    }}));
    lock(false);
    status.textContent = next.message || "";
    status.dataset.state = next.status;
    if (focus) {
      const same = previous?.display.title === next.display.title &&
        [...body.querySelectorAll("[data-key]")].find(node => node.dataset.key === focus);
      (same || body.querySelector("h1"))?.focus();
    }
  }

  async function read() {
    if (!active || busy) return;
    if (port?.area !== "storage") return fail();
    lock(true);
    status.textContent = "Loading storage…";
    try { render(await port.read()); } catch { fail(); }
  }

  // Edits keep their input and caret while the native desk saves. Only one
  // version is in flight. A refused save cancels any waiting explicit press.
  function change(name, values) {
    queued.set(name, values);
    writing ??= flush().finally(() => { writing = null; });
  }

  async function flush() {
    try {
      while (active && queued.size) {
        const [name, values] = queued.entries().next().value;
        queued.delete(name);
        status.textContent = "Saving draft…";
        const saved = await port.draft(snapshot.version, name, values);
        if (!active) return false;
        if (saved.status !== "saved" || !saved.version || saved.display.title !== snapshot.display.title) {
          render(saved, "storage-title");
          return false;
        }
        // The desktop keeps the same controls for edits within one form.
        snapshot.version = saved.version;
        snapshot.proposals = saved.proposals;
        status.textContent = saved.message || "Draft saved.";
      }
      return active;
    } catch { fail(); return false; }
  }

  async function request(name, values) {
    lock(true);
    try {
      if (writing && !await writing) return;
      if (!active) return;
      status.textContent = "Working…";
      const {version, proposals, drafts} = snapshot;
      if (values ? !drafts[name]?.ref : !proposals.includes(name)) return fail();
      const result = values ? await port.draft(version, name, values) : await port.propose(version, name);
      render(result, name);
    } catch { fail(); }
  }

  void read();
  return {destroy() {
    active = false;
    snapshot = null;
    queued.clear();
    body.replaceChildren();
    root.replaceChildren();
  }};
}
