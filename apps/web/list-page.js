import {rosterView} from "./agents-view.js";
import {ticketToolbar} from "./filters-view.js";
import {inboxPage} from "./inbox-view.js";
import {integrationsView} from "./integrations-view.js";
import {nextCursor} from "./loader.js";
import {epicRows, mediaPage} from "./project-view.js";
import {isUnfilteredTickets, paths, scopedKey} from "./routes.js";
import {ticketSections} from "./tickets-view.js";

const workspaceTitles = {overview: "Overview", activity: "Activity"};

export function spec(app, ticketOptions = null) {
  const {state} = app;
  const all = {allowed_projects: state.projects.map(project => project.id)};
  const local = {project_id: state.project};
  const name = app.projectName(state.project);
  const refreshFacets = ticketOptions?.facets !== "none";
  if (Object.hasOwn(workspaceTitles, state.surface)) return {kind: state.surface, title: workspaceTitles[state.surface]};
  if (state.surface === "all") return {kind: "tickets", title: "All Tickets", build: c => paths.allTickets(state.filters, c, ticketOptions), decoder: "decodeAllTickets", scope: all, refreshFacets};
  if (state.surface === "inbox") return {kind: "inbox", title: "Needs You", build: c => paths.inbox(state.inbox, c), decoder: "decodeNeedsYou", scope: state.inbox.project ? {project_id: state.inbox.project} : all};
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
  inbox: inboxPage,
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
