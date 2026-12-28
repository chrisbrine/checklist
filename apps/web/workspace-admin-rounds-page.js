import {button, el, heading, note} from "./dom.js";
import {roundBody} from "./workspace-admin-rounds-controls.js";
import {rememberRound, recoverRound, resumeRoundFocus} from "./workspace-admin-rounds-refresh.js";

const initial = {mode: "items", group: "", filter: "", items: "", decision: "needs_look", note: "", operation: "",
  successors: "", carry: "", title: "", epic: "", rework: "", direction: "", reason: "", context_reason: "", ticket: "", item: "", query: ""};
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

const typed = ["title", "direction", "operation", "note", "reason", "context_reason", "query"];
const problem = status => ["stale", "refused", "cancelled"].includes(status);

function equal(left, right) {
  if (left === right) return true;
  if (!left || !right || typeof left !== "object" || typeof right !== "object") return false;
  if (Array.isArray(left) !== Array.isArray(right)) return false;
  const keys = Object.keys(left);
  return keys.length === Object.keys(right).length &&
    keys.every(key => Object.hasOwn(right, key) && equal(left[key], right[key]));
}

function reviewed(snapshot, fresh, values) {
  const facts = ({fields, section, ...rest}) => rest;
  if (!equal(facts(snapshot.display), facts(fresh.display)) ||
      !equal(snapshot.proposals, fresh.proposals) || !equal(snapshot.drafts, fresh.drafts)) return false;
  const saved = {...initial, ...fresh.display.fields, section: fresh.display.section};
  return Object.keys(values).every(key => saved[key] === values[key]);
}

