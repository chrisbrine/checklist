import {ProjectionCache} from "./cache.js";
import {DetailPane} from "./detail-pane.js";
import {releaseMedia} from "./dom.js";
import {clearOpenExternalCards} from "./integrations-card.js";
import {
  announce, clearStoredNav, focusMain, hostedInfo, loadHeadingIcon, readStoredNav, renderRail, renderTabs,
  setHeadingIcon, setMode, setPager, setStatus, ui, writeStoredNav,
} from "./layout.js";
import {Lane, Reader, interrupted, settledFailure} from "./loader.js";
import {listContext, spec} from "./list-page.js";
import {forgetLost} from "./lost-project.js";
import {MainPane} from "./main-pane.js";
import {MediaInspector, projectIcon} from "./media-view.js";
import {MediaShelf, waitingReviews} from "./project-view.js";
import {BrowserSession, ReadRefused, readPage} from "./read.js";
import {
  applySavedNav, defaultFilters, extractNav, isUnfilteredTickets,
  paths, scopedKey, scopedParts,
} from "./routes.js";
import {changedLocation, initialState, mediaPlace} from "./navigation.js";
import {facetOf} from "./ticket-groups.js";
import {clearBrowserRowMenu} from "./ticket-row.js";
import {clearAlphaCanvas, clearSyncedProjects, syncAllowedProjects} from "./web-helpers.js";
import {WorkspacePages} from "./workspace-pages.js";
import {OwnerWrites} from "./write-view.js";

const decoderVersion = "checklist-web-core/3";
const probeInterval = 5000;

function quiet(promise) {
  return promise?.catch(error => { if (!interrupted(error)) throw error; });
}

const idleRounds = () => ({isOld: false, abort() {}, clear() {}, paths: () => [], touches: () => false, move() {}, jump() {}});
const idleDeck = () => ({clear() { globalThis[Symbol.for("checklist.webcodecs.clear")]?.(); }, place() {}, wake() {}});
const idleReviewPage = () => ({observe() {}, clear() {}, placed() {}, sounds: {clear() {}}, playAll() {}});

/** Page-memory application state shared by the list and detail panes. Only non-sensitive UI nav coordinates persist. */
export class App {
  #projectIndexSource = null;
  #projectById = new Map();
  #mediaReady = null;
  #mediaObserved = false;

  constructor(core, onRefused) {
    this.core = core; this.cache = new ProjectionCache(decoderVersion); this.reader = new Reader(this.cache, core);
    this.session = new BrowserSession(onRefused); this.state = initialState();
    this.main = new MainPane(this); this.rounds = idleRounds(); this.detail = new DetailPane(this); this.writes = new OwnerWrites(this);
    const probe = () => this.probeSession();
    this.inspector = new MediaInspector(probe); this.shelf = new MediaShelf(probe); this.deck = idleDeck();
    this.reviewPage = idleReviewPage(); this.pages = new WorkspacePages(this);
    this.iconLane = new Lane(); this.reviewLane = new Lane(); this.probeLane = new Lane(); this.probedAt = -Infinity;
    this.onFailed = () => {}; this.onOlder = () => {}; this.onAccessLost = null; this.onViewChanged = () => {};
  }

  observeMedia() {
    this.#mediaObserved = true;
    this.reviewPage.observe();
  }

