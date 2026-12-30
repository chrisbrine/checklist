import {button, el, note} from "./dom.js";
import {adminNotice, captureAdminFocus, restoreAdminFocus} from "./workspace-admin-controller.js";
import {collect, matches, recovery} from "./workspace-admin-settings-drafts.js";
import {settingsView} from "./workspace-admin-settings-form.js";

export const ownerSections = {
  project_settings_get: "Project", project_icon_import: "Artwork", status_create: "Statuses", tag_create: "Tags", policy_propose: "Policy",
};

const messages = {
  stale: "Settings changed. Review the latest version before continuing.",
  pending: "Waiting for the result. Check again before making another change.",
  cancelled: "Cancelled.", refused: "The change wasn’t made. Review the settings and try again.",
};

function stillOffered(snapshot, name) {
  const {sections, groups} = snapshot.display;
  const shown = [...sections, ...groups.flatMap(group => group.actions ?? [])];
  return snapshot.proposals.includes(name) && shown.some(action => action.name === name);
}

/** A rejected call consumes the turn. Only a new read can restore controls. */
export function mountAdmin(root, port, resume) {
  let active = true, inFlight = false, queued = null, timer, snapshot, sending;
  const edits = new Map(), earlier = new Map();
  const status = el("p", {className: "ps-status", attrs: {role: "status", "aria-atomic": "true"}});
  const previous = el("div", {className: "ps-recovery"}), content = el("div", {className: "ps-content"});
  root.replaceChildren(el("div", {className: "project-settings"}, status, previous, content));

  function show(restored, focus = captureAdminFocus(content, {requireKey: true})) {
    for (const [entries, {origin, panel}] of earlier) if (!accessible(origin, snapshot)) { earlier.delete(entries); panel.remove(); }
    content.replaceChildren(settingsView(snapshot, change, press, restored));
    restoreAdminFocus(content, focus);
    announce();
  }

  function suspend() {
    if (!snapshot) return resume;
    if (!edits.size && !earlier.size) return;
    return {before: snapshot, entries: collect(content, snapshot, edits), sending, focus: captureAdminFocus(content, {requireKey: true}),
      earlier: [...earlier].map(([entries, {origin}]) => [entries, origin])};
  }

  function keep(entries, {scope, target, section, sections}) {
    const panel = recovery(entries, () => earlier.delete(entries));
    if (!panel) return;
    earlier.set(entries, {origin: {scope, target, section, sections}, panel});
    previous.append(panel);
  }

  function accessible(before, next) {
    const {display} = next;
    if (next.status === "pending" || before.scope !== display.scope || before.target !== display.target) return false;
    if (!before.sections.length) return before.section === display.section;
    return display.sections.some(item => item.name === before.section) && next.proposals.includes(before.section);
  }

  function loaded(next) {
    const saved = resume; resume = undefined; snapshot = next;
    if (!saved) return show();
    for (const [entries, origin] of saved.earlier) if (accessible(origin, next)) keep(entries, origin);
    const {before, entries, sending: sent, focus} = saved;
    if (!accessible(before.display, next)) return show();
    if (matches(before, next) || (sent && matches(before, next, sent.name, sent.values))) {
      show(new Map(entries.map(({key, text}) => [key, text])), focus);
      clearTimeout(timer);
      if (edits.size) status.textContent += " Review your unsaved edits before continuing.";
    } else { show(); keep(entries, before.display); }
  }

  function announce() { status.textContent = adminNotice(snapshot, messages); status.dataset.state = snapshot.status; }

  function unavailable() {
    snapshot = resume = null; earlier.clear(); previous.replaceChildren(); edits.clear(); queued = null;
    status.textContent = "";
    content.replaceChildren(note("Settings are unavailable. Check your connection and try again."), button("Try again", read));
  }

  async function read() {
    if (!active || inFlight) return;
    inFlight = true; content.replaceChildren(note("Loading settings…"));
    try { if (port?.area !== "settings") throw Error(); const next = await port.read(); if (active) loaded(next); }
    catch { if (active) unavailable(); }
    finally { inFlight = false; }
  }

  function change(name, field, readValues) {
    if (!active || queued) return;
    const fields = edits.get(name) ?? new Map();
    fields.set(field, readValues); edits.set(name, fields);
    clearTimeout(timer); timer = setTimeout(flush, 300);
  }

  function press(name) {
    if (!active || queued || !snapshot || !stillOffered(snapshot, name)) return;
    clearTimeout(timer); queued = name; content.setAttribute("aria-busy", "true");
    content.querySelectorAll("input, select, textarea").forEach(field => { field.disabled = true; });
    void flush();
  }

  function acknowledge(name, sent) {
    const fields = edits.get(name);
    for (const [field, reader] of sent) if (fields.get(field) === reader) fields.delete(field);
    if (!fields.size) edits.delete(name);
  }

  async function saveDrafts() {
    while (edits.size && active) {
      const [name, fields] = edits.entries().next().value, sent = new Map(fields);
      const values = sent.values().next().value();
      if (!values) return false;
      if (!Object.hasOwn(snapshot.drafts, name)) throw Error();
      const before = snapshot; sending = {name, values};
      const next = await port.draft(snapshot.version, name, values);
      sending = null;
      if (!active) return false;
      snapshot = next;
      if (next.status === "saved") acknowledge(name, sent);
      if (next.status !== "saved" || !matches(before, next, name, values)) {
        clearTimeout(timer);
        if (["stale", "refused"].includes(next.status) && matches(before, next)) announce();
        else redisplay(before);
        return false;
      }
    }
    return active;
  }

  function redisplay(before) {
    if (accessible(before.display, snapshot)) keep(collect(content, before, edits), before.display);
    edits.clear(); show();
    if (!status.textContent) status.textContent = "Settings changed. Review them before continuing.";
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
        snapshot = next; show();
      } else announce();
    } catch { if (active) unavailable(); }
    finally {
      inFlight = false; queued = null; content.removeAttribute("aria-busy");
      content.querySelectorAll(":disabled").forEach(field => { field.disabled = false; });
    }
  }

  void read();
  return {suspend, destroy() {
    active = false; clearTimeout(timer); edits.clear(); earlier.clear();
    previous.replaceChildren(); queued = snapshot = resume = sending = null; root.replaceChildren();
  }};
}
