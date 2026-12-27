/*
 * Registry and host bridge for shared workspace pages (CL-865 / CL-904 F web).
 * Coordinates AgentsPage (1B), ActivityPage (1B), workspaceOverview (2B) and workspaceInfo (2B)
 * under one lifecycle so app.js and main-pane.js stay strictly within the 270-code-line cap.
 */
import {AgentsPage} from "./agents-view.js";
import {loadInfo} from "./info-page.js";
import {setPager, setStatus, ui} from "./layout.js";
import {desktop} from "./media-host.js";
import {paths, placeOf, scopedKey} from "./routes.js";
import {ActivityPage} from "./workspace-activity.js";
import {agentComposer, openInbox, openTicket} from "./workspace-browser.js";
import {workspaceInfo} from "./workspace-info.js";
import {workspaceOverview} from "./workspace-overview.js";

const contract = 1;
const hostOps = {
  open_project: ["project_id"],
  open_ticket: ["project_id", "task_id"],
  open_triage: ["project_id", "triage_id"],
  open_work: ["project_id", "session_id"],
  open_inbox: ["project_id", "kind", "id", "query"],
  native_sheet: ["sheet", "project_id", "machine_id", "session_id", "task_id"],
  clear_digest: ["project_id"],
  native_page: ["page"],
  place: ["place"],
};

/** Closed capability adapter for workspace desktop operations (never accepts page timestamps or credentials). */
export function workspaceHost(scope = globalThis.window) {
  const port = scope?.__checklistHost ?? null;
  const active = port?.version === contract && typeof port.request === "function" ? port : null;
  const caps = new Set(active && Array.isArray(port.capabilities) ? port.capabilities : []);
  const can = name => caps.has(name);
  const ask = (kind, given = {}) => {
    if (!Object.hasOwn(hostOps, kind) || !can(kind)) {
      return Promise.reject(new Error("The Checklist app does not offer this"));
    }
    const fields = Object.fromEntries(
      hostOps[kind].filter(key => given[key] !== undefined && given[key] !== null).map(key => [key, String(given[key])]),
    );
    try { return Promise.resolve(active.request(kind, fields)); } catch (error) { return Promise.reject(error); }
  };
  return {active: Boolean(active), can, ask, place: can("place") && typeof port.place === "string" ? port.place : null};
}

/** Whether the current UI state selects a workspace-owned page surface (or Media for version switch). */
export function pageSwitchTarget(state) {
  if (state.surface === "project" && state.tab === "media") return "media";
  if (state.surface === "project" && state.tab === "info") return "project_info";
  if (["overview", "activity", "agents"].includes(state.surface)) return state.surface;
  return null;
}

/** True when a desktop host advertises Native/Shared switching for the active page. */
export function canShowVersions(state, scope = globalThis.window) {
  const target = pageSwitchTarget(state);
  if (!target) return false;
  if (target === "media") return desktop(scope).can("native_page");
  const host = workspaceHost(scope);
  return host.can("native_page") && host.can("open_project");
}

function overviewDecoder(surface) {
  if (surface === "overview") return "decodeWorkspaceOverview";
  if (surface === "summary") return "decodeWorkspaceSummary";
  if (surface === "request") return "decodeRequestDetail";
  return "decodeWorkspaceOverviewGroup";
}

function overviewPath(query) {
  if (query.surface === "summary") return paths.overviewSummary(query);
  if (query.surface === "request") return paths.request(query.project_id, query.id);
  return paths.overview(query);
}

export function overviewScope(app, query) {
  if (query.surface === "request") return {project_id: query.project_id, parent_id: query.id};
  const base = query.project_id ? {project_id: query.project_id}
    : {allowed_projects: app.state.projects.map(project => project.id)};
  return query.surface === "overview" || query.surface === "summary" ? base : {...base, surface: query.surface};
}

