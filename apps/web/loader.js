import {cachePageFacets, cachedRead, fetchProjectFacets, mergeFacets} from "./cache.js";
import {categoryAliases, ticketMatchesFilters} from "./filters-view.js";
import {hasSourceFilterFields} from "./integrations-filter.js";
import {AccessRequired, CapabilityRefused, CursorReset, ReadRefused, TemporaryReadFailure, readResponse} from "./read.js";
import {describe, scopedKey} from "./routes.js";

export {cachePageFacets, fetchProjectFacets, mergeFacets, ticketMatchesFilters};

export const deadlineMilliseconds = 15000;
const capabilityNames = {
  projects_read: "Project reading", tickets_read: "Ticket reading", epics_read: "Epic reading",
  ticket_detail_read: "Ticket detail reading", needs_you_read: "Needs You reading", agents_read: "Agent reading", media_read: "Media review",
};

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

  /** Read one page from `build(cursor)`, restarting from page 1 once on CURSOR_RESET, unless it is too late for that. */
  async page(build, cursor, decoder, scope, signal, mayRestart = () => true) {
    try { return {...await this.json(build(cursor), decoder, scope, signal), cursor, reset: false}; }
    catch (error) {
      if (!(error instanceof CursorReset) || !cursor || !mayRestart()) throw error;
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

export function makePage(kind, data, pagesLoaded, loadedPaths, meta = null) {
  const pageCursors = meta?.pageCursors ?? [null];
  const pageBuckets = meta?.pageBuckets ?? [data];
  return {kind, data, pagesLoaded, loadedPaths, pageCursors, pageBuckets, next: nextCursor(kind, data), olderFrom: meta?.olderFrom ?? null};
}

/** One part of a background read asks for at most this many pages. Why this number: docs/server/web-client.md. */
export const backgroundPages = 30;

/**
 * One part of a background read: its requests, and half of the deadline, because a read that runs into the deadline loses everything. Several reads can share
 * it, also at the same time. So it counts a page before it asks for it.
 */
export class ReadPart {
  #left;
  #end;

  constructor(requests = backgroundPages, milliseconds = deadlineMilliseconds / 2) { [this.#left, this.#end] = [requests, performance.now() + milliseconds]; }

  get hasTime() { return performance.now() <= this.#end; }
  /** Whether a page can still be asked for. Behind a cursor it can need two requests, because the cursor can be refused. */
  hasRoom(cursor) { return this.#left >= (cursor ? 2 : 1) && this.hasTime; }
  /** A list that the owner waits for starts again in any case. */
  mayRestart() { return true; }

  async page(reader, build, cursor, decoder, scope, signal) {
    this.#left -= cursor ? 2 : 1;
    const page = await reader.page(build, cursor, decoder, scope, signal, () => this.mayRestart());
    if (cursor && !page.reset) this.#left += 1;
    return page;
  }
}

/** One part of a search that goes on by itself. It asks for nothing after its time: a cursor that is refused then ends it with that refusal, and the next part
 * begins with the same cursor. */
export class SearchPart extends ReadPart {
  mayRestart() { return this.hasTime; }
}

/** Whether a list got any further. A failing page ends a read of a list without an error when it has older rows, and the next part tries again. */
export const isFurther = (list, before) => list.pagesLoaded !== before.pagesLoaded || list.olderFrom !== before.olderFrom || list.next !== before.next;

const unitsOf = (kind, data) => kind === "tickets" ? data.tickets_page.units : data.rows;
const withUnits = (kind, data, units) => kind === "tickets" ? {...data, tickets_page: {...data.tickets_page, units}} : {...data, rows: units};
const unitKey = unit => { const row = unit.ticket ?? unit.triage ?? unit; return `${unit.triage ? "triage" : ""}${scopedKey(row.project_id, row.id)}`; };

/** The rows of the loaded pages that stand after those that were read again. They stay, so that the owner keeps the place, although they can be older.
 * The last rows that were read show where that is. A row that came up from far below would show a wrong place, so the highest of five counts,
 * and never more rows go than were read. A part of a page joins the page after it, or the list would grow by a page with each change. */
function olderTail(kind, fresh, {pageBuckets, pageCursors, loadedPaths}) {
  const keys = fresh.flatMap(data => unitsOf(kind, data).map(unitKey)), known = new Set(keys), all = pageBuckets.flatMap(data => unitsOf(kind, data)), places = new Map(all.map((unit, at) => [unitKey(unit), at]));
  const from = Math.min(...keys.filter(key => places.has(key)).slice(-5).map(key => places.get(key)), keys.length);
  const kept = new Set(all.slice(from).filter(unit => !known.has(unitKey(unit))));
  const tail = pageBuckets.map((data, at) => ({data: withUnits(kind, data, unitsOf(kind, data).filter(unit => kept.has(unit))), cursor: pageCursors[at], path: loadedPaths[at]})).filter(({data}) => unitsOf(kind, data).length);
  while (tail.length > Math.max(1, pageBuckets.length - fresh.length)) {
    const [{data: part}] = tail.splice(0, 1);
    tail[0] = {...tail[0], data: withUnits(kind, tail[0].data, [...unitsOf(kind, part), ...unitsOf(kind, tail[0].data)])};
  }
  return tail;
}

/** One background read of the loaded pages: which page comes next, when it is over, and what the list has then. */
class Rereading {
  #isChanged = false;
  #hasEnded = false;
  #resets = 0;
  #updates = {};

  constructor(current, existing, isMore, part) {
    const {pageBuckets, pageCursors, loadedPaths, next, olderFrom} = existing;
    Object.assign(this, {current, existing, part, wanted: pageBuckets.length + (isMore ? 1 : 0)});
    this.pages = pageBuckets.map((data, at) => ({data, cursor: pageCursors[at] ?? null, path: loadedPaths?.[at]}));
    this.ahead = [...pageCursors, next];
    // A read that ended early left older rows. This one goes on there.
    this.start = olderFrom ?? (isMore ? pageBuckets.length : 0);
    this.at = current.refreshFacets && current.kind === "tickets" ? 0 : this.start;
  }

  get cursor() { return this.at ? this.ahead[this.at] : null; }
  get isDone() { return this.#hasEnded || this.at >= this.wanted; }
  /** After a third change, or without room for a page, the next part goes on. */
  get isSpent() { return this.#resets > 2 || !this.part.hasRoom(this.cursor); }
  /** Whether a failure is an early end too. What was read before it is kept, and the next part starts with the page that failed. */
  get canStop() { return (this.#isChanged && this.at > 0) || this.at === this.existing.olderFrom; }

  take({data, reset}) {
    const {kind, build, refreshFacets} = this.current;
    if (reset) [this.at, this.#isChanged, this.#resets] = [0, true, this.#resets + 1];
    this.pages[this.at] = {data, cursor: this.cursor, path: build(this.cursor)};
    if (kind === "tickets") Object.assign(this.#updates, {counts: data.tickets_page.counts}, refreshFacets && !this.at ? {facets: data.tickets_page.facets} : {});
    this.#goOn(nextCursor(kind, data));
  }

  /** A page that leads to the known cursor shows that nothing changed. Then the loaded pages are current, and only older rows or a further page are left to read. */
  #goOn(following) {
    const next = this.at + 1;
    this.#hasEnded = !following;
    this.#isChanged ||= this.at === this.existing.olderFrom || (next < this.ahead.length && following !== this.ahead[next]);
    this.ahead[next] = following;
    this.at = this.#isChanged || this.#hasEnded ? next : next <= this.start ? this.start : this.wanted;
  }

  result() {
    const {kind} = this.current, olderFrom = this.#cut(), merged = this.pages.reduce((all, {data}) => all ? mergePage(kind, all, data) : data, null);
    return makePage(kind, kind === "tickets" ? {...merged, tickets_page: {...merged.tickets_page, ...this.#updates}} : merged, this.pages.length, this.pages.map(page => page.path),
      {pageCursors: this.pages.map(page => page.cursor), pageBuckets: this.pages.map(page => page.data), olderFrom});
  }

  /** Ends the pages where the read ended, and gives the place from which the rows are older. Older rows start with the cursor of the last page that was read. */
  #cut() {
    if (!this.#isChanged && !this.#hasEnded) return this.existing.olderFrom;
    this.pages.length = Math.min(this.at, this.pages.length);
    const [first, ...others] = this.isDone ? [] : olderTail(this.current.kind, this.pages.map(page => page.data), this.existing);
    if (first) this.pages.push({...first, cursor: this.cursor, path: this.current.build(this.cursor)}, ...others);
    return first ? this.at : null;
  }
}

/**
 * Read the loaded pages again, and with `isMore` one further page. Every cursor belongs to one state of the data. So the first page tells whether anything changed,
 * and after a change all loaded pages follow each other. A change in between starts again from the top. Which rows are on the screen does not matter:
 * folded Triages and high rows make each guess of that wrong. When the read ends early, the rows after it stay as they were, and `olderFrom` says where the next part goes on.
 */
export async function fetchLoadedPages(reader, current, existing, signal, isMore = false, part = new ReadPart()) {
  const run = new Rereading(current, existing, isMore, part);
  while (!run.isDone && !run.isSpent) {
    try { run.take(await part.page(reader, current.build, run.cursor, current.decoder, current.scope, signal)); }
    catch (error) {
      if (!run.canStop || !(error instanceof TemporaryReadFailure || error instanceof ReadRefused)) throw error;
      break;
    }
  }
  return run.result();
}

/** Load the loaded pages again on a passive refresh, or page 1 of a place. */
export async function loadSurfacePage(reader, current, existing, mode, signal, part = new ReadPart()) {
  if (mode === "passive" && existing?.kind === current.kind && (existing.pagesLoaded ?? 1) > 1) return fetchLoadedPages(reader, current, existing, signal, false, part);
  const {data} = await part.page(reader, current.build, null, current.decoder, current.scope, signal);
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
const canFilterDelta = filters => !filters?.text && (!filters?.assignee || filters.assignee === "all");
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

function hasEnteredMembership(requested, existingKeys, returned, filters) {
  for (const key of requested) {
    if (!existingKeys.has(key) && returned.has(key) && ticketMatchesFilters(returned.get(key), filters)) return true;
  }
  return false;
}

/** Patch a loaded tickets page in place from a `?ids=` delta response. */
export function applyTicketDeltas(pageData, deltaData, requestedKeys, filters, options = null) {
  if (!canFilterDelta(filters)) return {applied: false, reason: "unsupported_filter"};
  const returned = new Map((deltaData?.tickets_page?.units ?? []).filter(u => u.kind === "ticket").map(u => [scopedKey(u.ticket.project_id, u.ticket.id), u.ticket]));
  if ([...returned.values()].some(ticket => !hasSourceFilterFields(ticket, filters))) return {applied: false, reason: "source_filter_ambiguous"};
  const requested = new Set(requestedKeys);
  const patched = patchUnitList(pageData.tickets_page.units, returned, requested, filters);
  if (!patched) return {applied: false, reason: "order_or_group_changed"};
  if (hasEnteredMembership(requested, patched.existingKeys, returned, filters)) return {applied: false, reason: "membership_entered"};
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
  return {...page, data: patched.data, pageBuckets};
}
