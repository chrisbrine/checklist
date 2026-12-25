import {Roster, rosterView} from "./agents-view.js";
import {deleteFacetEntries, resolveDeltaUpdates} from "./cache.js";
import {note, replace} from "./dom.js";
import {ticketToolbar} from "./filters-view.js";
import {inboxPage} from "./inbox-view.js";
import {announce, observePager, pagerNearBottom, renderTabs, scrollViewport, setPager, setStatus, ui} from "./layout.js";
import {Lane, Unavailable, cachePageFacets, failureText, fetchAllRows, fetchProjectFacets, fetchLoadedPages, interrupted, loadSurfacePage, nextCursor, pageCounts, patchPageBuckets, settledFailure} from "./loader.js";
import {epicRows, followReview, infoView, mediaPage} from "./project-view.js";
import {ReadRefused} from "./read.js";
import {paths, placeOf, scopedKey} from "./routes.js";
import {defaultRowHeight, ticketSections, virtualThreshold} from "./tickets-view.js";

const maxAutoFills = 12;
const preloadMarginPx = 450;

function spec(app, ticketOptions = null) {
  const {state} = app;
  const all = {allowed_projects: state.projects.map(project => project.id)};
  const local = {project_id: state.project};
  const name = app.projectName(state.project);
  const refreshFacets = ticketOptions?.facets !== "none";
  if (state.surface === "all") return {kind: "tickets", title: "All Tickets", build: c => paths.allTickets(state.filters, c, ticketOptions), decoder: "decodeAllTickets", scope: all, refreshFacets};
  if (state.surface === "inbox") return {kind: "inbox", title: "Needs You", build: c => paths.inbox(state.inbox, c), decoder: "decodeNeedsYou", scope: state.inbox.project ? {project_id: state.inbox.project} : all};
  if (state.surface === "agents") return {kind: "agents", title: "Agents", build: c => paths.roster(c), decoder: "decodeAgentsRoster", scope: all};
  if (state.tab === "epics") return {kind: "epics", title: `${name} · Epics`, build: c => paths.epics(state.project, c), decoder: "decodeEpics", scope: local};
  if (state.tab === "media") return {kind: "media", title: `${name} · Media review`, build: c => paths.mediaReviews(state.project, c), decoder: "decodeNeedsYou", scope: local};
  if (state.tab === "info") return {kind: "info", title: `${name} · Info`};
  return {kind: "tickets", title: `${name} · Tickets`, build: c => paths.tickets(state.project, state.filters, c, ticketOptions), decoder: "decodeRichTickets", scope: local, refreshFacets};
}

const views = {
  tickets: (data, app, viewport) => ({
    toolbar: ticketToolbar(app.state.filters, data.tickets_page.facets, f => app.filter(f), app.state.surface === "all" ? id => app.projectName(id) : null),
    nodes: ticketSections(data, {...app.listContext(), viewport}),
    next: nextCursor("tickets", data),
  }),
  epics: (data, app) => ({nodes: epicRows(data, app.listContext()), next: nextCursor("epics", data)}),
  inbox: inboxPage,
  media: mediaPage,
  agents: (data, app) => ({nodes: rosterView(data, app.listContext()), next: nextCursor("agents", data)}),
};

/** The middle list pane: one surface at a time with accumulated live infinite-scroll pagination. */
export class MainPane {
  constructor(app) {
    this.app = app;
    this.lane = new Lane(); this.moreLane = new Lane(); this.roster = new Roster(app); this.triageLane = new Lane();
    this.page = this.next = this.loadMoreError = this.viewportOverride = null;
    this.loadingMore = this.wantsMore = false; this.autoFills = 0; this.triageLoads = new Map();
  }
  #facetCache = new Map();
  #raf = null; #scrollRaf = null;
  #lastVirtualBand = null;
  /** The place whose content the list shows. While another one loads, the list still has the old one. */
  #listed = null;

  abort() {
    for (const lane of [this.lane, this.moreLane, this.roster.lane, this.triageLane]) lane.abort();
    this.loadingMore = false;
  }

  /** `place` is what the list shows from now on without a page: a refusal or Info. */
  clear(place = null) {
    this.page = this.next = this.loadMoreError = this.#lastVirtualBand = null;
    this.#listed = place; this.loadingMore = this.wantsMore = false; this.autoFills = 0; this.triageLoads.clear(); this.#facetCache.clear();
  }