function desktopDigest(host) {
  if (!host.can("clear_digest")) return null;
  const begin = project => ({
    since: new Date(Date.now() - 86400000).toISOString(),
    first: true,
    advance: () => Promise.resolve(),
    async clear() {
      const reply = await host.ask("clear_digest", project ? {project_id: project} : {});
      return {since: typeof reply?.since === "string" ? reply.since : new Date().toISOString(), first: false, advance: () => Promise.resolve(), clear: () => begin(project).clear()};
    },
  });
  return {begin, revoke: () => {}, reset: () => {}};
}

/** Owns mounting, live refresh routing, grant pruning and teardown for CL-865 workspace pages. */
export class WorkspacePages {
  #app;
  #host;
  #active = null;
  #agents = null;
  #activity = null;
  #overview = null;
  #info = null;
  #infoProject = null;

  constructor(app, options = {}) {
    this.#app = app;
    this.#host = options.host ?? workspaceHost();
    this.useSharedAgents = options.useSharedAgents ?? Boolean(app.core?.decodeWorkspaceActivity);
    this.useExtendedInfo = options.useExtendedInfo ?? Boolean(app.core?.decodeWorkspaceOverview);
  }

  handles(kind) {
    if (kind === "overview" || kind === "activity") return true;
    if (kind === "agents") return this.useSharedAgents;
    if (kind === "info") return true;
    return false;
  }

  #ports() {
    const app = this.#app, host = this.#host;
    return {
      openProject: project => (host.can("open_project") ? host.ask("open_project", {project_id: project})
        : app.go({surface: "project", project, tab: "tickets"})),
      openTicket: (project, id) => (host.can("open_ticket") ? host.ask("open_ticket", {project_id: project, task_id: id})
        : openTicket(app, project, id)),
      openTriage: (project, id) => (host.can("open_triage") ? host.ask("open_triage", {project_id: project, triage_id: id})
        : app.go({surface: "project", project, tab: "tickets", filters: {triage: scopedKey(project, id)}})),
      openWork: host.can("open_work") ? (project, session) => host.ask("open_work", {project_id: project, session_id: session}) : null,
      openInbox: (project, kind, id, query) => (host.can("open_inbox")
        ? host.ask("open_inbox", {project_id: project, kind, id, query})
        : openInbox(app, project, kind, id, query)),
      composer: host.active ? null : agent => agentComposer(app, this.#agents.panel, agent),
      sendNote: host.can("native_sheet") ? target => host.ask("native_sheet", {sheet: "send_note", ...target}) : null,
      changeComputer: host.can("native_sheet") ? (kind, target) => host.ask("native_sheet", {sheet: kind, ...target}) : null,
      openSettings: host.can("native_sheet") ? project => host.ask("native_sheet", {sheet: "project_settings", project_id: project}) : null,
    };
  }

  #agentsPage() {
    if (!this.#agents) {
      const hasWork = Boolean(this.#app.core?.decodeWorkspaceActivity);
      this.#agents = new AgentsPage(this.#app, this.#ports(), {hasWork});
    }
    return this.#agents;
  }

