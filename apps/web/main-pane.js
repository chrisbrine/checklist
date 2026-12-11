import {rosterView, machineKey} from "./agents-view.js";
import {note, replace} from "./dom.js";
import {inboxToolbar, ticketToolbar} from "./filters-view.js";
import {requestRows} from "./inbox-view.js";
import {announce, renderTabs, setPager, setStatus, ui} from "./layout.js";
import {Lane, Unavailable, failureText, interrupted, settledFailure} from "./loader.js";
import {infoView} from "./project-view.js";
import {paths} from "./routes.js";
import {epicRows, ticketSections} from "./tickets-view.js";

export function defaultFilters() {
  return {text: "", assignee: "", status: "all", tag: "", epic: "", triage: "", group: "status", order: "manual", archived: false};
}

function spec(app) {
  const {state} = app;
  const all = {allowed_projects: state.projects.map(project => project.id)};
  const local = {project_id: state.project};
  const name = app.projectName(state.project);
  if (state.surface === "all") {
    return {kind: "tickets", title: "All Tickets", build: c => paths.allTickets(state.filters, c), decoder: "decodeAllTickets", scope: all};
  }
  if (state.surface === "inbox") {
    const scope = state.inbox.project ? {project_id: state.inbox.project} : all;
    return {kind: "inbox", title: "Needs You", build: c => paths.inbox(state.inbox, c), decoder: "decodeNeedsYou", scope};
  }
  if (state.surface === "agents") {
    return {kind: "agents", title: "Agents", build: c => paths.roster(c), decoder: "decodeAgentsRoster", scope: all};
  }
  if (state.tab === "epics") {
    return {kind: "epics", title: `${name} · Epics`, build: c => paths.epics(state.project, c), decoder: "decodeEpics", scope: local};
  }
  if (state.tab === "info") return {kind: "info", title: `${name} · Info`};
  return {kind: "tickets", title: `${name} · Tickets`, build: c => paths.tickets(state.project, state.filters, c),
    decoder: "decodeRichTickets", scope: local};
}

const views = {
  tickets: (data, app) => ({
    toolbar: ticketToolbar(app.state.filters, data.tickets_page.facets, filters => app.filter(filters),
      app.state.surface === "all" ? id => app.projectName(id) : null),
    nodes: ticketSections(data, app.listContext()),
    next: data.tickets_page.has_more ? data.tickets_page.next_cursor : null,
  }),
  epics: (data, app) => ({nodes: epicRows(data, app.listContext()), next: data.next_cursor}),
  inbox: (data, app) => ({
    toolbar: inboxToolbar(app.state.inbox, app.state.projects, data, filters => app.filterInbox(filters)),
    nodes: requestRows(data, app.listContext()),
    next: data.next_cursor,
    status: `${data.open_count} open · ${data.snoozed_count} snoozed · ${data.answered_count} answered`,
  }),
  agents: (data, app) => ({nodes: rosterView(data, app.listContext()), next: data.next_cursor}),
};

/** The middle list pane: one surface at a time, paged by opaque cursors. */
export class MainPane {
  lane = new Lane();
  machines = new Lane();
  page = null;

  constructor(app) {
    this.app = app;
  }

  /** Paths currently displayed, used to decide which live changes need a visible refresh. */
  paths() {
    const {state} = this.app;
    const current = spec(this.app);
    if (current.kind === "info") return [paths.project(state.project), paths.policy(state.project), paths.taxonomy(state.project)];
    const machines = current.kind === "agents" ? this.#expandedMachines().map(([project, id]) => paths.agents(project, id, null)) : [];
    return [current.build(state.cursors.at(-1)), ...machines];
  }

