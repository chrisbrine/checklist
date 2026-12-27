import {rosterView} from "./agents-view.js";
import {ticketToolbar} from "./filters-view.js";
import {integrationsView} from "./integrations-view.js";
import {setPager, setStatus, ui} from "./layout.js";
import {nextCursor} from "./loader.js";
import {NeedsYouPage} from "./needs-you.js";
import {epicRows, mediaPage} from "./project-view.js";
import {isUnfilteredTickets, paths, placeOf, scopedKey} from "./routes.js";
import {ticketSections} from "./tickets-view.js";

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
  if (state.surface === "agents") return {kind: "agents", title: "Agents", build: c => paths.roster(c), decoder: "decodeAgentsRoster", scope: all};
  if (state.tab === "epics") return {kind: "epics", title: `${name} · Epics`, build: c => paths.epics(state.project, c), decoder: "decodeEpics", scope: local};
  if (state.tab === "media" && !app.rounds.isOld) return {kind: "rounds", title: `${name} · Media review`};
  if (state.tab === "media") return {kind: "media", title: `${name} · Media review`, build: c => paths.mediaReviews(state.project, c), decoder: "decodeNeedsYou", scope: local};
  if (state.tab === "info") return {kind: "info", title: `${name} · Info`};
  return {kind: "tickets", title: `${name} · Tickets`, build: c => paths.tickets(state.project, state.filters, c, ticketOptions), decoder: "decodeRichTickets", scope: local, refreshFacets};
}

export const views = {
  tickets: (data, app, viewport) => ({
    toolbar: ticketToolbar(app.state.filters, data.tickets_page.facets, f => app.filter(f), app.state.surface === "all" ? id => app.projectName(id) : null),
    nodes: ticketSections(data, {...app.listContext(), viewport}),
    next: nextCursor("tickets", data),
  }),
  epics: (data, app) => ({nodes: epicRows(data, app.listContext()), next: nextCursor("epics", data)}),
  media: mediaPage,
  rounds: (_data, app) => app.reviewPage.view(),
  agents: (data, app) => ({nodes: rosterView(data, app.listContext()), next: nextCursor("agents", data)}),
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
    onMachine: computer => quiet(app.main.roster.toggle(computer)),
    onSession: (agent, trigger) => app.open({kind: "session", project: agent.project_id, id: agent.id, title: agent.label, row: agent}, trigger),
  };
}

/** Open a ticket linked from Needs You by navigating to its project Tickets tab. */
async function openNeedsYouTicket(app, project, id) {
  await app.go({surface: "project", project, tab: "tickets"});
  if (app.state.surface !== "project" || app.state.project !== project || app.state.tab !== "tickets") return;
  return app.open({kind: "ticket", project, id, title: "Ticket", row: {id}}, {dataset: {key: ""}});
}

/** Mount or refresh the shared Needs You page inside MainPane, releasing any Media review canvases on entry. */
export function mountNeedsYou(pane, mode, nameMainFn, setListed) {
  const {app} = pane, isNew = !pane.needsYou;
  pane.needsYou ??= new NeedsYouPage(app, {openTicket: (project, id) => openNeedsYouTicket(app, project, id)});
  if (mode === "passive" && !isNew) return pane.needsYou.applyGrants();
  pane.abort(); app.pages?.clear(); app.deck.clear(); app.reviewPage.sounds.clear();
  nameMainFn({kind: "inbox", title: "Needs You"});
  setListed(placeOf(app.state)); pane.page = pane.next = null;
  setPager({hasMore: false}); setStatus("");
  return pane.needsYou.enter();
}

/** Tear down the Needs You page when switching to another surface or clearing the pane. */
export function leaveNeedsYou(pane) {
  if (!pane.needsYou) return;
  pane.needsYou.clear(); pane.needsYou = null;
  delete ui.shell.dataset.request;
}