// The host issues one version per read or edit. No proposal is ever retried on failure.
export function mountAdmin(root, port, resume) {
  let closed = false, busy = false, edited = false, snapshot, fields, section, message;
  const notice = el("p", {className: "round-notice", attrs: {role: "status", tabindex: -1}});
  const body = el("section", {className: "round-body"});
  const frame = el("div", {className: "admin-rounds"}, notice, body);
  root.replaceChildren(frame);
  const checks = new Map();
  const dirty = new Set();
  let recovery;
  const reset = () => { dirty.clear(); recovery = null; };
  const has = name => Object.hasOwn(snapshot.drafts, name) || snapshot.proposals.includes(name);
  function read() {
    if (closed || busy) return;
    resume = suspend();
    return run(() => port.read(), "Loading round…");
  }

  function suspend() {
    if (resume || !snapshot) return resume;
    const changes = Object.fromEntries([...dirty].map(key => [key, fields[key]]));
    return rememberRound(body, snapshot.display, section, changes);
  }

  function failed() {
    checks.clear();
    reset();
    snapshot = fields = section = resume = null;
    notice.textContent = "Round unavailable. Check your connection and try again.";
    body.replaceChildren(button("Check again", read));
    notice.focus();
  }

  function paint(key, saved) {
    checks.clear();
    const display = {...empty, ...snapshot.display};
    const scroll = body.querySelector(".round-items")?.scrollTop ?? 0;
    const linksOpen = saved?.linksOpen ?? body.querySelector("details[data-links]")?.open;
    const refresh = button("Refresh", () => { if (body.contains(refresh)) void read(); }, {data: {key: "refresh"}});
    refresh.addEventListener("mousedown", event => event.preventDefault());
    const current = () => body.contains(refresh) && !busy && !closed;
    const ctx = {display, fields, has, section, action, linksOpen,
      update: (...args) => current() && update(...args), draft: (...args) => current() && draft(...args), go(target) {
      if (!current()) return;
      section = target;
      paint("nav-" + target);
    }};
    const title = el("header", {}, heading(1, display.title || "Media round"),
      el("span", {className: "round-state", text: display.state}), refresh);
    body.replaceChildren(title, ...roundBody(ctx).filter(Boolean));
    if (recovery && !display.title && !display.target) {
      for (const [name, value] of Object.entries(recovery.text)) {
        body.append(el("label", {className: "round-field"}, "Unsaved " + name.replace("_", " "),
          el("textarea", {attrs: {readonly: true}, text: value})));
      }
    }
    const list = body.querySelector(".round-items");
    if (list && key) list.scrollTop = scroll;
    notice.textContent = message;
    if (saved?.focus) return resumeRoundFocus(body, saved);
    if (!key) return;
    focus(key);
  }

  function focus(key) {
    const next = [...body.querySelectorAll("[data-key]")].find(node => node.dataset.key === key);
    const fallback = key.endsWith("next") || key.endsWith("previous") ? body.querySelector('details[open] select') : null;
    (next ?? fallback ?? body.querySelector("h1")).focus();
  }

  function resumeEditing(fresh, saved) {
    reset();
    fields = {...initial, ...fresh.display.fields, ...saved?.changes};
    section = saved?.section || fresh.display.section;
    for (const key of Object.keys(saved?.changes ?? {})) dirty.add(key);
    edited = dirty.size > 0;
  }

  function keepText() {
    for (const key of dirty) if (!typed.includes(key)) dirty.delete(key);
    if (!dirty.size) return;
    recovery ??= {target: snapshot.display.target || snapshot.display.title, section,
      text: Object.fromEntries([...dirty].map(name => [name, fields[name]]))};
  }

  function restoreDraft(fresh) {
    const target = fresh.display.target || fresh.display.title;
    if (snapshot && problem(fresh.status)) keepText();
    fields = {...initial, ...fresh.display.fields};
    if (recovery && target && recovery.target === target) {
      Object.assign(fields, recovery.text);
      edited = true;
      recovery = null;
    } else {
      edited = false;
      if (!problem(fresh.status) || target) reset();
      section = recovery?.section || fresh.display.section || section;
    }
  }

  function install(fresh, key) {
    if (!fresh?.version || !fresh.display || !fresh.drafts || !Array.isArray(fresh.proposals)) return failed();
    const saved = recoverRound(resume, fresh);
    if (resume) resumeEditing(fresh, saved);
    else restoreDraft(fresh);
    resume = undefined;
    snapshot = fresh;
    message = fresh.message || notices[fresh.status] || "";
    if (saved && edited) message += " Review your unsaved edits before continuing.";
    body.inert = false;
    paint(key, saved);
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
    dirty.add(name);
    if (name === "query") {
      fields.ticket = "";
      dirty.add("ticket");
    }
    if (name === "successors" && fields.carry) {
      fields.carry = fields.carry.split(",").filter(ref => value.split(",").includes(ref)).join(",");
      dirty.add("carry");
    }
    edited = true;
    message = "Unsaved draft";
    if (typed.includes(name)) {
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
      if (!then || closed || fresh.status !== "saved") return fresh;
      if (!reviewed(snapshot, fresh, values)) {
        return {...fresh, message: "Round details changed. Review them before confirming."};
      }
      // The desktop accepts only a recent device press. A slow save requires a new press.
      if (performance.now() - started > 350) return {...fresh, message: "Draft saved. Press again to confirm."};
      return port.propose(fresh.version, then);
    }, then ? "Waiting for Mac confirmation…" : "Checking draft…");
  }

  function action(name, label, disabled = false, tone = "primary") {
    if (!has(name) || (editFirst.has(name) && !has("edit_round"))) return null;
    const shown = snapshot;
    const control = button(label, () => {
      if (shown !== snapshot || busy || closed || !body.contains(control)) return;
      if (snapshot.drafts[name]) return draft(name);
      if (editFirst.has(name) && edited) return draft("edit_round", {}, name);
      return run(() => port.propose(shown.version, name), "Checking round…");
    }, {attrs: {disabled: typeof disabled === "function" ? disabled() : disabled}, className: "round-" + tone, data: {key: name, action: name}});
    if (typeof disabled === "function") checks.set(control, disabled);
    return control;
  }

  if (port?.area === "rounds" && typeof port.read === "function") void read();
  else failed();
  return {suspend, destroy() {
    closed = true;
    checks.clear();
    reset();
    snapshot = fields = section = message = resume = null;
    body.replaceChildren();
    notice.textContent = "";
    root.replaceChildren();
  }};
}