  #activityPage() {
    this.#activity ??= new ActivityPage(this.#app, this.#ports());
    return this.#activity;
  }

  #mountOverview() {
    const app = this.#app, ports = this.#ports();
    const read = async (query, signal) => {
      const path = overviewPath(query);
      const res = await app.reader.json(path, overviewDecoder(query.surface), overviewScope(app, query), signal);
      return res.data;
    };
    const digest = desktopDigest(this.#host);
    this.#overview = workspaceOverview(ui.list, {
      read, openTicket: ports.openTicket, openProject: ports.openProject, openInbox: ports.openInbox,
      onAccessLost: () => app.wipe("Checklist access is required. Use Refresh after signing in."),
      chrome: this.#host.can("chrome") ? "host" : "web",
      digest: digest ?? undefined, session: app.session, projects: app.state.projects,
    });
    return this.#overview.ready;
  }

  #mountInfo(project) {
    const app = this.#app, ports = this.#ports();
    const desktopPorts = this.#host.active ? {openSettings: ports.openSettings} : null;
    this.#infoProject = project;
    this.#info = workspaceInfo(ui.list, {
      project, reader: app.reader, desktop: desktopPorts, openProject: ports.openProject,
      onAccessLost: () => app.wipe("Checklist access is required. Use Refresh after signing in."),
    });
    return this.#info.ready;
  }

  paths(kind) {
    const {state} = this.#app;
    if (kind === "overview") return [paths.overview({surface: "overview"}), paths.overviewSummary({})];
    if (kind === "activity") return this.#activity ? this.#activity.paths() : [paths.activity({})];
    if (kind === "agents" && this.useSharedAgents) return this.#agents ? this.#agents.paths() : [paths.roster(null)];
    if (kind === "info") {
      const projectPath = this.useExtendedInfo ? paths.projectInfo(state.project) : paths.project(state.project);
      return [projectPath, paths.policy(state.project), paths.taxonomy(state.project)];
    }
    return null;
  }

  #loadOverview(mode) {
    ui.toolbar.replaceChildren();
    if (mode === "passive" && this.#overview) return this.#overview.refresh();
    this.#overview?.dispose();
    return this.#mountOverview();
  }

  #loadInfo(project, mode) {
    ui.toolbar.replaceChildren();
    if (mode === "passive" && this.#info && this.#infoProject === project) return this.#info.refresh();
    this.#info?.dispose();
    return this.#mountInfo(project);
  }

  #loadPeople(page, mode) {
    return mode === "passive" ? page.load("passive") : page.enter(null);
  }

  async load(pane, current, mode) {
    const {kind} = current, {state} = this.#app;
    if (this.#active && this.#active !== kind) this.#teardownActive();
    this.#active = kind;
    if (kind === "info" && !this.useExtendedInfo) return this.#app.run(pane.lane, signal => loadInfo(pane, signal, mode));
    pane.clear(placeOf(state));
    setPager({hasMore: false});
    setStatus("");
    if (kind === "agents") return this.#loadPeople(this.#agentsPage(), mode);
    if (kind === "activity") return this.#loadPeople(this.#activityPage(), mode);
    if (kind === "overview") return this.#loadOverview(mode);
    if (kind === "info") return this.#loadInfo(state.project, mode);
    return true;
  }

  applyGrants(projects) {
    const allowed = new Set(projects.map(project => project.id));
    if (this.#active === "agents" && this.#agents) return this.#agents.applyGrants();
    if (this.#active === "activity" && this.#activity) return this.#activity.applyGrants();
    if (this.#active === "overview" && this.#overview) return this.#overview.scope(null, projects);
    if (this.#active === "info" && this.#info && this.#infoProject && !allowed.has(this.#infoProject)) {
      this.#info.revoke(this.#infoProject);
    }
    return true;
  }

  closeDetail() {
    if (this.#active === "agents" && this.#agents?.panel?.key) { this.#agents.close(); return true; }
    if (this.#active === "overview" && this.#overview) { this.#overview.back(); return true; }
    return false;
  }

  find() {
    if (this.#active === "overview" && this.#overview) { this.#overview.find(); return true; }
    return false;
  }

  openNative() {
    const target = pageSwitchTarget(this.#app.state);
    if (!target || target === "media" || !this.#host.can("native_page")) return false;
    void this.#host.ask("native_page", {page: target}).catch(() => {});
    return true;
  }

  #teardownActive() {
    this.#agents?.clear();
    this.#activity?.clear();
    this.#overview?.dispose();
    this.#overview = null;
    this.#info?.dispose();
    this.#info = null;
    this.#infoProject = null;
  }

  abort() { this.#teardownActive(); }

  clear() {
    this.#teardownActive();
    this.#active = null;
  }
}