  #expandedMachines() {
    return [...this.app.state.sessions.keys()].filter(key => this.app.state.expanded.has(key))
      .map(key => this.app.state.sessions.get(key).machine);
  }

  /**
   * Load the current surface. Modes: "enter" moves focus, "page", "initial", or "passive". Resolves true
   * for a current result or a definite refusal and false after a temporary failure; passive refreshes
   * throw on temporary failures and keep the earlier data marked stale.
   */
  async load(mode) {
    const current = spec(this.app);
    ui.mainHeading.textContent = current.title;
    renderTabs(this.app.state, nav => this.app.go(nav));
    if (mode !== "passive") setStatus("Loading…");
    const readable = this.app.state.surface !== "project" || current.kind !== "tickets"
      || this.app.state.projects.find(project => project.id === this.app.state.project)?.tickets_readable;
    if (!readable) return this.#failed(new Unavailable("tickets_read", false), mode);
    return this.app.run(this.lane, signal => current.kind === "info"
      ? this.#info(signal, mode)
      : this.#page(current, signal, mode));
  }

  async #page(current, signal, mode) {
    const {state, reader} = this.app;
    try {
      const result = await reader.page(current.build, state.cursors.at(-1), current.decoder, current.scope, signal);
      if (result.reset) {
        state.cursors = [null];
        announce("This list changed. Showing the first page again.");
      }
      this.page = {kind: current.kind, data: result.data};
      if (mode === "passive" && current.kind === "agents") await this.#reloadMachines(signal);
      this.render(mode);
      return true;
    } catch (error) {
      return this.#failed(error, mode);
    }
  }

  /** Render the last page again without a read, keeping focus and scroll. */
  render(mode = "passive") {
    if (!this.page) return;
    const view = views[this.page.kind](this.page.data, this.app);
    const passive = mode === "passive" || mode === "filter";
    if (mode !== "passive" || !ui.toolbar.contains(document.activeElement)) replace(ui.toolbar, [view.toolbar], {passive, announce});
    replace(ui.list, view.nodes, {passive, announce});
    setPager(this.app.state.cursors.length > 1, Boolean(view.next));
    this.next = view.next;
    setStatus(view.status ?? "");
    if (mode === "enter" || mode === "page") ui.mainHeading.focus();
  }

  #failed(error, mode) {
    if (interrupted(error)) throw error;
    if (mode === "passive" && !settledFailure(error)) {
      setStatus(failureText(error), true);
      throw error;
    }
    this.page = null;
    ui.toolbar.replaceChildren();
    ui.list.replaceChildren(note(failureText(error), "warning"));
    setPager(this.app.state.cursors.length > 1, false);
    setStatus("");
    if (mode === "enter") ui.mainHeading.focus();
    return settledFailure(error) ? true : error;
  }

  async #info(signal, mode) {
    const project = this.app.state.project;
    const parts = {};
    let failure = null;
    const reads = [["project", paths.project(project), "decodeProjectDetail"], ["policy", paths.policy(project), "decodePolicy"],
      ["taxonomy", paths.taxonomy(project), "decodeTaxonomy"]];
    for (const [name, path, decoder] of reads) {
      try {
        parts[name] = await this.app.reader.json(path, decoder, {project_id: project}, signal);
      } catch (error) {
        if (interrupted(error)) throw error;
        if (!settledFailure(error)) failure ??= error;
        parts[name] = {error: failureText(error)};
      }
    }
    this.page = null;
    ui.toolbar.replaceChildren();
    replace(ui.list, infoView(parts, this.app.shelf), {passive: mode === "passive", announce});
    setPager(false, false);
    setStatus(failure ? failureText(failure) : "", Boolean(failure));
    if (mode === "enter") ui.mainHeading.focus();
    if (failure && mode === "passive") throw failure;
    return failure ?? true;
  }

  /** Expand or collapse one roster computer, loading its sessions on first expansion. */
  async toggleMachine(computer) {
    const {state} = this.app;
    const key = machineKey(computer);
    if (state.expanded.has(key)) {
      state.expanded.delete(key);
      return this.render();
    }
    state.expanded.add(key);
    state.sessions.set(key, {status: "loading", rows: [], machine: [computer.project_id, computer.id]});
    this.render();
    await this.app.run(this.machines, signal => this.#loadMachine(key, signal)).catch(error => {
      if (!interrupted(error)) state.sessions.set(key, {...state.sessions.get(key), status: "error", error: failureText(error)});
    });
    this.render();
  }

  async #loadMachine(key, signal) {
    const entry = this.app.state.sessions.get(key);
    const [project, id] = entry.machine;
    const result = await this.app.reader.page(c => paths.agents(project, id, c), null, "decodeAgents",
      {project_id: project, machine_id: id}, signal);
    this.app.state.sessions.set(key, {...entry, status: "ready", rows: result.data.rows, error: null});
  }

  async #reloadMachines(signal) {
    let failure = null;
    for (const key of this.app.state.sessions.keys()) {
      if (!this.app.state.expanded.has(key)) continue;
      try {
        await this.#loadMachine(key, signal);
      } catch (error) {
        if (interrupted(error)) throw error;
        if (!settledFailure(error)) failure ??= error;
        this.app.state.sessions.set(key, {...this.app.state.sessions.get(key), status: "error", error: failureText(error)});
      }
    }
    if (failure) {
      this.render("passive");
      throw failure;
    }
  }
}