  /** Lazily load and initialize the Media review controllers on first entry to a media surface. */
  ensureMedia() {
    if (this.#mediaReady) return this.#mediaReady;
    this.#mediaReady = import("./media-chunk.js").then(({MediaPage, Rounds, TakeDeck}) => {
      const isOld = this.rounds.isOld;
      this.rounds = new Rounds(this);
      this.rounds.isOld = isOld;
      this.deck = new TakeDeck(() => this.probeSession());
      this.reviewPage = new MediaPage(this);
      if (this.#mediaObserved) this.reviewPage.observe();
    }).catch(error => { this.#mediaReady = null; throw error; });
    return this.#mediaReady;
  }

  status(text, stale = false) { setStatus(text, stale); }
  notify(text) { announce(text); }
  markStale(stale) { ui.shell.classList.toggle("stale", stale); }
  /** Takes a text of the live updates back when nothing else has been said since. */
  unsay(text) { if (ui.status.textContent === text) setStatus(""); }

  /** Run a read in a lane; an explicit auth refusal clears the session through BrowserSession. */
  run(lane, operation) {
    return lane.run(signal => this.session.protect(signal, () => operation(signal)));
  }

  abort() {
    for (const part of [this.main, this.rounds, this.detail, this.pages, this.iconLane, this.reviewLane, this.probeLane]) part.abort();
  }

  persistNav() { writeStoredNav(extractNav(this.state)); }
  forgetNav() { clearStoredNav(); }
  loseAccess(message) { this.forgetNav(); if (this.onAccessLost) this.onAccessLost(message); else this.wipe(message); }

  syncFromHash() {
    const next = changedLocation(this.state, globalThis.window?.location?.hash ?? "");
    if (!next) return;
    this.state.inbox = next.inbox;
    void this.go({surface: next.surface, project: next.project, tab: next.tab, filters: next.filters, round: next.round, item: next.item, view: next.view});
  }

  #projectOf(id) {
    const list = this.state.projects;
    if (this.#projectIndexSource !== list) {
      this.#projectIndexSource = list;
      this.#projectById = new Map(list.map(p => [p.id, p]));
    }
    return this.#projectById.get(id) ?? null;
  }

  /**
   * Auth wipe: cancel reads, blank media, start a new session generation and clear every protected node.
   * Synchronous, so no protected content stays visible while a later bootstrap is pending.
   */
  wipe(message) {
    this.owner?.clear();
    this.releaseMedia(); this.abort();
    for (const part of [this.cache, this.reader, this.session, this.writes]) part.clear();
    clearSyncedProjects(this.core); clearAlphaCanvas(); clearOpenExternalCards();
    this.state = initialState(); this.#projectIndexSource = null; this.#projectById.clear();
    for (const part of [this.detail, this.main, this.rounds, this.reviewPage, this.pages]) part.clear();
    this.main.rail?.clear(); clearBrowserRowMenu(); releaseMedia(ui.shell);
    ui.shell.dataset.view = "list"; ui.mainHeading.textContent = "Checklist";
    for (const node of [ui.workspaceNav, ui.projects, ui.tabs, ui.toolbar, ui.list]) node.replaceChildren();
    setPager({hasMore: false}); setStatus(message);
  }

  /** A media element failed to load. Its status is hidden from the page, so recheck the session: a bare
   * Authelia 403 or a gateway 401 there wipes everything, while a scoped media refusal keeps the session. */
  probeSession() {
    if (!this.session.active || this.probeLane.busy || performance.now() - this.probedAt < probeInterval) return;
    this.probedAt = performance.now();
    void this.run(this.probeLane, signal => readPage("/v1/projects", signal)).catch(() => {});
  }

  /** Adopt the bootstrap project list; restores last UI location on initial boot when still granted. */
  adopt(projects, preserve, hasIntegrations = null) {
    const {state} = this;
    this.cache.forgetTickets();
    const nextHas = typeof hasIntegrations === "boolean" ? hasIntegrations : Boolean(state.hasIntegrations), before = state.projects;
    state.projects = projects;
    syncAllowedProjects(this.core, projects.map(p => p.id));
    forgetLost(this, before);
    this.rounds.isOld = false; // A server that was too old can be a newer one now.
    const known = !state.project || projects.some(project => project.id === state.project);
    if (!preserve || !known) {
      Object.assign(state, initialState(), {projects, hasIntegrations: nextHas});
      setHeadingIcon(null);
      if (!preserve) applySavedNav(state, readStoredNav(this.owner), projects);
      if (hasIntegrations === false && state.surface === "integrations") state.surface = "all";
      this.persistNav();
    } else {
      state.hasIntegrations = nextHas;
      state.integrationsSupported = null;
    }
    this.paintRail();
    if (state.surface === "project" && state.project) {
      setHeadingIcon(this.icon("heading", state.project));
      this.#learnProject(state.project);
    }
  }

  /** Replace the project list after a live change; leave a project that is no longer granted. */
  applyProjects(projects) {
    const {state} = this;
    this.cache.forgetTickets();
    const missing = state.surface === "project" && !projects.some(project => project.id === state.project);
    const before = state.projects, previous = new Map(before.map(p => [p.id, p.name]));
    state.projects = projects;
    syncAllowedProjects(this.core, projects.map(p => p.id));
    state.icons.clear(); this.reader?.clear();
    const needsList = forgetLost(this, before);
    if (missing) return this.go({surface: "all"});
    this.paintRail();
    if (state.surface === "project" && state.project) void this.loadIcon(state.project);
    this.#refreshProjectNames(previous);
    if (needsList) return this.main.load("passive");
    const isRead = this.pages.applyGrants(projects);
    return this.main.needsYou ? this.main.needsYou.applyGrants() : isRead;
  }

  /** Repaint labels from the adopted names without navigating or reloading the selected row. */
  #refreshProjectNames(previous) {
    const {state, main} = this;
    if (state.surface === "project") {
      if (previous.get(state.project) !== this.projectName(state.project) && main.page?.kind !== "rounds") {
        ui.mainHeading.textContent = spec(this).title;
      }
      return;
    }
    const renamed = new Set(state.projects.filter(p => previous.get(p.id) !== p.name).map(p => p.id));
    if (!renamed.size || !main.page) return;
    if (main.page.kind === "integrations" && !main.page.data.links.some(link => renamed.has(link.project_id))) return;
    if (["tickets", "agents", "inbox", "integrations"].includes(main.page.kind)) main.render("passive");
  }

