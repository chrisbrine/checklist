import {rosterView, machineKey} from "./agents-view.js";
import {note, replace} from "./dom.js";
import {inboxToolbar, ticketToolbar} from "./filters-view.js";
import {requestRows} from "./inbox-view.js";
import {announce, observePager, pagerNearBottom, renderTabs, setPager, setStatus, ui} from "./layout.js";
import {
  Lane, Unavailable, failureText, fetchAllRows, fetchPages, interrupted,
  makePage, mergePage, nextCursor, pageCounts, settledFailure,
} from "./loader.js";
import {infoView} from "./project-view.js";
import {paths, scopedKey} from "./routes.js";
import {epicRows, ticketSections} from "./tickets-view.js";

const maxAutoFills = 12;
const preloadMarginPx = 450;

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
    next: nextCursor("tickets", data),
  }),
  epics: (data, app) => ({nodes: epicRows(data, app.listContext()), next: nextCursor("epics", data)}),
  inbox: (data, app) => ({
    toolbar: inboxToolbar(app.state.inbox, app.state.projects, data, filters => app.filterInbox(filters)),
    nodes: requestRows(data, app.listContext()),
    next: nextCursor("inbox", data),
    status: `${data.open_count} open · ${data.snoozed_count} snoozed · ${data.answered_count} answered`,
  }),
  agents: (data, app) => ({nodes: rosterView(data, app.listContext()), next: nextCursor("agents", data)}),
};

/** The middle list pane: one surface at a time with accumulated live infinite-scroll pagination. */
export class MainPane {
  lane = new Lane();
  moreLane = new Lane();
  machines = new Lane();
  triageLane = new Lane();
  page = null;
  next = null;
  loadingMore = false;
  loadMoreError = null;
  autoFills = 0;
  triageLoads = new Map();
  #raf = null;

  constructor(app) { this.app = app; }

  abort() {
    for (const lane of [this.lane, this.moreLane, this.machines, this.triageLane]) lane.abort();
    this.loadingMore = false;
  }

  clear() {
    this.page = this.next = this.loadMoreError = null;
    this.loadingMore = false;
    this.autoFills = 0;
    this.triageLoads.clear();
  }

  /** Attach IntersectionObserver and scroll fallback for dynamic live pagination. */
  observeScroll() {
    observePager(preloadMarginPx, () => { void this.loadMore(); }, () => {
      this.autoFills = 0;
      this.#scheduleAutoFill();
    });
  }

  /** Paths currently displayed, used to decide which live changes need a visible refresh. */
  paths() {
    const {state} = this.app;
    const current = spec(this.app);
    if (current.kind === "info") return [paths.project(state.project), paths.policy(state.project), paths.taxonomy(state.project)];
    const loaded = this.page?.kind === current.kind && this.page.loadedPaths?.length ? this.page.loadedPaths : [current.build(null)];
    const machines = current.kind === "agents" ? this.#expandedMachines().map(([project, id]) => paths.agents(project, id, null)) : [];
    const triages = current.kind === "tickets"
      ? [...this.triageLoads.values()].map(entry => paths.triage(entry.triage.project_id, entry.triage.id, null))
      : [];
    return [...loaded, ...machines, ...triages];
  }

