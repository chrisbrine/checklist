/* Folded "Past and empty Triages" disclosure at the end of the shared ticket list (CL-864 T2: row 103).
 * Reads only when opened; in All Tickets asks for a project first before fetching. */
import {button, el, note} from "./dom.js";
import {glyph, ticketStates} from "./glyphs.js";
import {Lane, failureText, interrupted} from "./loader.js";
import {ReadRefused} from "./read.js";
import {scopedKey} from "./routes.js";
import {triageStateCounts} from "./ticket-groups.js";
import {stripBidi} from "./ticket-row.js";
import {ticketReads} from "./ticket-routes.js";

/** Lazy loader for `/v1/projects/{p}/triages?state=past`, reading only when opened. */
export class PastTriagesController {
  open = false;
  projectId = null;
  search = "";
  rows = [];
  next = null;
  status = "idle";
  error = null;
  #lane = new Lane();
  #searchTimer = null;

  abort() { clearTimeout(this.#searchTimer); this.#lane.abort(); }

  reset(projectId = null) {
    this.abort();
    this.open = false;
    this.projectId = projectId;
    this.search = "";
    this.rows = [];
    this.next = null;
    this.status = "idle";
    this.error = null;
  }

  /** Toggle the folded section; reads page 1 only on open when a project is chosen. */
  async toggle(app, onRender) {
    this.open = !this.open;
    onRender?.();
    if (!this.open) return;
    const target = app.state.surface === "project" ? app.state.project : this.projectId;
    if (target && this.status === "idle") await this.load(app, target, null, onRender);
  }

  async chooseProject(app, projectId, onRender) {
    this.projectId = projectId || null;
    this.rows = [];
    this.next = null;
    this.error = null;
    this.status = "idle";
    onRender?.();
    if (this.projectId) await this.load(app, this.projectId, null, onRender);
  }

  setSearch(app, text, onRender) {
    this.search = text;
    clearTimeout(this.#searchTimer);
    const target = app.state.surface === "project" ? app.state.project : this.projectId;
    if (!target) return;
    this.#searchTimer = setTimeout(() => { void this.load(app, target, null, onRender); }, 300);
  }

  async load(app, projectId, cursor, onRender) {
    this.status = "loading";
    this.error = null;
    onRender?.();
    try {
      const result = await app.run(this.#lane, signal => app.reader.json(
        ticketReads.triages(projectId, {state: "past", text: this.search}, cursor),
        "decodeTriages", {project_id: projectId}, signal,
      ));
      const incoming = result.data?.rows ?? [];
      this.rows = cursor ? dedupeTriages(this.rows, incoming) : incoming;
      this.next = result.data?.has_more ? result.data.next_cursor : null;
      this.status = "ready";
    } catch (error) {
      if (interrupted(error)) return;
      if (error instanceof ReadRefused && (error.status === 400 || error.status === 404)) {
        this.status = "unsupported";
        this.error = "Past Triages are not available on this server yet.";
      } else {
        this.status = "error";
        this.error = failureText(error);
      }
    }
    onRender?.();
  }
}

function dedupeTriages(existing, incoming) {
  const seen = new Set(existing.map(row => row.id));
  return [...existing, ...incoming.filter(row => !seen.has(row.id))];
}

function triageCountChips(triage) {
  const counts = triageStateCounts(triage);
  if (!counts.length) return [el("span", {className: "micro quiet", text: triage.archived ? "Archived" : "Empty"})];
  return counts.map(({category, count}) => {
    const spec = ticketStates[category] ?? ticketStates.queued;
    return el("span", {className: `triage-stat ${spec.tone}`}, glyph(spec.sign), el("span", {text: String(count)}));
  });
}

function pastTriageRow(triage, {onOpenTriage, onFilterTriage}) {
  const lead = triage.orchestrator ? stripBidi(triage.orchestrator.label) : "Plan";
  return el("li", {className: "past-triage-row"},
    el("button", {
      className: "past-triage-main",
      attrs: {type: "button"},
      data: {key: `past-triage:${triage.id}`},
      on: {click: event => (onOpenTriage ? onOpenTriage(triage, event.currentTarget) : onFilterTriage?.(triage))},
    },
    el("span", {className: "key", text: stripBidi(triage.key)}),
    el("span", {className: "title", text: stripBidi(triage.name)}),
    el("span", {className: "row-who planned", text: lead}),
    el("span", {className: "triage-stats"}, ...triageCountChips(triage)),
    triage.archived ? el("span", {className: "micro quiet", text: "Archived"}) : null,
    el("span", {className: "triage-chevron", text: "›", attrs: {"aria-hidden": "true"}})));
}

function projectPicker(projects, chosen, onChoose) {
  const select = el("select", {
    className: "pick",
    attrs: {"aria-label": "Project for past Triages"},
    data: {key: "past-triages:project"},
    on: {change: event => onChoose(event.currentTarget.value)},
  },
  el("option", {text: "Choose a project…", attrs: {value: "", selected: !chosen}}),
  ...projects.map(p => el("option", {text: stripBidi(p.name), attrs: {value: p.id, selected: p.id === chosen}})));
  return el("div", {className: "past-triages-pick"}, el("label", {text: "Project"}), select);
}

function pastTriagesStatus(controller, app, target, onRender, callbacks) {
  if (controller.status === "loading" && !controller.rows.length) return [note("Loading past Triages…", "hint")];
  if (controller.status === "unsupported") return [note(controller.error, "hint")];
  if (controller.status === "error") {
    return [note(controller.error, "warning"), button("Try again", () => { void controller.load(app, target, null, onRender); }, {className: "link"})];
  }
  if (!controller.rows.length) return [note("No past or empty Triages.", "hint")];
  const list = el("ul", {className: "past-triages-list"}, ...controller.rows.map(row => pastTriageRow(row, callbacks)));
  const more = controller.next ? button(controller.status === "loading" ? "Loading…" : "Load more", () => {
    void controller.load(app, target, controller.next, onRender);
  }, {className: "link", attrs: {disabled: controller.status === "loading"}, data: {key: "past-triages:more"}}) : null;
  return [list, more].filter(Boolean);
}

function pastTriagesBody(controller, {app, onRender, onOpenTriage, onFilterTriage}) {
  const isAll = app.state.surface === "all";
  const target = isAll ? controller.projectId : app.state.project;
  const nodes = [];
  if (isAll) nodes.push(projectPicker(app.state.projects, controller.projectId, id => { void controller.chooseProject(app, id, onRender); }));
  if (!target) return [...nodes, note("Choose a project to see its past and empty Triages.", "hint")];
  nodes.push(el("input", {
    className: "past-triages-search",
    attrs: {type: "search", placeholder: "Search past Triages…", "aria-label": "Search past Triages", value: controller.search},
    data: {key: "past-triages:search"},
    on: {input: event => controller.setSearch(app, event.currentTarget.value, onRender)},
  }));
  return [...nodes, ...pastTriagesStatus(controller, app, target, onRender, {onOpenTriage, onFilterTriage})];
}

/** Render the folded "Past and empty Triages" disclosure at the bottom of the ticket list. */
export function renderPastTriages(controller, options) {
  const toggle = el("button", {
    className: "fold-press past-triages-toggle",
    attrs: {type: "button", "aria-expanded": controller.open ? "true" : "false", "aria-controls": "past-triages-body"},
    data: {key: "past-triages:toggle"},
    on: {click: () => { void controller.toggle(options.app, options.onRender); }},
  }, glyph("down"), el("span", {text: "Past and empty Triages"}));
  const bodyNodes = controller.open ? pastTriagesBody(controller, options) : [];
  return el("section", {className: "past-triages"}, toggle, el("div", {className: "past-triages-body", attrs: {id: "past-triages-body", hidden: !controller.open}}, ...bodyNodes));
}

/** Load remaining members of one expanded Triage into `pane.triageLoads`. */
export async function loadTriageMembersFor(pane, triage, fetchRows) {
  if (!triage || triage.partial) return;
  const key = scopedKey(triage.project_id, triage.id), existing = pane.triageLoads.get(key);
  if (existing?.status === "loading") return;
  pane.triageLoads.set(key, {triage, status: "loading", rows: existing?.rows ?? [], error: null});
  pane.render("passive");
  await pane.app.run(pane.triageLane, async signal => {
    const rows = await fetchRows(triage, signal);
    pane.triageLoads.set(key, {triage, status: "ready", rows, error: null});
  }).catch(error => {
    const cur = !interrupted(error) && pane.triageLoads.get(key);
    if (cur) pane.triageLoads.set(key, {...cur, status: "error", error: failureText(error)});
  });
  pane.render("passive");
}

/** Reload members of every currently expanded Triage on passive refresh. */
export async function reloadOpenTriagesFor(pane, signal, fetchRows) {
  for (const [key, entry] of [...pane.triageLoads.entries()]) {
    if (!pane.app.state.expanded.has(`triage:${key}`)) continue;
    try {
      const rows = await fetchRows(entry.triage, signal);
      pane.triageLoads.set(key, {triage: entry.triage, status: "ready", rows, error: null});
    } catch (error) {
      if (interrupted(error)) throw error;
      pane.triageLoads.set(key, {...entry, status: "error", error: failureText(error)});
    }
  }
}