  /** Forget cached project facets when taxonomy, epics or triages change (hook for live.js). */
  invalidateFacets(projectId = null) { deleteFacetEntries(this.#facetCache, projectId); }

  /** Fetch project facets from separate cacheable reads (hook for CL-694 / cold facet hydration). */
  async loadProjectFacets(project, signal) {
    const facets = await fetchProjectFacets(this.app.reader, project, signal);
    this.#facetCache.set(project, facets);
    return facets;
  }

  /** Current scroll viewport geometry for DOM virtualization, with the measured height of the Triages above the rows. */
  viewport() {
    return this.viewportOverride ?? {...scrollViewport(), rowHeight: defaultRowHeight, overscan: 10, threshold: virtualThreshold};
  }

  /** Attach IntersectionObserver and scroll listeners for dynamic live pagination and virtualization. */
  observeScroll() {
    observePager(preloadMarginPx, () => { void this.loadMore(); }, () => {
      this.autoFills = 0;
      this.#scheduleAutoFill();
      this.#scheduleVirtualRender();
    });
  }

  #scheduleVirtualRender() {
    if (this.page?.kind !== "tickets" || this.#scrollRaf !== null) return;
    const vp = this.viewport();
    if (!vp.height || this.page.data.tickets_page.units.length <= (vp.threshold ?? virtualThreshold)) return;
    const band = Math.floor(vp.scrollTop / ((vp.rowHeight ?? defaultRowHeight) * 4));
    if (band === this.#lastVirtualBand) return;
    const run = () => { this.#scrollRaf = null; const cur = this.viewport(); this.#lastVirtualBand = Math.floor(cur.scrollTop / ((cur.rowHeight ?? defaultRowHeight) * 4)); this.render("scroll"); };
    if (typeof window?.requestAnimationFrame === "function") this.#scrollRaf = window.requestAnimationFrame(run);
    else run();
  }

  #facetKey() { return this.app.state.surface === "project" ? this.app.state.project : "__all__"; }
  #currentSpec() { return spec(this.app, this.#facetCache.has(this.#facetKey()) ? {facets: "none"} : null); }
  #applyCachedFacets(page) { return cachePageFacets(this.#facetCache, this.#facetKey(), page); }

  /** Paths currently displayed, used to decide which live changes need a visible refresh. */
  paths() {
    const {state} = this.app, current = this.#currentSpec();
    if (current.kind === "info") return [paths.project(state.project), paths.policy(state.project), paths.taxonomy(state.project)];
    const loaded = this.page?.kind === current.kind && this.page.loadedPaths?.length ? this.page.loadedPaths : [current.build(null)];
    const machines = current.kind === "agents" ? this.roster.paths() : [];
    const triages = current.kind === "tickets" ? [...this.triageLoads.values()].map(e => paths.triage(e.triage.project_id, e.triage.id, null)) : [];
    return [...loaded, ...machines, ...triages];
  }

  /** Load the current surface. Passive refreshes throw on temporary failures and keep earlier data marked stale. */
  async load(mode) {
    if (mode === "enter" || mode === "initial") this.invalidateFacets(this.app.state.surface === "project" ? this.app.state.project : null);
    const current = this.#currentSpec();
    ui.mainHeading.textContent = current.title;
    renderTabs(this.app.state, nav => this.app.go(nav));
    // The list still shows the place before. Its pages are no start for a background read, a live change or more rows of this one.
    if (this.#listed && this.#listed !== placeOf(this.app.state)) this.page = this.next = null;
    if (mode !== "passive") this.#resetBeforeLoad();
    else if (document.hidden && this.page?.pagesLoaded > 1) return true; // Nobody sees this long list. The tab reads it when it is shown again.
    const readable = this.app.state.surface !== "project" || current.kind !== "tickets"
      || this.app.state.projects.find(p => p.id === this.app.state.project)?.tickets_readable;
    if (!readable) {
      this.lane.abort(); // A read of the place before would bring its list back under this heading.
      return this.#failed(new Unavailable("tickets_read", false), mode);
    }
    return this.app.run(this.lane, signal => current.kind === "info" ? this.#info(signal, mode) : this.#page(current, signal, mode));
  }

  async #applyDeltaBatch(updates, signal) {
    const {state} = this.app;
    let nextPage = this.page;
    for (const {projectId, ids} of updates) {
      try {
        const res = await this.app.reader.json(paths.ticketDelta(projectId, ids, state.filters), "decodeRichTickets", {project_id: projectId}, signal);
        nextPage = patchPageBuckets(nextPage, res.data, ids.map(id => scopedKey(projectId, id)), state.filters, {crossProject: state.surface === "all"});
      } catch (error) { if (error instanceof ReadRefused || error instanceof Unavailable) return false; throw error; }
      if (!nextPage) return false;
    }
    this.page = nextPage; this.render("passive"); this.#planMore(); return true;
  }

  /** Apply coalesced SSE deltas (`Map<selector, Map<ticketId, rev|null>>`) via `?ids=` or return false to reload. */
  async applyDeltas(deltas) {
    const updates = resolveDeltaUpdates(deltas, this.page, this.app.state, this);
    return !updates ? false : updates.length ? this.app.run(this.lane, signal => this.#applyDeltaBatch(updates, signal)) : true;
  }

  /** Apply SSE ticket ID deltas in place via `?ids=` without reloading pages. */
  async applyTicketDelta(projectId, ticketChanges, signal) {
    const ids = new Map((ticketChanges ?? []).map(item => [typeof item === "string" ? item : item?.id, null]).filter(([id]) => Boolean(id)));
    const updates = resolveDeltaUpdates(new Map([[projectId, ids]]), this.page, this.app.state, this);
    return !updates ? false : updates.length ? this.#applyDeltaBatch(updates, signal) : true;
  }

  #resetBeforeLoad() {
    this.moreLane.abort(); this.triageLane.abort();
    this.loadingMore = this.wantsMore = false; this.autoFills = 0; this.loadMoreError = this.#lastVirtualBand = null;
    this.triageLoads.clear(); setStatus("Loading…");
  }

  #facetsStale(current) { return current.kind === "tickets" && !current.refreshFacets && !this.#facetCache.has(this.#facetKey()); }

  async #page(current, signal, mode) {
    const before = this.page;
    try {
      let next = await loadSurfacePage(this.app.reader, current, this.page, mode, signal);
      if (this.#facetsStale(current)) next = await loadSurfacePage(this.app.reader, this.#currentSpec(), this.page, mode, signal);
      this.wantsMore ||= mode === "passive" && this.page !== before; // The owner got more rows in the meantime, which this read does not have.
      this.page = this.#applyCachedFacets(next);
      this.next = this.page.next; this.loadMoreError = null; this.#listed = placeOf(this.app.state);
      if (current.kind === "media") { this.app.countReviews(this.page.data); followReview(this.app.detail, this.page.data); }
      if (mode === "passive" && current.kind === "agents") await this.roster.reload(signal);
      if (mode === "passive" && current.kind === "tickets") await this.#reloadTriages(signal);
      this.#planMore();
      this.render(mode);
      if (mode !== "passive") this.#scheduleAutoFill();
      return true;
    } catch (error) { return this.#failed(error, mode); }
  }

  /** After a read that ended early the rest comes first, and then the further rows that the owner asked for. */
  #planMore() {
    this.wantsMore &&= Boolean(this.next);
    if (this.page.olderFrom !== null) this.app.onOlder();
    else if (this.wantsMore) setTimeout(() => { if (this.wantsMore) void this.goOn(); }, 0);
  }

  /** Read the next part of a long list. */
  async goOn() {
    if (this.page && this.page.olderFrom !== null) return this.load("passive");
    return this.wantsMore && this.loadMore();
  }

  /** Fetch and append the next page dynamically without resetting scroll or focus. A wish that has to wait for older rows or a running read is kept. */
  async loadMore(manual = false) {
    if (!this.page || !this.next || this.loadingMore) return false;
    const current = this.#currentSpec();
    if (current.kind !== this.page.kind) return false;
    this.wantsMore = this.lane.busy || (this.page.olderFrom !== null && !manual);
    if (this.wantsMore) { this.#updatePager(); return false; }
    if (manual) this.autoFills = 0;
    this.loadingMore = true; this.loadMoreError = null;
    this.#updatePager();
    try { return await this.app.run(this.moreLane, signal => this.#appendPage(current, this.page, signal)); }
    catch (error) {
      this.loadingMore = false;
      if (interrupted(error)) return false;
      this.loadMoreError = failureText(error);
      this.#updatePager();
      return false;
    }
  }

  async #appendPage(current, before, signal) {
    let next = await fetchLoadedPages(this.app.reader, current, before, signal, true);
    if (this.#facetsStale(current)) next = await fetchLoadedPages(this.app.reader, this.#currentSpec(), next, signal);
    this.loadingMore = false; this.loadMoreError = null;
    this.wantsMore = this.page !== before || next.olderFrom !== null || next.pageBuckets.length <= before.pageBuckets.length; // The read can also end just before the further page.
    if (this.page === before) this.page = this.#facetCache.has(this.#facetKey()) ? this.#applyCachedFacets(next) : next;
    if (!this.page) return false;
    this.next = this.page.next;
    this.#planMore();
    this.render("passive");
    if (!this.wantsMore) this.#scheduleAutoFill();
    return this.page.pageBuckets.length > before.pageBuckets.length;
  }

  #canAutoFill() { return Boolean(this.next) && !this.loadingMore && !this.loadMoreError && this.autoFills < maxAutoFills; }

  #scheduleAutoFill() {
    if (!this.#canAutoFill() || this.#raf !== null || typeof window?.requestAnimationFrame !== "function") return;
    this.#raf = window.requestAnimationFrame(() => {
      this.#raf = null;
      if (this.#canAutoFill() && pagerNearBottom(preloadMarginPx)) { this.autoFills += 1; void this.loadMore(); }
    });
  }

  #updatePager() {
    if (!this.page) return setPager({hasMore: false});
    setPager({hasMore: Boolean(this.next), loading: this.loadingMore || this.wantsMore, error: this.loadMoreError, ...pageCounts(this.page.kind, this.page.data)});
  }

  #view(viewport) { return views[this.page.kind](this.page.data, this.app, viewport); }

  /** Rows that are off the screen are left out. Which ones depends on the height of the Triages above them. After a change that can be another one than in `seen`. */
  #placeRows(seen, drawn) {
    const now = this.viewport();
    if (now.triagesHeight !== seen.triagesHeight && ui.list.querySelector(".virtual-spacer")) replace(ui.list, this.#view(now).nodes, {passive: true, scroll: true, ...drawn});
  }

  /** Render the accumulated pages again without a read, keeping focus and scroll. */
  render(mode = "passive") {
    if (!this.page) return;
    const scroll = mode === "scroll", passive = mode === "passive" || mode === "filter" || scroll;
    const seen = this.viewport(), view = this.#view(seen), drawn = {announce, placed: () => this.app.deck.place()};
    if (!scroll && (mode !== "passive" || !ui.toolbar.contains(document.activeElement))) replace(ui.toolbar, [view.toolbar], {passive, announce});
    replace(ui.list, view.nodes, {passive, scroll, ...drawn});
    this.#placeRows(seen, drawn);
    this.next = view.next;
    if (!scroll) { this.#updatePager(); setStatus(this.page.olderFrom === null ? view.status ?? "" : "The last rows can be older. Reading them again…"); }
    if (mode === "enter") ui.mainHeading.focus();
  }

  #failed(error, mode) {
    if (interrupted(error)) throw error;
    const isPassive = mode === "passive" && !settledFailure(error), place = placeOf(this.app.state);
    if (isPassive && this.#listed === place) { setStatus(failureText(error, true, "shown"), true); throw error; }
    this.clear(place);
    if (this.app.state.surface === "project" && this.app.state.tab === "media") this.app.countReviews(null);
    ui.toolbar.replaceChildren(); ui.list.replaceChildren(note(failureText(error, true, "empty"), "warning"));
    setPager({hasMore: false}); setStatus("");
    if (mode === "enter") ui.mainHeading.focus();
    if (isPassive) throw error;
    return settledFailure(error) ? true : error;
  }

  async #readInfoPart(project, path, decoder, signal) {
    try { return {value: await this.app.reader.json(path, decoder, {project_id: project}, signal), failure: null}; }
    catch (error) {
      if (interrupted(error)) throw error;
      return {value: {error: failureText(error, false, "empty")}, failure: settledFailure(error) ? null : error};
    }
  }

  async #info(signal, mode) {
    const project = this.app.state.project, parts = {};
    let failure = null;
    for (const [name, path, decoder] of [
      ["project", paths.project(project), "decodeProjectDetail"], ["policy", paths.policy(project), "decodePolicy"],
      ["taxonomy", paths.taxonomy(project), "decodeTaxonomy"],
    ]) {
      const res = await this.#readInfoPart(project, path, decoder, signal);
      parts[name] = res.value;
      failure ??= res.failure;
    }
    this.clear(placeOf(this.app.state));
    ui.toolbar.replaceChildren();
    replace(ui.list, infoView(parts, this.app.shelf), {passive: mode === "passive", announce, placed: () => this.app.deck.place()});
    setPager({hasMore: false});
    setStatus(failure ? failureText(failure, false, "empty") : "", Boolean(failure));
    if (mode === "enter") ui.mainHeading.focus();
    if (failure && mode === "passive") throw failure;
    return failure ?? true;
  }

  /** Fetch all member tickets for one expanded Triage when its members were only partially loaded. */
  async loadTriageMembers(triage) {
    if (!triage || triage.partial) return;
    const key = scopedKey(triage.project_id, triage.id), existing = this.triageLoads.get(key);
    if (existing?.status === "loading") return;
    this.triageLoads.set(key, {triage, status: "loading", rows: existing?.rows ?? [], error: null});
    this.render("passive");
    await this.app.run(this.triageLane, signal => this.#fetchTriageMembers(key, triage, signal)).catch(error => {
      const cur = !interrupted(error) && this.triageLoads.get(key);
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
      catch (error) { if (interrupted(error)) throw error; this.triageLoads.set(key, {...entry, status: "error", error: failureText(error)}); }
    }
  }
}
