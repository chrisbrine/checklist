/*
 * Registry and host bridge for shared workspace pages (CL-865 / CL-904 F web).
 * Coordinates AgentsPage (1B), ActivityPage (1B), workspaceOverview (2B) and workspaceInfo (2B)
 * under one lifecycle so app.js and main-pane.js stay well within the 400-code-line web JS file cap
 * (owner decision, 28 December 2026; CL-1017 / .quality.toml).
 */
import {setPager, setStatus, ui} from "./layout.js";
import {paths, placeOf, scopedKey} from "./routes.js";
import {portCapabilities, resolveDesktopPort} from "./web-helpers.js";
import {ActivityPage} from "./workspace-activity.js";
import {AgentsPage} from "./workspace-agents.js";
import {agentComposer, openInbox, openTicket} from "./workspace-browser.js";
import {workspaceInfo} from "./workspace-info.js";
import {workspaceOverview} from "./workspace-overview.js";

const hostOps = {
  open_project: ["project_id"],
  open_ticket: ["project_id", "task_id"],
  open_triage: ["project_id", "triage_id"],
  open_work: ["project_id", "session_id"],
  received_shown: ["project_id", "session_id", "first_delivery_id", "next_cursor"],
  open_inbox: ["project_id", "kind", "id", "query"],
  native_sheet: ["sheet", "project_id", "machine_id", "session_id", "task_id"],
  begin_digest: ["project_id"],
  advance_digest: ["project_id", "visit"],
  clear_digest: ["project_id", "visit"],
  place: ["place"],
};

/** Closed capability adapter for workspace desktop operations (never accepts page timestamps or credentials). */
export function workspaceHost(scope = globalThis.window) {
  const active = resolveDesktopPort(scope);
  const caps = portCapabilities(active);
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
  return {active: Boolean(active), can, ask, place: can("place") && typeof active?.place === "string" ? active.place : null};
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

function digestReply({since, first, visit}, previous) {
  if (typeof visit !== "string" || !/^[\w-]{1,128}$/.test(visit) || visit === previous ||
      !["true", "false"].includes(first) || (previous && first !== "false")) throw Error("Invalid digest visit");
  if (typeof since !== "string" || !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,9})?Z$/.test(since) ||
      new Date(since).toISOString().slice(0, 19) !== since.slice(0, 19)) throw Error("Invalid digest cutoff");
  return {since, first: first === "true", visit};
}

