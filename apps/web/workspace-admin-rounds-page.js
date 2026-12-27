import {button, el, heading, note} from "./dom.js";
import {roundBody} from "./workspace-admin-rounds-controls.js";

const initial = {mode: "items", group: "", filter: "", items: "", decision: "needs_look", note: "", operation: "",
  successors: "", carry: "", title: "", epic: "", rework: "", direction: "", reason: "", ticket: "", item: "", query: ""};
const editFirst = new Set(["approve_direction", "keep_context", "migrate_context", "create_successor",
  "link_ticket", "clear_link", "cancel_round", "delete_round"]);
const empty = {items: [], groups: [], epics: [], tickets: [], preview: [], context: [], links: [], receipts: [], blockers: []};
const notices = {pending: "Waiting for a receipt.", stale: "This round changed. Review it again.",
  cancelled: "Cancelled.", recorded: "Recorded.", refused: "This action is unavailable.", saved: "Draft saved."};

function draftFields(limits, values) {
  const result = {};
  for (const [name, size] of Object.entries(limits)) {
    if (typeof values[name] !== "string" || new TextEncoder().encode(values[name]).length > size) return null;
    result[name] = values[name];
  }
  return new TextEncoder().encode(JSON.stringify(result)).length <= 65536 ? result : null;
}

// The host issues one version per read or edit. No proposal is ever retried on failure.
export function mountAdmin(root, port) {
  let closed = false, busy = false, edited = false, snapshot, fields, section, message;
  const notice = el("p", {className: "round-notice", attrs: {role: "status", tabindex: -1}});
  const body = el("section", {className: "round-body"});
  const frame = el("div", {className: "admin-rounds"}, notice, body);
  root.replaceChildren(frame);
  const checks = new Map();
  const has = name => Object.hasOwn(snapshot.drafts, name) || snapshot.proposals.includes(name);
  const read = () => run(() => port.read(), "Loading round…");

  function failed() {
    checks.clear();
    snapshot = fields = section = null;
    notice.textContent = "Round unavailable. Check again or switch to Native.";
    body.replaceChildren(button("Check again", read));
    notice.focus();
  }

  function paint(key) {
    checks.clear();
    const display = {...empty, ...snapshot.display};
    const scroll = body.querySelector(".round-items")?.scrollTop ?? 0;
    const ctx = {display, fields, has, section, update, action, draft, go(target) {
      section = target;
      paint("nav-" + target);
    }};
    const title = el("header", {}, heading(1, display.title || "Media round"),
      el("span", {className: "round-state", text: display.state}), button("Refresh", read, {data: {key: "refresh"}}));
    body.replaceChildren(title, ...roundBody(ctx).filter(Boolean));
    const list = body.querySelector(".round-items");
    if (list && key) list.scrollTop = scroll;
    notice.textContent = message;
    if (!key) return;
    const next = [...body.querySelectorAll("[data-key]")].find(node => node.dataset.key === key);
    (next ?? body.querySelector("h1")).focus();
  }

  function install(fresh, key) {
    if (!fresh?.version || !fresh.display || !fresh.drafts || !Array.isArray(fresh.proposals)) return failed();
    edited = false;
    snapshot = fresh;
    fields = {...initial, ...fresh.display.fields};
    section = fresh.display.section || section;
    message = fresh.message || notices[fresh.status] || "";
    body.inert = false;
    paint(key);
  }

  async function run(work, progress) {
    if (closed || busy) return;
    const key = document.activeElement?.dataset.key;
    busy = true;
    body.inert = true;
    body.setAttribute("aria-busy", "true");
    notice.textContent = progress;
    try {
      const fresh = await work();
      if (closed) return;
      install(fresh, key);
    } catch {
      if (!closed) failed();
    } finally {
      busy = false;
      body.inert = false;
      body.removeAttribute("aria-busy");
      if (!closed && key && document.activeElement === document.body) {
        (body.querySelector("h1") ?? notice).focus();
      }
    }
  }

  function update(name, value, key = name) {
    if (closed || busy) return;
    fields[name] = value;
    if (name === "query") fields.ticket = "";
    edited = true;
    message = "Unsaved draft";
    if (["title", "direction", "operation", "note", "reason", "query"].includes(name)) {
      notice.textContent = message;
      // Keep the actual text control in place during composition and multi-line edits.
      for (const [control, check] of checks) control.disabled = Boolean(check());
      if (name === "query") body.querySelector('[data-key="ticket"]').value = "";
      return;
    }
    paint(key);
  }

  function draft(name, extra = {}, then) {
    if (closed || busy || !snapshot?.drafts[name]) return;
    const values = draftFields(snapshot.drafts[name], {...fields, section: section || "", ...extra});
    if (!values) {
      notice.textContent = "Shorten the text or select fewer items.";
      return;
    }
    const started = performance.now();
    return run(async () => {
      const fresh = await port.draft(snapshot.version, name, values);
      if (!then || closed || fresh.status !== "saved" || !fresh.proposals.includes(then)) return fresh;
      // The desktop accepts only a recent device press. A slow save requires a new press.
      if (performance.now() - started > 350) return {...fresh, message: "Draft saved. Press again to confirm."};
      return port.propose(fresh.version, then);
    }, then ? "Waiting for Mac confirmation…" : "Checking draft…");
  }

  function action(name, label, disabled = false, tone = "primary") {
    if (!has(name) || (editFirst.has(name) && !has("edit_round"))) return null;
    const shown = snapshot;
    const control = button(label, () => {
      if (shown !== snapshot || busy || closed) return;
      if (snapshot.drafts[name]) return draft(name);
      if (editFirst.has(name) && edited) return draft("edit_round", {}, name);
      return run(() => port.propose(shown.version, name), "Checking round…");
    }, {attrs: {disabled: typeof disabled === "function" ? disabled() : disabled}, className: "round-" + tone, data: {key: name, action: name}});
    if (typeof disabled === "function") checks.set(control, disabled);
    return control;
  }

  if (port?.area === "rounds" && typeof port.read === "function") void read();
  else failed();
  return {destroy() {
    closed = true;
    checks.clear();
    snapshot = fields = section = message = null;
    body.replaceChildren();
    notice.textContent = "";
    root.replaceChildren();
  }};
}
