/* Folded "Past and empty Triages" disclosure at the end of the shared ticket list (CL-864 T2: row 103).
 * Reads only when opened; in All Tickets asks for a project first before fetching. */
import {button, el, note} from "./dom.js";
import {glyph, ticketStates} from "./glyphs.js";
import {Lane, failureText, interrupted} from "./loader.js";
import {sourceFilters} from "./navigation.js";
import {ReadRefused} from "./read.js";
import {scopedKey, scopedParts} from "./routes.js";
import {activeScrollBox} from "./row-heights.js";
import {selectedTagIds} from "./ticket-filter.js";
import {findTicketIndex, triageStateCounts} from "./ticket-groups.js";
import {canRestorePlaceNow, scrollBoxTo, snapTicketAnchor} from "./ticket-stability.js";
import {openedRecords} from "./ticket-window.js";
import {writeTicketsPlace} from "./ticket-intents.js";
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
    className: "triage-fold-press past-triages-toggle",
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

const rawId = val => scopedParts(val)?.[1] || (val && val !== "all" ? val : "");
const placeTriageKey = (entry, fallback) => {
  const pid = typeof entry === "string" ? fallback : entry?.project;
  const id = typeof entry === "string" ? entry : entry?.id;
  return pid && id ? `triage:${scopedKey(pid, id)}` : null;
};

function restoreOpenTriages(expanded, entries, fallback) {
  for (const entry of entries ?? []) {
    const k = placeTriageKey(entry, fallback);
    if (k) expanded.add(k);
  }
}

const pendingPlace = place => (place.scrollTop > 0 || place.anchors?.length ? {scrollTop: place.scrollTop ?? 0, anchors: place.anchors ?? []} : null);

/** Restore unified `tickets` place note (`paneWidth`, `openTriages`, `scrollTop`, `anchors`; never search text). */
export function restoreTicketsPlace(pane) {
  const place = pane.host.place;
  if (!place) return;
  if (place.paneWidth) pane.rail.setDetailWidth(place.paneWidth);
  const curProject = pane.app.state.project;
  if (place.project && curProject && place.project !== curProject) return;
  if (!pane.windowTriages) restoreOpenTriages(pane.app.state.expanded, place.openTriages, curProject || place.project);
  const pending = pendingPlace(place);
  if (pending) pane.pendingPlaceRestore = pending;
  if (curProject || !place.project) pane.placeRestored = true;
}

/** Apply pending `scrollTop` and `anchors` once loaded pages reach the target anchor/offset. */
export function applyPendingPlace(pane, listEl, box) {
  const pending = pane.pendingPlaceRestore;
  if (!pending || !box || !canRestorePlaceNow(pane, pending, box)) return;
  pane.pendingPlaceRestore = null;
  pane._restoringPlace = true;
  const first = pending.anchors?.find(a => a.item?.startsWith("ticket:"));
  if (pending.scrollTop > 0) { scrollBoxTo(box, pending.scrollTop); pane.render("scroll"); }
  if (first) snapTicketAnchor(pane, listEl, box, {key: first.item.slice(7), top: first.top, index: findTicketIndex(pane.orderedTickets, first.item.slice(7))});
  queueMicrotask(() => { pane._restoringPlace = false; });
}

/** Persist unified `tickets` place note (`project`, `tab`, `openTriages`, `paneWidth`, `scrollTop`, `anchors`, `open`). */
export function saveTicketsPlace(pane) {
  if (!pane.host.can("place") || pane.pendingPlaceRestore || pane._restoringPlace) return;
  const openTriages = [...pane.app.state.expanded].filter(k => k.startsWith("triage:")).map(k => {
    try { const [project, id] = JSON.parse(k.slice(7)); return project && id ? {project, id} : null; } catch { return null; }
  }).filter(Boolean);
  const {project, tab} = pane.app.state, open = pane.app.detail?.view;
  const listEl = globalThis.document?.getElementById?.("list"), box = activeScrollBox(globalThis.document?.getElementById?.("main"));
  const anchor = pane.heights?.captureAnchor?.(listEl, box);
  const place = writeTicketsPlace({
    project: project || "", tab: tab === "epics" ? "epics" : "tickets", openTriages,
    paneWidth: pane.rail.detailWidth, scrollTop: Math.max(0, Math.round(box?.scrollTop ?? pane.viewport().scrollTop ?? 0)),
    anchors: anchor ? [{item: `ticket:${anchor.key}`, top: Math.round(anchor.top)}] : [],
    segment: activeSegment(pane.app.detail), open,
  });
  void pane.host.ask("place", {place}).catch(() => {});
}

function activeSegment(detail) {
  const kind = detail?.view?.kind;
  if (kind === "ticket" || kind === "triage") return detail.segmentState?.activeFor(kind);
}

function desktopSurface(filters) {
  const closed = ["done", "canceled", "archived"].includes(filters.status) ? filters.status : "closed";
  return filters.surface === "trash" ? "trash" : filters.archived ? closed : "current";
}

function desktopQuery(projectId, filters = {}) {
  const surface = desktopSurface(filters);
  const query = {surface, status: rawId(filters.status) || "all", grouping: filters.group || "status", order: filters.order || "manual", tag_mode: filters.tag_mode || "any"};
  const tags = selectedTagIds(filters).map(rawId).filter(Boolean).slice(0, 64);
  if (tags.length) query.tag_ids = tags;
  const pairs = [
    ["project", projectId], ["search", filters.text], ["epic", rawId(filters.epic)], ["triage", rawId(filters.triage)],
    ["planned_assignee", filters.planned_assignee], ["actual_assignee", filters.actual_assignee || filters.assignee],
  ];
  for (const [k, v] of pairs) if (v) query[k] = v;
  const {source_provider, external_state} = sourceFilters(filters);
  if (source_provider) query.source_provider = source_provider;
  if (external_state) query.external_state = external_state;
  return query;
}

/** Report current filters and open record to the desktop host (`view.{project_id, query, open}` canonical array). */
export function reportDesktopView(pane, filters = pane.app.state.filters) {
  if (!pane.host?.can("view")) return;
  const projectId = pane.app.state.surface === "project" ? pane.app.state.project : null;
  if (pane.app.state.tab === "epics") filters = pane.epicFilters;
  const open = openedRecords(pane.app.detail);
  void pane.host.ask("view", {...(projectId ? {project_id: projectId} : {}), query: desktopQuery(projectId, filters), open}).catch(() => {});
}