  /** Close the inspector and blank every protected media element, for auth refusal and pagehide. */
  releaseMedia() {
    this.inspector.teardown();
    this.shelf.clear();
    this.deck.clear();
    this.reviewPage.sounds.clear();
    setHeadingIcon(null);
  }

  /** Media helpers for one project: its validated selector, the shared shelf and the inspector. */
  media(projectId) {
    const selector = this.#projectOf(projectId)?.selector ?? null;
    return {selector, shelf: this.shelf, open: (items, index, trigger, mode) => this.inspector.show(items, index, trigger, mode)};
  }

  /** The project icon for one place ("rail" or "heading"), or null until its exact metadata is known. */
  icon(place, projectId) {
    const project = this.#projectOf(projectId);
    return project ? projectIcon(this.shelf, place, project, this.state.icons.get(projectId)) : null;
  }

  paintRail() {
    setMode(this.state.projects.some(project => project.writable_actions?.length));
    renderRail(this.state, next => this.go(next), id => this.icon("rail", id));
    this.owner?.sync();
  }

  loadIcon(projectId) { return loadHeadingIcon(this, projectId); }

  #learnProject(project) {
    void this.loadIcon(project);
    void this.loadReviews().catch(() => {});
  }

  /** The list behind the count of the Media review tab. The page of waiting items reads the same list itself. */
  reviewPaths() {
    const {surface, tab, project} = this.state;
    if (hostedInfo(this.state)) return [];
    return surface === "project" && (tab !== "media" || !this.rounds.isOld) ? [paths.mediaReviews(project, null)] : [];
  }

  /** Learn whether the project has review types and how many reviews wait. A refused list leaves the tab without a count, and its page says why. */
  async loadReviews() {
    const [path] = this.reviewPaths(), {project, reviews} = this.state;
    if (!path) return true;
    try {
      const {data} = await this.run(this.reviewLane, signal => this.reader.json(path, "decodeNeedsYou", {project_id: project}, signal));
      if (this.state.project === project) this.countReviews(data);
    } catch (error) {
      if (interrupted(error)) throw error;
      reviews.set(project, {isShown: !settledFailure(error), count: null});
      if (this.state.reviews === reviews && this.state.project === project) renderTabs(this.state, nav => this.go(nav));
      if (!settledFailure(error) && !(error instanceof ReadRefused)) throw error;
    }
    return true;
  }

  /** `data` is null when the list was refused. An old number would be a guess then. */
  countReviews(data) {
    this.state.reviews.set(this.state.project, data ? waitingReviews(data) : {isShown: true, count: null});
    renderTabs(this.state, nav => this.go(nav));
  }

  projectName(id) { return this.#projectOf(id)?.name ?? id ?? ""; }

  /** A facet's display name, matched by project and ID together in O(1). */
  facetName(kind, projectId, id) {
    return facetOf(this.main.page?.data?.tickets_page?.facets?.[kind], projectId, id)?.name ?? id;
  }

  listContext() { return listContext(this, quiet); }

  select(row, trigger) {
    if (row.form_revision) {
      return this.open({kind: "request", project: row.project_id, id: row.id, title: row.title, row}, trigger);
    }
    return this.open({kind: "ticket", project: row.project_id, id: row.id, title: `${row.key} · ${row.title}`, row}, trigger);
  }

  open(view, trigger) {
    this.onViewChanged?.();
    if (view.kind === "request" && this.main.needsYou) {
      return this.main.needsYou.openRow({...view.row, id: view.id, project_id: view.project}, true);
    }
    const opening = this.detail.show(view, trigger.dataset.key ?? trigger.dataset.rowMenu);
    this.main.render();
    return quiet(opening);
  }

  #maybeLoadTriage(triage) {
    if (!triage || triage.partial || !isUnfilteredTickets(this.state.filters)) return;
    const units = this.main.page?.data?.tickets_page?.units ?? [];
    const loaded = units.filter(u => u.kind === "ticket" && u.ticket.project_id === triage.project_id
      && u.ticket.triage_id === triage.id).length;
    const scoped = scopedKey(triage.project_id, triage.id);
    if (loaded < Number(triage.member_count ?? 0) && !this.main.triageLoads.has(scoped)) {
      void quiet(this.main.loadTriageMembers(triage));
    }
  }

  toggle(key, open, triage = null) {
    if (open) this.state.expanded.add(key);
    else this.state.expanded.delete(key);
    this.main.render();
    ui.list.querySelector(`[data-key="${CSS.escape(key)}"]`)?.focus();
    if (open) this.#maybeLoadTriage(triage);
  }

  #move(nav, moved) {
    const {state} = this;
    Object.assign(state, {surface: nav.surface, project: nav.project ?? null, tab: nav.tab ?? "tickets", ...mediaPlace(nav)});
    state.agentProject = nav.agentProject ?? null;
    const tickets = state.surface === "all" || (state.surface === "project" && state.tab === "tickets");
    const saved = tickets && moved ? this.cache.ticketFilters(state.project) : null;
    if (moved || nav.filters) state.filters = {...defaultFilters(), ...(nav.filters ?? saved)};
    if (moved) {
      state.expanded.clear();
      state.sessions.clear();
    }
  }

  /** Save the departing ticket list before switching the shared pane to a new destination. */
  go(nav) {
    const {state} = this;
    const moved = nav.surface !== state.surface || (nav.project ?? null) !== state.project;
    if (moved || state.tab !== (nav.tab ?? "tickets")) this.main.rememberList();
    this.#move(nav, moved);
    state.selected = null;
    this.detail.clear();
    this.persistNav();
    ui.shell.dataset.view = "list";
    this.paintRail();
    setHeadingIcon(state.surface === "project" ? this.icon("heading", state.project) : null);
    if (state.surface === "project") this.#learnProject(state.project);
    this.onViewChanged?.(true);
    focusMain();
    return this.reread("enter");
  }

  /** Read a place or a filter that the owner chose. When that fails, the page tries again by itself. */
  reread(mode) {
    return quiet(this.main.load(mode).then(result => {
      if (result instanceof Error) this.onFailed(result);
      return result;
    }));
  }

  /** Apply ticket filters. A project-scoped status, tag, Epic or Triage chosen in All Tickets opens
   * its own project, because the same ID can name a different item in another project. */
  filter(filters) {
    const facet = scopedParts(filters.epic) || scopedParts(filters.triage)
      || scopedParts(filters.status) || scopedParts(filters.tag);
    if (this.state.surface === "all" && facet) return this.go({surface: "project", project: facet[0], filters});
    this.state.filters = filters;
    this.persistNav();
    this.onViewChanged?.(true);
    return this.reread("filter");
  }

  filterInbox(filters) {
    this.state.inbox = filters;
    this.persistNav();
    this.onViewChanged?.(true);
    return this.main.needsYou ? this.main.needsYou.setFilter(filters) : this.reread("filter");
  }

  loadMore(manual = false) {
    return quiet(this.main.needsYou ? this.main.needsYou.more().then(() => true) : this.main.loadMore(manual));
  }
}
