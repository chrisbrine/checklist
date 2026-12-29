import {restoreSourceFilters, sourceFilters} from "./navigation.js";
import {failureOf} from "./live-unread.js";
import {defaultFilters, isIdentifier, scopedKey} from "./routes.js";

const recordKinds = new Set(["ticket", "triage", "batch", "epic"]);
const text = value => typeof value === "string" ? value : "";

function parse(value, fallback) {
  try { return typeof value === "string" ? JSON.parse(value) : value ?? fallback; }
  catch { return fallback; }
}

function restoreQuery(project, query) {
  const scoped = id => project && isIdentifier(id) ? scopedKey(project, id) : "";
  const status = ["done", "canceled", "archived"].includes(query.surface) ? query.surface : text(query.status) || "all";
  const tags = Array.isArray(query.tag_ids) ? query.tag_ids : [query.tag];
  return {
    ...defaultFilters(), ...sourceFilters(query), text: text(query.search), status, group: text(query.grouping) || "status",
    order: text(query.order) || "manual", archived: ["archived", "closed", "done", "canceled"].includes(query.surface),
    surface: query.surface === "trash" ? "trash" : "tickets",
    tag_ids: tags.map(scoped).filter(Boolean), tag_mode: text(query.tag_mode) || "any",
    epic: query.epic === "none" ? "none" : scoped(query.epic), triage: query.triage === "none" ? "none" : scoped(query.triage),
    epic_id: query.epic === "none" ? "none" : "", triage_id: query.triage === "none" ? "none" : "",
    planned_assignee: text(query.planned_assignee), actual_assignee: text(query.actual_assignee),
  };
}

function scopedList(raw, accepts) {
  const list = parse(raw, []);
  return Array.isArray(list) ? list.filter(entry => accepts(entry?.project) && isIdentifier(entry?.id)) : [];
}

function validQuery(query, project) {
  return query && typeof query === "object" && !Array.isArray(query) && (!query.project || query.project === project);
}

/** Only the current desktop window may supply search text and the navigation stack. */
export function decodeTicketWindow(reply, projects) {
  reply = parse(reply, null);
  const project = reply?.project || null, query = parse(reply?.query, null);
  const allowed = id => projects.some(row => row.id === id) && (!project || id === project);
  if (!validQuery(query, project) || (project && !allowed(project))) return null;
  const tab = project && reply.tab === "epics" ? "epics" : "tickets";
  const open = scopedList(reply.open, allowed).filter(row => recordKinds.has(row.kind)).slice(-16);
  const triages = reply.openTriages == null ? null : scopedList(reply.openTriages, allowed);
  return {project, tab, surface: project ? "project" : "all", filters: restoreQuery(project, query), open, triages};
}

export async function readTicketWindow(app, signal) {
  const {host} = app.main;
  if (!host?.can("view")) return;
  const reply = await host.ask("view", {}).catch(() => null);
  signal.throwIfAborted();
  return decodeTicketWindow(reply, app.state.projects);
}

function recordView({kind, project, id}) {
  return {view: {kind, project, id, title: kind[0].toUpperCase() + kind.slice(1), row: {project_id: project, id}},
    trigger: (kind === "triage" ? "triage-open" : kind) + ":" + scopedKey(project, id)};
}

function restoreRecords(app, snapshot, initial) {
  const {state, main, detail} = app;
  if (snapshot.triages && snapshot.tab === "tickets") {
    state.expanded.clear();
    for (const item of snapshot.triages) state.expanded.add("triage:" + scopedKey(item.project, item.id));
    main.windowTriages = true;
  }
  if (snapshot.tab === "epics") {
    main.epicFilters = {project: snapshot.project, text: snapshot.filters.text, archived: snapshot.filters.archived};
  }
  const stack = snapshot.open.map(recordView), current = stack.pop();
  if (!current) return;
  const place = main.host.place;
  if (initial && place?.segment && place.open?.kind === current.view.kind && place.open?.id === current.view.id && place.open?.project === current.view.project) {
    detail.segmentState.restore(current.view.kind, place.segment);
  }
  detail.history.clear();
  for (const item of stack) detail.history.push(item);
  return detail.show(current.view, current.trigger, {preserveHistory: true, defer: initial});
}

// Apply the same first-read compatibility rule to direct window opens and saved views as to bookmarks.
function windowFilters(state, snapshot) {
  const {filters} = snapshot;
  return {...filters, ...restoreSourceFilters(state, filters)};
}

export function adoptTicketWindow(app, snapshot) {
  if (!snapshot) return;
  const {surface, project, tab, filters} = snapshot;
  const moved = app.state.project !== project || app.state.surface !== surface;
  Object.assign(app.state, {surface, project, tab, filters: windowFilters(app.state, snapshot)});
  if (moved) app.adopt(app.state.projects, true);
  restoreRecords(app, snapshot, true);
}

/** Called for a native selection or a saved view. A later selection supersedes an older read. */
export async function selectTicketWindow(pane, reply) {
  const {app} = pane;
  const snapshot = decodeTicketWindow(reply, app.state.projects);
  if (!snapshot) return;
  const turn = pane.windowTurn = {};
  const {surface, project, tab, filters} = snapshot;
  pane.windowTriages = snapshot.triages !== null;
  if (tab === "epics") pane.epicFilters = {project, text: filters.text, archived: filters.archived};
  try {
    await app.go({surface, project, tab, filters: windowFilters(app.state, snapshot)});
    if (pane.windowTurn !== turn || app.state.project !== project || app.state.tab !== tab) return;
    await restoreRecords(app, snapshot, false);
    if (pane.windowTurn === turn) pane.render("passive");
  } finally {
    if (pane.windowTurn === turn) pane.windowTurn = null;
  }
}

export function openedRecords(detail) {
  const records = [...(detail?.history?.items ?? []).map(entry => entry.view), detail?.view];
  return records.filter(view => recordKinds.has(view?.kind) && view.project && view.id)
    .slice(-16).map(({kind, project, id}) => ({kind, project, id}));
}

/** A catalog-only change can make the open list and detail read-only or restore their controls. Gives what failed, or null, for each part of the page that it read again. */
export async function applyTicketProjects(app, projects) {
  const {main, detail, state} = app, before = state.projects, reads = [["main", failureOf(app.applyProjects(projects))]];
  const changed = id => {
    const project = id && projects.find(row => row.id === id);
    return project && Boolean(project.archived) !== Boolean(before.find(row => row.id === id)?.archived);
  };
  const isTickets = ["tickets", "epics"].includes(main.page?.kind);
  if (isTickets && changed(state.project)) {
    if (main.selection.active) {
      main.selection.exit();
      main.held.setReason("select", false);
    }
    main.render("toolbar");
  }
  if (isTickets && changed(detail.view?.project)) {
    detail.repaint();
    if (!detail.readOnly) reads.push(["detail", failureOf(detail.load("passive"))]);
  }
  return new Map(await Promise.all(reads.map(async ([part, read]) => [part, await read])));
}