  #expandedMachines() {
    return [...this.app.state.sessions.keys()].filter(key => this.app.state.expanded.has(key))
      .map(key => this.app.state.sessions.get(key).machine);
  }

  /** Load the current surface. Passive refreshes throw on temporary failures and keep earlier data marked stale. */
  async load(mode) {
    const current = spec(this.app);
    ui.mainHeading.textContent = current.title;
    renderTabs(this.app.state, nav => this.app.go(nav));
    if (mode !== "passive") this.#resetBeforeLoad();
    const readable = this.app.state.surface !== "project" || current.kind !== "tickets"
      || this.app.state.projects.find(project => project.id === this.app.state.project)?.tickets_readable;
    if (!readable) return this.#failed(new Unavailable("tickets_read", false), mode);
    return this.app.run(this.lane, signal => current.kind === "info" ? this.#info(signal, mode) : this.#page(current, signal, mode));
  }

  #resetBeforeLoad() {
    this.moreLane.abort();
    this.triageLane.abort();
    this.loadingMore = false;
    this.loadMoreError = null;
    this.autoFills = 0;
    this.triageLoads.clear();
    setStatus("Loading…");
  }

  async #page(current, signal, mode) {
    const targetPages = mode === "passive" && this.page?.kind === current.kind ? Math.max(1, this.page.pagesLoaded ?? 1) : 1;
    try {
      const nextPage = await fetchPages(this.app.reader, current, targetPages, signal);
      this.page = nextPage;
      this.next = nextPage.next;
      this.loadMoreError = null;
      if (mode === "passive" && current.kind === "agents") await this.#reloadMachines(signal);
      if (mode === "passive" && current.kind === "tickets") await this.#reloadTriages(signal);
      this.render(mode);
      if (mode !== "passive") this.#scheduleAutoFill();
      return true;
    } catch (error) {
      return this.#failed(error, mode);
    }
  }

  /** Fetch and append the next page dynamically without resetting scroll or focus. */
  async loadMore(manual = false) {
    if (!this.page || !this.next || this.loadingMore) return false;
    const current = spec(this.app);
    if (current.kind !== this.page.kind) return false;
    if (manual) this.autoFills = 0;
    const cursor = this.next;
    const expectedKind = this.page.kind;
    this.loadingMore = true;
    this.loadMoreError = null;
    this.#updatePager();
    try {
      return await this.app.run(this.moreLane, signal => this.#appendPage(current, expectedKind, cursor, signal));
    } catch (error) {
      this.loadingMore = false;
      if (interrupted(error)) return false;
      this.loadMoreError = failureText(error);
      this.#updatePager();
      return false;
    }
  }

  async #appendPage(current, kind, cursor, signal) {
    const path = current.build(cursor);
    const result = await this.app.reader.page(current.build, cursor, current.decoder, current.scope, signal);
    if (!this.page || this.page.kind !== kind) return false;
    if (result.reset) {
      this.page = makePage(kind, result.data, 1, [current.build(null)]);
      announce("This list changed. Reloaded from the top.");
    } else {
      const merged = mergePage(kind, this.page.data, result.data);
      this.page = makePage(kind, merged, (this.page.pagesLoaded ?? 1) + 1, [...(this.page.loadedPaths ?? []), path]);
    }
    this.next = this.page.next;
    this.loadingMore = false;
    this.loadMoreError = null;
    this.render("passive");
    this.#scheduleAutoFill();
    return true;
  }

  #canAutoFill() { return Boolean(this.next) && !this.loadingMore && !this.loadMoreError && this.autoFills < maxAutoFills; }

  #scheduleAutoFill() {
    if (!this.#canAutoFill() || this.#raf !== null || typeof window?.requestAnimationFrame !== "function") return;
    this.#raf = window.requestAnimationFrame(() => {
      this.#raf = null;
      if (!this.#canAutoFill() || !pagerNearBottom(preloadMarginPx)) return;
      this.autoFills += 1;
      void this.loadMore();
    });
  }

  #updatePager() {
    if (!this.page) return setPager({hasMore: false});
    const {loaded, total} = pageCounts(this.page.kind, this.page.data);
    setPager({hasMore: Boolean(this.next), loading: this.loadingMore, error: this.loadMoreError, loaded, total});
  }

  /** Render the accumulated pages again without a read, keeping focus and scroll. */
  render(mode = "passive") {
    if (!this.page) return;
    const view = views[this.page.kind](this.page.data, this.app);
    const passive = mode === "passive" || mode === "filter";
    if (mode !== "passive" || !ui.toolbar.contains(document.activeElement)) replace(ui.toolbar, [view.toolbar], {passive, announce});
    replace(ui.list, view.nodes, {passive, announce});
    this.next = view.next;
    this.#updatePager();
    setStatus(view.status ?? "");
    if (mode === "enter") ui.mainHeading.focus();
  }

  #failed(error, mode) {
    if (interrupted(error)) throw error;
    if (mode === "passive" && !settledFailure(error)) { setStatus(failureText(error), true); throw error; }
    this.clear();
    ui.toolbar.replaceChildren();
    ui.list.replaceChildren(note(failureText(error), "warning"));
    setPager({hasMore: false});
    setStatus("");
    if (mode === "enter") ui.mainHeading.focus();
    return settledFailure(error) ? true : error;
  }

  async #readInfoPart(project, path, decoder, signal) {
    try {
      return {value: await this.app.reader.json(path, decoder, {project_id: project}, signal), failure: null};
    } catch (error) {
      if (interrupted(error)) throw error;
      return {value: {error: failureText(error)}, failure: settledFailure(error) ? null : error};
    }
  }

  async #info(signal, mode) {
    const project = this.app.state.project;
    const parts = {};
    let failure = null;
    const reads = [["project", paths.project(project), "decodeProjectDetail"], ["policy", paths.policy(project), "decodePolicy"],
      ["taxonomy", paths.taxonomy(project), "decodeTaxonomy"]];
    for (const [name, path, decoder] of reads) {
      const res = await this.#readInfoPart(project, path, decoder, signal);
      parts[name] = res.value;
      failure ??= res.failure;
    }
    this.clear();
    ui.toolbar.replaceChildren();
    replace(ui.list, infoView(parts, this.app.shelf), {passive: mode === "passive", announce});
    setPager({hasMore: false});
    setStatus(failure ? failureText(failure) : "", Boolean(failure));
    if (mode === "enter") ui.mainHeading.focus();
    if (failure && mode === "passive") throw failure;
    return failure ?? true;
  }

  /** Fetch all member tickets for one expanded Triage when its members were only partially loaded. */
  async loadTriageMembers(triage) {
    if (!triage || triage.partial) return;
    const key = scopedKey(triage.project_id, triage.id);
    const existing = this.triageLoads.get(key);
    if (existing?.status === "loading") return;
    this.triageLoads.set(key, {triage, status: "loading", rows: existing?.rows ?? [], error: null});
    this.render("passive");
    await this.app.run(this.triageLane, signal => this.#fetchTriageMembers(key, triage, signal)).catch(error => {
      if (interrupted(error)) return;
      const cur = this.triageLoads.get(key);
      if (cur) this.triageLoads.set(key, {...cur, status: "error", error: failureText(error)});
    });
    this.render("passive");
  }

  async #fetchTriageMembers(key, triage, signal) {
    const rows = await fetchAllRows(this.app.reader, c => paths.triage(triage.project_id, triage.id, c),
      "decodeTriages", {project_id: triage.project_id, parent_id: triage.id}, signal);
    this.triageLoads.set(key, {triage, status: "ready", rows, error: null});
  }

  async #reloadTriages(signal) {
    for (const [key, entry] of [...this.triageLoads.entries()]) {
      if (!this.app.state.expanded.has(`triage:${key}`)) continue;
      try { await this.#fetchTriageMembers(key, entry.triage, signal); }
      catch (error) {
        if (interrupted(error)) throw error;
        this.triageLoads.set(key, {...entry, status: "error", error: failureText(error)});
      }
    }
  }

  /** Expand or collapse one roster computer, loading its sessions on first expansion. */
  async toggleMachine(computer) {
    const {state} = this.app;
    const key = machineKey(computer);
    if (state.expanded.has(key)) { state.expanded.delete(key); return this.render(); }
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
      try { await this.#loadMachine(key, signal); }
      catch (error) {
        if (interrupted(error)) throw error;
        if (!settledFailure(error)) failure ??= error;
        this.app.state.sessions.set(key, {...this.app.state.sessions.get(key), status: "error", error: failureText(error)});
      }
    }
    if (failure) { this.render("passive"); throw failure; }
  }
}