/** The host owns the clock and saved visit. Resolve it inside the Overview read deadline. */
function desktopDigest(host) {
  if (!host.active) return;
  let current;
  function begin(project, saved) {
    const scope = project ? {project_id: project} : {};
    const entry = {
      ...saved, project,
      advance: () => host.ask("advance_digest", {...scope, visit: entry.visit}),
      async clear() {
        const reply = await host.ask("clear_digest", {...scope, visit: entry.visit});
        if (entry !== current) throw Error("Digest scope changed");
        return begin(project, digestReply(reply, entry.visit));
      },
    };
    current = entry;
    return entry;
  }
  async function cutoff(project, signal) {
    const entry = current;
    if (!entry || project !== entry.project) throw Error("Digest scope changed");
    if (!entry.visit) {
      // Summary and completed work start together. Neither read may overtake the visit that resets the host's selections.
      entry.pending ??= host.ask("begin_digest", project ? {project_id: project} : {})
        .then(reply => Object.assign(entry, digestReply(reply)))
        .finally(() => { entry.pending = null; });
      await entry.pending;
      signal.throwIfAborted();
      if (entry !== current) throw Error("Digest scope changed");
    }
    return entry.since;
  }
  const reset = () => { current = null; };
  return {begin, cutoff, reset, revoke: reset};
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
    return kind === "agents" || kind === "overview" || kind === "activity" || kind === "info";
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
      composer: host.active && !app.owner ? null : agent => agentComposer(app, this.#agents.panel, agent),
      sendNote: host.can("native_sheet") ? ({project, session, ticket}) =>
        host.ask("native_sheet", {sheet: "send_note", project_id: project, session_id: session, task_id: ticket}) : null,
      changeComputer: host.can("native_sheet") ? (sheet, {project, machine, session}) =>
        host.ask("native_sheet", {sheet, project_id: project, machine_id: machine, session_id: session}) : null,
      openSettings: host.can("native_sheet") ? project => host.ask("native_sheet", {sheet: "project_settings", project_id: project}) : null,
    };
  }

  #loadAgents(mode) {
    if (!this.#agents) {
      const hasWork = Boolean(this.#app.core?.decodeWorkspaceActivity), ports = this.#ports(), host = this.#host;
      if (host.can("received_shown")) ports.receivedShown = shown => host.ask("received_shown", shown).catch(() => {});
      this.#agents = new AgentsPage(this.#app, ports, {hasWork});
      return this.#agents.enter(this.#app.state.agentProject ?? null);
    }
    return mode === "passive" ? this.#agents.load(mode) : this.#agents.enter(this.#app.state.agentProject ?? null);
  }

  #accessLost() {
    const app = this.#app, message = "Checklist access is required. Use Refresh after signing in.";
    if (app.loseAccess) app.loseAccess(message);
    else { app.forgetNav?.(); app.wipe?.(message); }
  }

  #mountOverview() {
    const app = this.#app, ports = this.#ports(), digest = app.owner ? undefined : desktopDigest(this.#host);
    const read = async (query, signal) => {
      if (digest && (query.surface === "summary" || Object.hasOwn(query, "since"))) {
        const since = await digest.cutoff(query.project_id ?? null, signal);
        signal.throwIfAborted();
        if (query.surface !== "summary") query.since = since;
      }
      const path = overviewPath(query);
      const res = await app.reader.json(path, overviewDecoder(query.surface), overviewScope(app, query), signal);
      return res.data;
    };
    this.#overview = workspaceOverview(ui.list, {
      read, openTicket: ports.openTicket, openProject: ports.openProject, openInbox: ports.openInbox,
      creation: project => app.owner?.creation?.(project) ?? [],
      project: app.state.overviewProject,
      onProject: project => { app.state.overviewProject = project; },
      openAgents: app.owner ? agentProject => app.go({surface: "agents", agentProject}) : null,
      onAccessLost: () => this.#accessLost(), onFailed: error => app.onFailed?.(error),
      // The window supplies the allowed list. Overview has its own All projects / project selection.
      digest, session: app.session, projects: app.state.projects,
    });
    return this.#overview.ready;
  }

  #mountInfo(project) {
    const app = this.#app, ports = this.#ports();
    const desktopPorts = app.owner?.writable(project) ? {openSettings: id => app.owner.admin("settings", id)}
      : this.#host.active && !app.owner ? {openSettings: ports.openSettings} : null;
    this.#infoProject = project;
    this.#info = workspaceInfo(ui.list, {
      project, reader: app.reader, desktop: desktopPorts, openProject: ports.openProject,
      onAccessLost: () => this.#accessLost(), onFailed: error => app.onFailed?.(error), onMediaError: () => app.probeSession?.(),
    });
    return this.#info.ready;
  }

  paths(kind) {
    const {state} = this.#app;
    if (kind === "overview") return [paths.overview({surface: "overview"}), paths.overviewSummary({})];
    if (kind === "activity") return this.#activity ? this.#activity.paths() : [paths.activity({})];
    if (kind === "agents") return this.#agents ? this.#agents.paths() : [paths.roster(null)];
    if (kind === "info") return [paths.projectInfo(state.project), paths.policy(state.project), paths.taxonomy(state.project)];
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

  async load(pane, current, mode) {
    const {kind} = current, {state} = this.#app, switching = this.#active !== kind;
    if (this.#active && switching) this.#teardownActive();
    this.#active = kind;
    if (switching || mode !== "passive") {
      pane.clear(placeOf(state));
      setPager({hasMore: false});
      setStatus("");
    }
    if (kind === "agents") return this.#loadAgents(mode);
    if (kind === "activity") {
      if (this.#activity) return this.#activity.load(mode);
      this.#activity = new ActivityPage(this.#app, this.#ports());
      return this.#activity.open(this.#host);
    }
    if (kind === "overview") return this.#loadOverview(mode);
    if (kind === "info") return this.#loadInfo(state.project, mode);
    return true;
  }

  applyGrants(projects) {
    const allowed = new Set(projects.map(project => project.id));
    if (this.#active === "agents" && this.#agents) return this.#agents.applyGrants();
    if (this.#active === "activity" && this.#activity) return this.#activity.applyGrants();
    if (this.#active === "overview" && this.#overview) return this.#overview.scope(this.#app.state.overviewProject ?? null, projects);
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
    if (this.#active === "activity" && this.#activity) {
      ui.toolbar.querySelector('[type="search"]')?.focus();
      return true;
    }
    return false;
  }

  #teardownActive() {
    this.#agents?.clear();
    this.#agents = null;
    this.#activity?.clear();
    this.#activity = null;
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
