import {deleteFacetEntries, resolveDeltaUpdates, setBoundedFacet} from "./cache.js";
import {note} from "./dom.js";
import {initTicketControllers} from "./filters-view.js";
import {integrationsPath} from "./integrations-model.js";
import {loadIntegrations} from "./integrations-view.js";
import {canReadList, leaveNeedsYou, mountNeedsYou, spec} from "./list-page.js";
import {announce, nameMain, observePager, pagerNearBottom, renderTabs, scrollViewport, setPager, setStatus, ui} from "./layout.js";
import {Lane, Unavailable, cachePageFacets, failureText, fetchAllRows, fetchProjectFacets, fetchLoadedPages, interrupted, loadSurfacePage, pageCounts, patchPageBuckets, settledFailure} from "./loader.js";
import {refreshTicketToolbar, renderMainPane} from "./main-render.js";
import {reconcilePendingSourceFilter} from "./navigation.js";
import {loadTriageMembersFor, reloadOpenTriagesFor} from "./past-triages.js";
import {followReview} from "./project-view.js";
import {ReadRefused} from "./read.js";
import {paths, placeOf, scopedKey} from "./routes.js";
import {activeScrollBox} from "./row-heights.js";
import {paneApplyFilter, paneCloseDetail, paneFlushHeld, panePreviewTicket, paneSelectById, paneStepTicket, wireTicketPane} from "./ticket-select.js";
import {rememberVisibleAnchor, scrollBoxTo} from "./ticket-stability.js";
import {adoptTicketWindow, readTicketWindow} from "./ticket-window.js";
import {reportDesktopView, saveTicketsPlace, defaultRowFields, restoreTicketsPlace, schedulePlaceSave} from "./ticket-views.js";
import {commitTicketUpdate, defaultRowHeight, virtualThreshold} from "./tickets-view.js";
import {rootFontPx} from "./web-helpers.js";

const maxAutoFills = 12, preloadMarginPx = 450, anchorIdleMs = 140;
const checkingList = "Checking for updates…";

