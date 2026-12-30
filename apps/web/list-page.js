import {integrationsView} from "./integrations-view.js";
import {setPager, setStatus, ui} from "./layout.js";
import {epicCatalog, epicSpec} from "./group-catalog.js";
import {mediaPage} from "./project-view.js";
import {isUnfilteredTickets, paths, placeOf, scopedKey} from "./routes.js";

const workspaceTitles = {overview: "Overview", activity: "Activity"};

export function canReadList(state, kind) {
  return state.surface !== "project" || kind !== "tickets"
    || state.projects.some(project => project.id === state.project && project.tickets_readable);
}

export function spec(app, ticketOptions = null) {
  const {state} = app;
  const all = {allowed_projects: state.projects.map(project => project.id)};
  const local = {project_id: state.project};
  const name = app.projectName(state.project);
  const refreshFacets = ticketOptions?.facets !== "none";
  if (Object.hasOwn(workspaceTitles, state.surface)) return {kind: state.surface, title: workspaceTitles[state.surface]};
  if (state.surface === "all") return {kind: "tickets", title: "All Tickets", build: c => paths.allTickets(state.filters, c, ticketOptions), decoder: "decodeAllTickets", scope: all, refreshFacets};
  if (state.surface === "inbox") return {kind: "inbox", title: "Needs You"};
  if (state.surface === "agents") return {kind: "agents", title: "Agents"};
  if (state.tab === "epics") return epicSpec(app, `${name} · Epics`);
  if (state.tab === "media" && !app.rounds.isOld) return {kind: "rounds", title: `${name} · Media review`};
  if (state.tab === "media") return {kind: "media", title: `${name} · Media review`, build: c => paths.mediaReviews(state.project, c), decoder: "decodeNeedsYou", scope: local};
  if (state.tab === "info") return {kind: "info", title: `${name} · Info`};
  return {kind: "tickets", title: `${name} · Tickets`, build: c => paths.tickets(state.project, state.filters, c, ticketOptions), decoder: "decodeRichTickets", scope: local, refreshFacets};
}

export const views = {
  epics: epicCatalog,
  media: mediaPage,
  rounds: (_data, app) => app.reviewPage.view(),
  integrations: (data, app) => ({nodes: integrationsView(data, {projectName: id => app.projectName(id)}), next: null}),
};

/** Callbacks and display state for list renderers. */
export function listContext(app, quiet) {
  const {state} = app;
  const unfiltered = isUnfilteredTickets(state.filters);
  return {
    selected: state.selected,
    expanded: state.expanded,
    sessions: state.sessions,
    triageLoads: app.main.triageLoads,
    group: state.filters.group,
    statusFilter: state.filters.status || "all",
    showProject: state.surface !== "project",
    projectName: id => app.projectName(id),
    onSelect: (row, trigger) => app.select(row, trigger),
    onToggle: (key, open, triage) => app.toggle(key, open, triage),
    onTriage: triage => app.filter({...state.filters, triage: scopedKey(triage.project_id, triage.id)}),
    onLoadTriage: unfiltered ? triage => quiet(app.main.loadTriageMembers(triage)) : null,
    onCategory: category => app.filter({...state.filters, status: category}),
    onEpic: epic => app.go({surface: "project", project: state.project, tab: "tickets",
      filters: {epic: scopedKey(epic.project_id, epic.id)}}),
  };
}

/** Open a ticket linked from Needs You by navigating to its project Tickets tab. */
export async function openNeedsYouTicket(app, project, id) {
  await app.go({surface: "project", project, tab: "tickets"});
  if (app.state.surface !== "project" || app.state.project !== project || app.state.tab !== "tickets") return;
  return app.open({kind: "ticket", project, id, title: "Ticket", row: {id}}, {dataset: {key: ""}});
}

let needsYouModule = null;
let needsYouPending = null;
let needsYouLoader = () => import("./needs-you.js");
const mountGens = new WeakMap();
const loadingNeedsYou = new WeakSet();

/** Test hook to override or reset the lazy Needs You module loader. */
export function setNeedsYouLoader(loader = null) {
  needsYouLoader = loader ?? (() => import("./needs-you.js"));
  needsYouModule = needsYouPending = null;
}

function loadNeedsYouModule() {
  if (needsYouModule) return Promise.resolve(needsYouModule);
  if (!needsYouPending) {
    let loaded;
    try { loaded = Promise.resolve(needsYouLoader()); }
    catch (error) { return Promise.reject(error); }
    needsYouPending = loaded.then(
      mod => { needsYouModule = mod; needsYouPending = null; return mod; },
      error => { needsYouPending = null; throw error; },
    );
  }
  return needsYouPending;
}

function isNeedsYouCurrent(pane, gen) {
  return mountGens.get(pane) === gen && pane.app.state.surface === "inbox";
}

function finishNeedsYouLoad(pane, gen) {
  if (mountGens.get(pane) === gen) loadingNeedsYou.delete(pane);
  return isNeedsYouCurrent(pane, gen);
}

function prepareNeedsYouSurface(pane, nameMainFn) {
  const {app} = pane;
  pane.abort(); app.pages?.clear(); app.deck.clear(); app.reviewPage.sounds.clear();
  nameMainFn({kind: "inbox", title: "Needs You"});
  pane.page = pane.next = null;
  if (!pane.needsYou) { ui.toolbar.replaceChildren(); ui.list.replaceChildren(); }
  setPager({hasMore: false});
  setStatus(pane.needsYou ? "" : "Loading…");
}

async function ensureNeedsYouPage(pane, gen, mode, onFailed) {
  loadingNeedsYou.add(pane);
  let mod;
  try { mod = await loadNeedsYouModule(); }
  catch (error) {
    if (!finishNeedsYouLoad(pane, gen)) return true;
    return onFailed ? onFailed(error, mode) : Promise.reject(error);
  }
  if (!finishNeedsYouLoad(pane, gen)) return true;
  const {app} = pane;
  pane.needsYou = new mod.NeedsYouPage(app, {openTicket: (project, id) => openNeedsYouTicket(app, project, id)});
  return null;
}

/** Mount or refresh the shared Needs You page inside MainPane, releasing any Media review canvases on entry. */
export async function mountNeedsYou(pane, mode, nameMainFn, setListed, onFailed) {
  if (pane.needsYou && mode === "passive") return pane.needsYou.applyGrants();
  if (!pane.needsYou && mode === "passive" && loadingNeedsYou.has(pane)) return true;
  const gen = (mountGens.get(pane) ?? 0) + 1;
  mountGens.set(pane, gen);
  prepareNeedsYouSurface(pane, nameMainFn);
  if (!pane.needsYou) {
    const settled = await ensureNeedsYouPage(pane, gen, mode, onFailed);
    if (settled !== null) return settled;
  }
  setListed(placeOf(pane.app.state));
  setStatus("");
  const start = pane.app.owner?.start;
  if (start?.request && start.inbox_project && pane.app.state.projects.some(p => p.id === start.inbox_project)) {
    pane.app.owner.start = null;
    return pane.needsYou.enter({project: start.inbox_project, id: start.request});
  }
  return pane.needsYou.enter();
}

/** Tear down the Needs You page when switching to another surface or clearing the pane. */
export function leaveNeedsYou(pane) {
  mountGens.set(pane, (mountGens.get(pane) ?? 0) + 1);
  loadingNeedsYou.delete(pane);
  if (!pane.needsYou) return;
  pane.needsYou.clear(); pane.needsYou = null;
  delete ui.shell.dataset.request;
}
