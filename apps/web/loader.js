import {cachePageFacets, cachedRead, fetchProjectFacets, mergeFacets} from "./cache.js";
import {AccessRequired, CapabilityRefused, CursorReset, ReadRefused, TemporaryReadFailure, readResponse} from "./read.js";
import {describe, scopedKey, scopedParts} from "./routes.js";

export {cachePageFacets, fetchProjectFacets, mergeFacets};

export const deadlineMilliseconds = 15000;
const capabilityNames = {
  projects_read: "Project reading", tickets_read: "Ticket reading", epics_read: "Epic reading",
  ticket_detail_read: "Ticket detail reading", needs_you_read: "Needs You reading", agents_read: "Agent reading",
};
const categoryAliases = {cancelled: "canceled", completed: "done", in_progress: "active", working: "active", in_review: "review"};
const closedCategories = new Set(["done", "canceled"]);

/** A capability this browser grant does not include for one project. */
export class Unavailable extends Error {
  constructor(capability, fresh) { super(`${capabilityNames[capability] ?? "This read"} is not granted for this project.`); this.capability = capability; this.fresh = fresh; }
}

const pathname = path => new URL(path, "https://checklist.invalid").pathname;

/** Decoded scoped reads over the ETag cache, with capability memory and cursor-reset restart. */
export class Reader {
  #missing = new Map();
  constructor(cache, core) { this.cache = cache; this.core = core; }
  clear() { this.#missing.clear(); }

  #check(info) {
    if (info?.project && this.#missing.get(info.project)?.has(info.capability)) throw new Unavailable(info.capability, false);
  }

  #refused(info, error) {
    if (!(error instanceof CapabilityRefused) || !info) return error;
    if (info.project) { const known = this.#missing.get(info.project) ?? new Set(); known.add(info.capability); this.#missing.set(info.project, known); }
    return new Unavailable(info.capability, true);
  }

  /** Read and decode one projection. Returns {data, revalidated}. */
  async json(path, decoder, scope, signal) {
    const info = describe(path);
    this.#check(info);
    try {
      const {text, revalidated} = await cachedRead(this.cache, path, signal);
      signal.throwIfAborted();
      return {data: JSON.parse(this.core[decoder](text, JSON.stringify(scope))), revalidated};
    } catch (error) { throw this.#refused(info, error); }
  }

  /** Read one page from `build(cursor)`, restarting from page 1 once on CURSOR_RESET. */
  async page(build, cursor, decoder, scope, signal) {
    try { return {...await this.json(build(cursor), decoder, scope, signal), cursor, reset: false}; }
    catch (error) {
      if (!(error instanceof CursorReset) || !cursor) throw error;
      const route = pathname(build(null));
      this.cache.invalidate((_, path) => pathname(path) === route);
      return {...await this.json(build(null), decoder, scope, signal), cursor: null, reset: true};
    }
  }

  /** Read one exact authorized plain-text message. Never cached. */
  async text(path, signal) {
    const info = describe(path);
    this.#check(info);
    try { return (await readResponse(path, signal, {type: "text/plain"})).text; }
    catch (error) { throw this.#refused(info, error); }
  }
}

/** One cancellable read slot with the shared 15-second page deadline. */
export class Lane {
  #controller = null;
  get busy() { return this.#controller !== null; }

  async run(operation) {
    this.#controller?.abort();
    const controller = new AbortController();
    this.#controller = controller;
    const timer = setTimeout(() => controller.abort(new TemporaryReadFailure("Timed out")), deadlineMilliseconds);
    try { return await operation(controller.signal); }
    finally { clearTimeout(timer); if (this.#controller === controller) this.#controller = null; }
  }

  abort() { this.#controller?.abort(); this.#controller = null; }
}

export const interrupted = error => error?.name === "AbortError" || error instanceof AccessRequired;
export const settledFailure = error => error instanceof Unavailable;

const refusedList = "The server refused this list, so this page cannot show what waits. Try Refresh, or look in the Mac app.";

const plans = {shown: "Showing earlier data; retrying.", empty: "Retrying…"};

/** Plain-language status for a failed read. Only a caller that reads again by itself names a `plan`: "shown" while the page still has earlier data, else "empty".
 * A list is no item that went away, and an empty page would say that nothing waits. */
export function failureText(error, isList = false, plan = null) {
  if (error instanceof Unavailable) return error.message;
  if (error instanceof TemporaryReadFailure) return `Checklist is temporarily unavailable. ${plans[plan] ?? "Try again in a moment."}`;
  if (error instanceof ReadRefused && error.status === 404) return isList ? refusedList : "This item is no longer available.";
  if (error instanceof ReadRefused && error.code) return `Checklist could not load this view (${error.code}).`;
  return "Checklist could not load this view. Try Refresh.";
}

/** Merge two pages of a ticket window without duplicating Triages or tickets. */
export function mergeTickets(base, addition) {
  const units = [];
  const triageIndex = new Map();
  const seenTickets = new Set();
  for (const unit of [...base.tickets_page.units, ...addition.tickets_page.units]) {
    if (unit.kind === "triage") {
      const key = scopedKey(unit.triage.project_id, unit.triage.id);
      if (triageIndex.has(key)) units[triageIndex.get(key)] = unit;
      else { triageIndex.set(key, units.length); units.push(unit); }
      continue;
    }
    const key = scopedKey(unit.ticket.project_id, unit.ticket.id);
    if (!seenTickets.has(key)) { seenTickets.add(key); units.push(unit); }
  }
  const facets = mergeFacets(base.tickets_page.facets, addition.tickets_page.facets);
  return {...addition, tickets_page: {...addition.tickets_page, units, facets}};
}

/** Merge two row-based pages without duplicating project-scoped rows. */
export function mergeRows(base, addition) {
  const seen = new Set();
  const rows = [...base.rows, ...addition.rows].filter(row => { const key = scopedKey(row.project_id, row.id); return !seen.has(key) && Boolean(seen.add(key)); });
  return {...addition, rows};
}

export const mergePage = (kind, base, addition) => kind === "tickets" ? mergeTickets(base, addition) : mergeRows(base, addition);
export const nextCursor = (kind, data) => { const src = kind === "tickets" ? data.tickets_page : data; return src.has_more ? src.next_cursor : null; };
export const pageCounts = (kind, data) => kind !== "tickets"
  ? {loaded: data.rows.length, total: null}
  : {loaded: data.tickets_page.units.filter(u => u.kind === "ticket").length, total: Number(data.tickets_page.counts.matched)};

/** Fetch all pages of a Triage member list (up to `maxPages`) and deduplicate rows. */
export async function fetchAllRows(reader, build, decoder, scope, signal, maxPages = 10) {
  let merged = null, cursor = null;
  for (let page = 0; page < maxPages; page += 1) {
    const result = await reader.page(build, cursor, decoder, scope, signal);
    merged = merged ? mergeRows(merged, result.data) : result.data;
    if (!(cursor = nextCursor("rows", merged))) break;
  }
  return merged?.rows ?? [];
}

const bucketSize = (kind, data) => kind === "tickets" ? data.tickets_page.units.length : data.rows.length;

export function makePage(kind, data, pagesLoaded, loadedPaths, meta = null) {
  const pageCursors = meta?.pageCursors ?? [null];
  const pageBuckets = meta?.pageBuckets ?? [data];
  const pageSizes = meta?.pageSizes ?? pageBuckets.map(bucket => bucketSize(kind, bucket));
  return {kind, data, pagesLoaded, loadedPaths, pageCursors, pageBuckets, pageSizes, next: nextCursor(kind, data), hasOlder: Boolean(meta?.hasOlder)};
}

function intersectingPages(pageSizes, top, bottom, rowHeight) {
  const hit = [];
  for (let idx = 0, cursorY = 0; idx < pageSizes.length; idx += 1) {
    const height = Math.max(1, pageSizes[idx]) * rowHeight;
    if (cursorY + height >= top && cursorY <= bottom) hit.push(idx);
    cursorY += height;
  }
  return hit;
}

/** Return the subset of loaded page indices intersecting the scroll viewport. */
export function visiblePageIndices(pageSizes, scrollTop, viewportHeight, rowHeight = 46, overscan = 10, maxPages = 3) {
  const totalPages = pageSizes?.length ?? 0;
  if (totalPages <= 1) return [0];
  if (!viewportHeight || viewportHeight <= 0) return [0, 1].slice(0, totalPages);
  const hit = intersectingPages(pageSizes, Math.max(0, scrollTop - overscan * rowHeight), scrollTop + viewportHeight + overscan * rowHeight, rowHeight);
  return hit.length ? hit.slice(0, maxPages) : [Math.min(totalPages - 1, Math.max(0, Math.floor(scrollTop / (50 * rowHeight))))];
}

/** A background read asks for at most this many pages. The longest project has 21 (1,032 tickets, 24 December 2026), see docs/server/web-client.md. */
export const backgroundPages = 30;

const unitsOf = (kind, data) => kind === "tickets" ? data.tickets_page.units : data.rows;
const withUnits = (kind, data, units) => kind === "tickets" ? {...data, tickets_page: {...data.tickets_page, units}} : {...data, rows: units};
const unitKey = unit => { const row = unit.ticket ?? unit.triage ?? unit; return `${unit.triage ? "triage" : ""}${scopedKey(row.project_id, row.id)}`; };

/** The rows of the loaded pages that stand after the last row that was read again. They stay, so that the owner keeps the place, although they can be older. */
function olderTail(kind, fresh, {pageBuckets, pageCursors, loadedPaths}) {
  const known = new Set(fresh.flatMap(data => unitsOf(kind, data).map(unitKey))), all = pageBuckets.flatMap(data => unitsOf(kind, data)), isKnown = unit => known.has(unitKey(unit));
  const kept = new Set(all.slice(all.findLastIndex(isKnown) + 1).filter(unit => !isKnown(unit)));
  return pageBuckets.map((data, at) => ({data: withUnits(kind, data, unitsOf(kind, data).filter(unit => kept.has(unit))), cursor: pageCursors[at], path: loadedPaths[at]})).filter(({data}) => unitsOf(kind, data).length);
}

/** One background read of the loaded pages: which page comes next, when it is over, and what the list has then. */
class Rereading {
  #isChanged;
  #hasEnded = false;
  #asked = 0;
  #resets = 0;
  #updates = {};
  #start = performance.now();

  constructor(current, existing, visible, limit) {
    const {pageBuckets, pageCursors, loadedPaths, next} = existing, last = Math.max(...visible);
    Object.assign(this, {current, existing, visible, limit, wanted: last > 1 ? Math.max(pageBuckets.length, last + 1) : last + 1});
    this.pages = pageBuckets.map((data, at) => ({data, cursor: pageCursors[at] ?? null, path: loadedPaths?.[at]}));
    this.ahead = [...pageCursors, next];
    // A read that ended early left older rows. Their pages do not fit the ones before, so this read goes through all of them.
    this.#isChanged = Boolean(existing.hasOlder);
    this.at = this.#isChanged || (current.refreshFacets && current.kind === "tickets") ? 0 : Math.min(...visible);
  }

  get cursor() { return this.at ? this.ahead[this.at] : null; }
  get isDone() { return this.#hasEnded || this.at >= this.wanted; }
  /** A refused cursor costs two requests. After a third change, or half of the deadline, the next background read goes on. */
  get isSpent() { return this.#asked + (this.at ? 2 : 1) > this.limit || this.#resets > 2 || performance.now() - this.#start > deadlineMilliseconds / 2; }

  take({data, reset}) {
    const {kind, build, refreshFacets} = this.current;
    this.#asked += reset ? 2 : 1;
    if (reset) [this.at, this.#isChanged, this.#resets] = [0, true, this.#resets + 1];
    this.pages[this.at] = {data, cursor: this.cursor, path: build(this.cursor)};
    if (kind === "tickets") Object.assign(this.#updates, {counts: data.tickets_page.counts}, refreshFacets && !this.at ? {facets: data.tickets_page.facets} : {});
    this.#goOn(nextCursor(kind, data));
  }

  /** While each cursor is the known one, nothing changed, and only the pages in view are read. */
  #goOn(following) {
    const next = this.at + 1;
    this.#hasEnded = !following;
    this.#isChanged ||= next < this.ahead.length && following !== this.ahead[next];
    this.ahead[next] = following;
    this.at = this.#isChanged || this.#hasEnded ? next : this.visible.find(index => index > this.at) ?? this.wanted;
  }

  result() {
    const {kind, build} = this.current;
    if (this.#isChanged || this.#hasEnded) this.pages.length = Math.min(this.at, this.pages.length);
    const fresh = this.pages.length;
    if (this.#isChanged && !this.isDone) this.#keepTail(build);
    const merged = this.pages.reduce((all, {data}) => all ? mergePage(kind, all, data) : data, null);
    return makePage(kind, kind === "tickets" ? {...merged, tickets_page: {...merged.tickets_page, ...this.#updates}} : merged, this.pages.length, this.pages.map(page => page.path),
      {pageCursors: this.pages.map(page => page.cursor), pageBuckets: this.pages.map(page => page.data), hasOlder: this.pages.length > fresh});
  }

  /** The kept rows go on from the last page that was read, so the next read starts there and not at the top. */
  #keepTail(build) {
    const [first, ...others] = olderTail(this.current.kind, this.pages.map(page => page.data), this.existing);
    if (first) this.pages.push({...first, cursor: this.cursor, path: build(this.cursor)}, ...others);
  }
}

/**
 * Read the loaded pages in view again, from `visible` indices. Every cursor belongs to one state of the data. So after a change the pages follow each other
 * from the first one, up to all that were loaded, or only to those in view while the owner is on the first two. A change in between starts again from the top.
 * When the read ends early, the rows after it stay as they were.
 */
export async function fetchViewportPages(reader, current, existing, visible, signal, limit = backgroundPages) {
  const run = new Rereading(current, existing, visible, limit);
  while (!run.isDone && !run.isSpent) run.take(await reader.page(current.build, run.cursor, current.decoder, current.scope, signal));
  return run.result();
}

/** Load the pages in view again on a passive refresh, or page 1 of a place. */
export async function loadSurfacePage(reader, current, existing, mode, vp, signal) {
  if (mode === "passive" && existing?.kind === current.kind && (existing.pagesLoaded ?? 1) > 1) {
    return fetchViewportPages(reader, current, existing, visiblePageIndices(existing.pageSizes, vp.scrollTop, vp.height, vp.rowHeight, vp.overscan), signal);
  }
  const {data} = await reader.page(current.build, null, current.decoder, current.scope, signal);
  return makePage(current.kind, data, 1, [current.build(null)], {pageCursors: [null], pageBuckets: [data]});
}

/** Append one continuation bucket onto an accumulated page state. */
export function appendPageBucket(existing, kind, path, cursor, data) {
  const merged = mergePage(kind, existing.data, data);
  const pageCursors = [...(existing.pageCursors ?? [null]), cursor];
  const pageBuckets = [...(existing.pageBuckets ?? [existing.data]), data];
  return makePage(kind, merged, (existing.pagesLoaded ?? 1) + 1, [...(existing.loadedPaths ?? []), path], {pageCursors, pageBuckets});
}

const normalizedCategory = t => { const r = categoryAliases[t.status_category] ?? t.status_category; return t.readiness === "draft" && r === "queued" ? "draft" : r; };
const scopedId = value => scopedParts(value)?.[1] || value || "";
const canFilterDelta = filters => !filters?.text && (!filters?.assignee || filters.assignee === "all");
const matchesGroupFilter = (filterValue, actual) => { const want = scopedId(filterValue); return !want || want === "all" ? true : want === "none" ? !actual : actual === want; };
const matchesAssigneeFilter = (ticket, assignee) => !assignee || assignee === "all" ? true : assignee === "unassigned" ? !ticket.actual_assignee : assignee === "agent" && Boolean(ticket.actual_assignee);

function matchesFacetFilters(ticket, filters) {
  const tag = scopedId(filters?.tag);
  if (tag && tag !== "all" && !(ticket.tags ?? []).some(item => item.id === tag)) return false;
  return matchesGroupFilter(filters?.epic, ticket.epic_id) && matchesGroupFilter(filters?.triage, ticket.triage_id) && matchesAssigneeFilter(ticket, filters?.assignee);
}

const specialStatusChecks = {
  archived: t => Boolean(t.archived), draft: (t, _r, closed) => t.readiness === "draft" && !closed,
  ready: (t, raw) => t.readiness === "ready" && raw === "queued", queued: (t, raw) => raw === "queued" || (raw === "draft" && t.readiness === "draft"),
};

function matchesStatusFilter(ticket, status, closed) {
  if (status === "all") return true;
  const raw = categoryAliases[ticket.status_category] ?? ticket.status_category;
  if (status !== "active" && ticket.status_id === status) return true;
  return specialStatusChecks[status] ? specialStatusChecks[status](ticket, raw, closed) : raw === status;
}

/** True when `ticket` satisfies the active non-text ticket view filters. */
export function ticketMatchesFilters(ticket, filters) {
  const raw = categoryAliases[ticket.status_category] ?? ticket.status_category;
  const closed = Boolean(ticket.archived) || closedCategories.has(raw);
  return closed === Boolean(filters?.archived) && matchesStatusFilter(ticket, scopedId(filters?.status) || "all", closed) && matchesFacetFilters(ticket, filters);
}

function groupChanged(next, prev, group) {
  if (next.triage_id !== prev.triage_id) return true;
  const statusChanged = normalizedCategory(next) !== normalizedCategory(prev) || next.status_name !== prev.status_name || next.status_id !== prev.status_id || Boolean(next.archived) !== Boolean(prev.archived);
  return prev.triage_id ? statusChanged : group === "epic" ? next.epic_id !== prev.epic_id : group === "status" && statusChanged;
}

const orderChanged = (next, prev, order) => order === "priority" ? next.priority !== prev.priority || next.order !== prev.order
  : order === "updated_desc" ? next.updated_at !== prev.updated_at : order === "manual" && next.order !== prev.order;
const orderOrGroupChanged = (next, prev, filters) => groupChanged(next, prev, filters.group || "status") || orderChanged(next, prev, filters.order || "manual");

function patchUnitList(units, returned, requested, filters) {
  const existingKeys = new Set(), nextUnits = [];
  let updated = 0, removed = 0;
  for (const unit of units) {
    if (unit.kind !== "ticket") { nextUnits.push(unit); continue; }
    const key = scopedKey(unit.ticket.project_id, unit.ticket.id);
    existingKeys.add(key);
    if (!requested.has(key)) { nextUnits.push(unit); continue; }
    const fresh = returned.get(key);
    if (!fresh || !ticketMatchesFilters(fresh, filters)) { if (unit.ticket.triage_id) return null; removed += 1; continue; }
    if (orderOrGroupChanged(fresh, unit.ticket, filters)) return null;
    updated += 1;
    nextUnits.push({kind: "ticket", ticket: fresh});
  }
  return {existingKeys, nextUnits, updated, removed};
}

function buildDeltaCounts(prevCounts, deltaCounts, removed, crossProject = false) {
  const nextMatched = Math.max(0, Number(prevCounts.matched) - removed);
  const useDelta = !crossProject && Boolean(deltaCounts);
  const nextScoped = useDelta ? Math.max(nextMatched, Number(deltaCounts.scoped)) : Math.max(nextMatched, Number(prevCounts.scoped));
  return {scoped: String(nextScoped), matched: String(nextMatched), categories: useDelta ? (deltaCounts.categories ?? prevCounts.categories) : prevCounts.categories};
}

/** Patch a loaded tickets page in place from a `?ids=` delta response. */
export function applyTicketDeltas(pageData, deltaData, requestedKeys, filters, options = null) {
  if (!canFilterDelta(filters)) return {applied: false, reason: "unsupported_filter"};
  const returned = new Map((deltaData?.tickets_page?.units ?? []).filter(u => u.kind === "ticket").map(u => [scopedKey(u.ticket.project_id, u.ticket.id), u.ticket]));
  const requested = new Set(requestedKeys);
  const patched = patchUnitList(pageData.tickets_page.units, returned, requested, filters);
  if (!patched) return {applied: false, reason: "order_or_group_changed"};
  for (const key of requested) {
    if (!patched.existingKeys.has(key) && returned.has(key) && ticketMatchesFilters(returned.get(key), filters)) return {applied: false, reason: "membership_entered"};
  }
  const crossProject = Boolean(options?.crossProject) || (pageData.tickets_page.project_id ?? null) !== (deltaData?.tickets_page?.project_id ?? null);
  const counts = buildDeltaCounts(pageData.tickets_page.counts, deltaData?.tickets_page?.counts, patched.removed, crossProject);
  return {applied: true, data: {...pageData, tickets_page: {...pageData.tickets_page, units: patched.nextUnits, counts}}, updated: patched.updated, removed: patched.removed};
}

const bucketTicketKeys = bucket => new Set((bucket?.tickets_page?.units ?? []).filter(u => u.kind === "ticket").map(u => scopedKey(u.ticket.project_id, u.ticket.id)));

/** Patch accumulated page + individual page buckets in place from a `?ids=` delta payload. */
export function patchPageBuckets(page, deltaData, requestedKeys, filters, options = null) {
  const patched = applyTicketDeltas(page.data, deltaData, requestedKeys, filters, options);
  if (!patched.applied) return null;
  const pageBuckets = [];
  for (const bucket of page.pageBuckets ?? []) {
    const present = bucketTicketKeys(bucket), localKeys = requestedKeys.filter(key => present.has(key));
    if (!localKeys.length) { pageBuckets.push(bucket); continue; }
    const next = applyTicketDeltas(bucket, deltaData, localKeys, filters, options);
    if (!next.applied) return null;
    pageBuckets.push(next.data);
  }
  return {...page, data: patched.data, pageBuckets, pageSizes: pageBuckets.map(b => b.tickets_page.units.length)};
}