/** The middle list pane: one surface at a time with accumulated live infinite-scroll pagination and shared T2 controls. */
export class MainPane {
  constructor(app) {
    this.app = app;
    this.lane = new Lane(); this.moreLane = new Lane(); this.triageLane = new Lane();
    /** Why the rows are older than the server. They keep saying so, whatever draws them, until a whole read of them worked. */
    this.readError = null;
    this.needsYou = this.page = this.next = this.loadMoreError = this.viewportOverride = null;
    this.loadingMore = this.wantsMore = false; this.autoFills = 0; this.triageLoads = new Map();
    initTicketControllers(this);
    this.held.onFlush(page => { paneFlushHeld(this, page); this.#planMore(); this.#updatePager(); });
  }
  #facetCache = new Map(); #raf = null; #scrollRaf = null; #moreTimer = null; #anchorTimer = null; #lastVirtualBand = null; #listed = null; #wired = false;

  #cancelPending() {
    clearTimeout(this.epicFilters?.timer);
    clearTimeout(this._placeTimer); this._placeTimer = null;
    clearTimeout(this.#moreTimer); this.#moreTimer = null;
    clearTimeout(this.#anchorTimer); this.#anchorTimer = null;
    if (this.#raf !== null) { globalThis.cancelAnimationFrame?.(this.#raf); this.#raf = null; }
    if (this.#scrollRaf !== null) { globalThis.cancelAnimationFrame?.(this.#scrollRaf); this.#scrollRaf = null; }
  }

  abort() {
    this.#cancelPending(); this.windowTurn = null;
    for (const part of [this.lane, this.moreLane, this.triageLane, this.pastTriages, this.app.pages]) part?.abort();
    this.loadingMore = false;
  }

  clear(place = null) {
    this.#cancelPending(); this.epicFilters = this.windowTurn = null;
    leaveNeedsYou(this);
    this.page = this.next = this.loadMoreError = this.#lastVirtualBand = this.budgetError = this.readError = null;
    this.#listed = place; this.loadingMore = this.wantsMore = false; this.autoFills = 0; this.orderedTickets = [];
    this.triageLoads.clear(); this.#facetCache.clear(); this.held.clear(); this.selection.exit();
    this.filterPop.clear(); this.viewPop.clear(); this.pastTriages.reset(); this.workers.clear(); this.heights.clear();
  }

  invalidateFacets(projectId = null) { deleteFacetEntries(this.#facetCache, projectId); }

  async loadProjectFacets(project, signal) {
    const facets = await fetchProjectFacets(this.app.reader, project, signal, this.#facetCache.get(project));
    setBoundedFacet(this.#facetCache, project, facets);
    return facets;
  }

  /** A page of several lists says beside each of them what is wrong with it. */
  get tells() { return Boolean(this.needsYou || this.app.pages?.handles(this.#currentSpec().kind)); }

  viewport() {
    const base = this.viewportOverride ?? {...scrollViewport(), rowHeight: defaultRowHeight, overscan: 10, threshold: virtualThreshold};
    return {...base, isNarrow: (ui.list?.clientWidth || globalThis.window?.innerWidth || 1280) < 44 * rootFontPx()};
  }

  observeScroll() {
    this.rail.mount(this.app);
    if (this.#wired) return;
    this.#wired = true;
    wireTicketPane(this);
    observePager(preloadMarginPx, () => { void this.loadMore(); }, () => {
      this.autoFills = 0; this.held.noteScroll(); this.#scheduleAutoFill(); this.#scheduleVirtualRender(); this.#scheduleAnchorCapture(); schedulePlaceSave(this);
    });
  }

  #scheduleAnchorCapture() {
    if (this.page?.kind !== "tickets") return;
    clearTimeout(this.#anchorTimer);
    this.#anchorTimer = setTimeout(() => {
      this.#anchorTimer = null;
      rememberVisibleAnchor(this, ui.list, activeScrollBox(ui.main));
    }, anchorIdleMs);
  }

  currentRowFields() {
    const base = defaultRowFields(this.app.state.surface === "all");
    return this.rowFieldsOverride ? {...base, ...this.rowFieldsOverride} : base;
  }

  findOrderedTicket(key) { return this.orderedTickets.find(t => `ticket:${scopedKey(t.project_id, t.id)}` === key) ?? null; }
  applyTicketFilter(nextFilters, opts) { paneApplyFilter(this, nextFilters, opts); }
  stepTicket(delta) { paneStepTicket(this, delta); }
  previewTicket(ticket) { panePreviewTicket(this, ticket); }
  selectById(id) { paneSelectById(this, id); }
  closeDetail() { paneCloseDetail(this); }
  flushHeld() { this.held.flush(); }
  syncSummary() { this.#updatePager(); }
  refreshToolbar() { refreshTicketToolbar(this); }
  #facetKey() { return this.app.state.surface === "project" ? this.app.state.project : "__all__"; }
  #applyCachedFacets(page) { return cachePageFacets(this.#facetCache, this.#facetKey(), page); }
  #currentSpec() { return this.app.state.surface === "integrations" ? {kind: "integrations", title: "Integrations"} : spec(this.app, this.#facetCache.has(this.#facetKey()) ? {facets: "none"} : null); }

  #scheduleVirtualRender() {
    if (this.page?.kind !== "tickets" || this.#scrollRaf !== null) return;
    const vp = this.viewport();
    if (!vp.height || this.page.data.tickets_page.units.length <= (vp.threshold ?? virtualThreshold)) return;
    const band = Math.floor(vp.scrollTop / ((vp.rowHeight ?? defaultRowHeight) * 6));
    if (band === this.#lastVirtualBand) return;
    const run = () => { this.#scrollRaf = null; const cur = this.viewport(); this.#lastVirtualBand = Math.floor(cur.scrollTop / ((cur.rowHeight ?? defaultRowHeight) * 6)); this.render("scroll"); };
    if (typeof window?.requestAnimationFrame === "function") this.#scrollRaf = window.requestAnimationFrame(run);
    else run();
  }

  paths() {
    const current = this.#currentSpec(), workspacePaths = this.app.pages?.paths(current.kind);
    if (current.kind === "inbox") return this.needsYou?.paths() ?? [];
    if (workspacePaths) return workspacePaths;
    if (current.kind === "integrations") return [integrationsPath(null)];
    if (current.kind === "rounds") return this.app.rounds.paths();
    const loaded = this.page?.kind === current.kind && this.page.loadedPaths?.length ? this.page.loadedPaths : [current.build(null)];
    const triages = current.kind === "tickets" ? [...this.triageLoads.values()].map(e => paths.triage(e.triage.project_id, e.triage.id, null)) : [];
    return [...loaded, ...triages];
  }

  #name({kind, title}) {
    if (this.#listed && this.#listed !== placeOf(this.app.state)) this.page = this.next = null;
    nameMain(kind === "rounds" ? "Media review" : null);
    if (kind !== "rounds" || this.page?.kind !== "rounds") ui.mainHeading.textContent = title;
    renderTabs(this.app.state, nav => this.app.go(nav));
    this.rail.sync(this.app);
  }

  rememberWindow() {
    if (!["tickets", "epics"].includes(this.page?.kind) || this.windowTurn) return;
    reportDesktopView(this);
    saveTicketsPlace(this);
  }

  rememberList() {
    const {state, cache} = this.app;
    if (this.page?.kind !== "tickets" || this.#listed !== placeOf(state) || !canReadList(state, "tickets")) return;
    cache.rememberTickets(state.project, {
      place: this.#listed, page: this.held.pending ?? this.page, filters: state.filters,
      expanded: [...state.expanded], top: activeScrollBox(ui.main)?.scrollTop ?? 0, activeRow: this.activeRowKey,
    });
  }

  #restoreList() {
    const {state, cache} = this.app, saved = cache.takeTickets(state.project);
    if (!saved || saved.place !== placeOf(state) || this.windowTurn) return false;
    this.#listed = saved.place;
    this.page = saved.page;
    this.activeRowKey = saved.activeRow;
    state.expanded = new Set(saved.expanded);
    this.render("enter");
    scrollBoxTo(activeScrollBox(ui.main), saved.top);
    if (saved.top && this.orderedTickets.length > virtualThreshold) this.render("scroll");
    setStatus(checkingList, true);
    return true;
  }

  async #restoreWindow() {
    const snapshot = await this.app.run(this.lane, signal => readTicketWindow(this.app, signal));
    adoptTicketWindow(this.app, snapshot);
  }

  async load(mode) {
    if (mode === "initial" && this.host.can("view")) await this.#restoreWindow();
    if (this.app.state.surface === "inbox") {
      return mountNeedsYou(this, mode, c => this.#name(c), p => { this.#listed = p; }, (e, m) => this.#failed(e, m));
    }
    leaveNeedsYou(this);
    if (["enter", "initial"].includes(mode)) this.#enterList();
    const current = this.#currentSpec();
    this.#name(current);
    if (mode !== "passive") this.#resetBeforeLoad();
    else if (document.hidden && this.page?.pagesLoaded > 1) return true;
    return this.#loadList(current, mode);
  }

  async #loadList(current, mode) {
    if (!canReadList(this.app.state, current.kind)) { this.lane.abort(); return this.#failed(new Unavailable("tickets_read", false), mode); }
    if (this.app.pages?.handles(current.kind)) {
      this.lane.abort();
      return this.app.pages.load(this, current, mode);
    }
    this.app.pages?.clear();
    if (current.kind === "rounds") return this.#rounds(mode);
    if (current.kind === "tickets" && mode === "enter" && this.#restoreList()) {
      try {
        return await this.app.run(this.lane, s => this.#page(current, s, "passive"));
      } catch (error) {
        if (interrupted(error)) throw error;
        return error;
      }
    }
    return this.app.run(this.lane, s => current.kind === "integrations" ? loadIntegrations(this, s, mode) : this.#page(current, s, mode));
  }

  async #rounds(mode) {
    const isKnown = await this.app.run(this.lane, async signal => {
      try {
        await this.app.ensureMedia();
        signal.throwIfAborted();
        return await this.app.rounds.load(signal, mode);
      } catch (error) { return this.#failed(error, mode); }
    });
    const {rounds} = this.app;
    if (rounds.isOld) return this.load(mode);
    if (isKnown !== true || !this.app.session.active) return isKnown;
    Object.assign(this, {page: {kind: "rounds", data: rounds, olderFrom: rounds.searched}, next: null, loadMoreError: null, readError: null});
    this.#listed = placeOf(this.app.state); this.render(mode);
    if (rounds.isSearching) this.app.onOlder();
    return true;
  }

  async #applyDeltaBatch(updates, signal) {
    const {state} = this.app; let nextPage = this.page;
    for (const {projectId, ids} of updates) {
      try {
        const res = await this.app.reader.json(paths.ticketDelta(projectId, ids, state.filters), "decodeRichTickets", {project_id: projectId}, signal);
        nextPage = patchPageBuckets(nextPage, res.data, ids.map(id => scopedKey(projectId, id)), state.filters, {crossProject: state.surface === "all"});
      } catch (error) { if (error instanceof ReadRefused || error instanceof Unavailable) return false; throw error; }
      if (!nextPage) return false;
    }
    commitTicketUpdate(this, nextPage, "passive", ui.list, announce); this.#planMore(); return true;
  }

  async applyDeltas(deltas) {
    // Starting a row read cancels the lane's current read. Only a newer full read
    // can replace it and still account for missing rows in the restored list.
    if (this.lane.busy) return false;
    const updates = resolveDeltaUpdates(deltas, this.page, this.app.state, this);
    if (!updates) return false;
    return !updates.length || this.app.run(this.lane, s => this.#applyDeltaBatch(updates, s));
  }

  async applyTicketDelta(projectId, ticketChanges) {
    const ids = new Map((ticketChanges ?? []).map(i => [typeof i === "string" ? i : i?.id, null]).filter(([id]) => Boolean(id)));
    return this.applyDeltas(new Map([[projectId, ids]]));
  }

  #enterList() {
    const {surface, project} = this.app.state;
    this.invalidateFacets(surface === "project" ? project : null);
    this.pastTriages.reset();
  }

  #resetBeforeLoad() {
    clearTimeout(this.epicFilters?.timer);
    clearTimeout(this.filterPop.debounce.timer);
    clearTimeout(this.#moreTimer); this.#moreTimer = null;
    this.moreLane.abort(); this.triageLane.abort(); this.triageLoads.clear(); this.held.clear();
    this.loadingMore = this.wantsMore = false; this.autoFills = 0; this.loadMoreError = this.#lastVirtualBand = null; setStatus("Loading…");
  }

  #facetsStale(current) { return current.kind === "tickets" && !current.refreshFacets && !this.#facetCache.has(this.#facetKey()); }
  #adoptSourceFilter(current) {
    if (current.kind !== "tickets" || !current.refreshFacets) return false;
    const hadPending = Boolean(this.app.state.pendingSourceFilter), applied = reconcilePendingSourceFilter(this.app.state, this.page.data.tickets_page.facets);
    if (hadPending) this.app.persistNav?.();
    return applied;
  }

  async #afterPage(current, signal, mode) {
    this.next = this.page.next; this.loadMoreError = this.readError = null; this.#listed = placeOf(this.app.state);
    if (current.kind === "tickets" && !this.placeRestored) restoreTicketsPlace(this);
    if (current.kind === "media") { this.app.countReviews(this.page.data); followReview(this.app.detail, this.page.data); }
    if (mode === "passive" && current.kind === "tickets") await reloadOpenTriagesFor(this, signal, (t, s) => this.#fetchTriage(t, s));
    this.#planMore(); this.render(mode);
    if (mode !== "passive") this.#scheduleAutoFill();
    return true;
  }

  async #page(current, signal, mode) {
    const before = this.page;
    try {
      if (current.kind === "media") { await this.app.ensureMedia(); signal.throwIfAborted(); }
      let next = await loadSurfacePage(this.app.reader, current, this.page, mode, signal);
      if (this.#facetsStale(current)) next = await loadSurfacePage(this.app.reader, this.#currentSpec(), this.page, mode, signal);
      this.wantsMore ||= mode === "passive" && this.page !== before;
      const hydrated = this.#applyCachedFacets(next);
      this.readError = null;
      if (mode === "passive" && current.kind === "tickets" && this.page?.kind === "tickets"
          && commitTicketUpdate(this, hydrated, "passive", ui.list, announce, false)) {
        this.#listed = placeOf(this.app.state); this.#planMore(); this.app.unsay(checkingList); return true;
      }
      this.page = hydrated;
      if (this.#adoptSourceFilter(current)) return this.#page(this.#currentSpec(), signal, mode);
      return await this.#afterPage(current, signal, mode);
    } catch (error) { return this.#failed(error, mode); }
  }

  #planMore() {
    if (this.held.hasPending) return;
    this.wantsMore &&= Boolean(this.next);
    if (this.page.olderFrom !== null) this.app.onOlder();
    else if (this.wantsMore) { clearTimeout(this.#moreTimer); this.#moreTimer = setTimeout(() => { this.#moreTimer = null; if (this.wantsMore) void this.goOn(); }, 0); }
  }

  async goOn() { return this.page && this.page.olderFrom !== null ? this.load("passive") : this.wantsMore && this.loadMore(); }

  #shouldDeferMore(manual) { return this.held.hasPending || this.lane.busy || (this.page.olderFrom !== null && !manual); }

  async loadMore(manual = false) {
    if (!this.page || !this.next || this.loadingMore) return false;
    const current = this.#currentSpec();
    if (current.kind !== this.page.kind) return false;
    this.wantsMore = this.#shouldDeferMore(manual);
    if (this.wantsMore) { this.#updatePager(); return false; }
    if (manual) this.autoFills = 0;
    this.loadingMore = true; this.loadMoreError = null; this.#updatePager();
    try { return await this.app.run(this.moreLane, signal => this.#appendPage(current, this.page, signal)); }
    catch (error) { this.loadingMore = false; if (interrupted(error)) return false; this.loadMoreError = failureText(error); this.#updatePager(); return false; }
  }

  async #appendPage(current, before, signal) {
    let next = await fetchLoadedPages(this.app.reader, current, before, signal, true);
    if (this.#facetsStale(current)) next = await fetchLoadedPages(this.app.reader, this.#currentSpec(), next, signal);
    this.loadingMore = false; this.loadMoreError = null;
    if (this.held.hasPending) { this.wantsMore = true; this.#updatePager(); return false; }
    this.wantsMore = this.page !== before || next.olderFrom !== null || next.pageBuckets.length <= before.pageBuckets.length;
    if (this.page === before) this.page = this.#facetCache.has(this.#facetKey()) ? this.#applyCachedFacets(next) : next;
    if (!this.page) return false;
    this.next = this.page.next; this.#planMore(); this.render("passive");
    if (!this.wantsMore) this.#scheduleAutoFill();
    return this.page.pageBuckets.length > before.pageBuckets.length;
  }

  #canAutoFill() { return Boolean(this.next) && !this.loadingMore && !this.loadMoreError && this.autoFills < maxAutoFills; }
  #scheduleAutoFill() {
    if (!this.#canAutoFill() || this.#raf !== null || typeof window?.requestAnimationFrame !== "function") return;
    this.#raf = window.requestAnimationFrame(() => { this.#raf = null; if (this.#canAutoFill() && pagerNearBottom(preloadMarginPx)) { this.autoFills += 1; void this.loadMore(); } });
  }

  #updatePager() {
    if (!this.page || this.page.kind === "integrations") return setPager({hasMore: false});
    setPager({hasMore: Boolean(this.next), loading: this.loadingMore || this.wantsMore, error: this.loadMoreError, ...pageCounts(this.page.kind, this.page.data)});
  }

  render(mode = "passive") {
    if (!this.page) return;
    const view = renderMainPane(this, mode);
    this.next = view.next;
    if (mode !== "scroll") this.#summarize(view);
    if (mode === "enter") ui.mainHeading.focus();
  }

  #summarize({status = ""}) {
    this.#updatePager();
    if (this.readError) return setStatus(failureText(this.readError, true, "shown"), true);
    setStatus(this.page.olderFrom === null || this.page.kind === "rounds" ? status : "The last rows can be older. Reading them again…");
  }

  #failed(error, mode) {
    if (interrupted(error)) throw error;
    if (settledFailure(error)) this.app.cache.forgetTickets();
    const isPassive = mode === "passive" && !settledFailure(error), place = placeOf(this.app.state);
    if (isPassive && this.#listed === place) { this.readError = error; setStatus(failureText(error, true, "shown"), true); throw error; }
    this.clear(place);
    if (this.app.state.surface === "project" && this.app.state.tab === "media") this.app.countReviews(null);
    ui.toolbar.replaceChildren(); ui.list.replaceChildren(note(failureText(error, true, "empty"), "warning"));
    setPager({hasMore: false}); setStatus("");
    if (mode === "enter") ui.mainHeading.focus();
    if (isPassive) throw error;
    return settledFailure(error) ? true : error;
  }

  #fetchTriage(triage, signal) { return fetchAllRows(this.app.reader, c => paths.triage(triage.project_id, triage.id, c), "decodeTriages", {project_id: triage.project_id, parent_id: triage.id}, signal); }
  loadTriageMembers(triage) { return loadTriageMembersFor(this, triage, (t, s) => this.#fetchTriage(t, s)); }
}
