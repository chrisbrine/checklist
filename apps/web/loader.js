import {alignContinuationPath, cachePageFacets, cachedRead, canFilterDelta, fetchProjectFacets, mergeFacets} from "./cache.js";
import {hasSourceFilterFields, matchesSourceFilters} from "./integrations-filter.js";
import {AccessRequired, CapabilityRefused, CursorReset, ReadRefused, TemporaryReadFailure, deadlineMilliseconds, readResponse} from "./read.js";
import {describe, scopedKey, scopedParts} from "./routes.js";
import {encodeScope} from "./web-helpers.js";

export {cachePageFacets, deadlineMilliseconds, fetchProjectFacets, mergeFacets};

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
  /** Runs when the server's answer or its refusal does not fit this page, for example because the page is older than the server. */
  onMisfit = () => {};
  constructor(cache, core) { this.cache = cache; this.core = core; }
  clear() { this.#missing.clear(); }
  #check(info) { if (info?.project && this.#missing.get(info.project)?.has(info.capability)) throw new Unavailable(info.capability, false); }

  #refused(info, error) {
    if (!(error instanceof CapabilityRefused) || !info) return error;
    if (info.project) { const known = this.#missing.get(info.project) ?? new Set(); known.add(info.capability); this.#missing.set(info.project, known); }
    return new Unavailable(info.capability, true);
  }

  async json(path, decoder, scope, signal) {
    const info = describe(path);
    this.#check(info);
    try {
      const {text, revalidated} = await cachedRead(this.cache, path, signal);
      signal.throwIfAborted();
      return {data: this.#decoded(path, decoder, text, scope), revalidated};
    } catch (error) {
      const failure = Object.assign(this.#refused(info, error), {path}); // The live updates ask which list failed.
      if (!interrupted(failure) && ![Unavailable, CursorReset, TemporaryReadFailure, TypeError].some(kind => failure instanceof kind)) this.onMisfit();
      throw failure;
    }
  }

  /** An answer that cannot be read is forgotten. The next read sends no tag for it then, and cannot be told that nothing changed. */
  #decoded(path, decoder, text, scope) {
    try { return JSON.parse(this.core[decoder](text, encodeScope(this.core, scope))); }
    catch (error) { this.cache.invalidate((_, url) => url === path); throw error; }
  }

  async page(build, cursor, decoder, scope, signal, mayRestart = () => true) {
    try { return {...await this.json(build(cursor), decoder, scope, signal), cursor, reset: false}; }
    catch (error) {
      if (!(error instanceof CursorReset) || !cursor || !mayRestart()) throw error;
      const route = pathname(build(null));
      this.cache.invalidate((_, path) => pathname(path) === route);
      return {...await this.json(build(null), decoder, scope, signal), cursor: null, reset: true};
    }
  }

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
const refusedList = "The server refused this list, so this page cannot show what waits. Try Refresh.";
const plans = {shown: "Showing earlier data; retrying.", empty: "Retrying…"};
const notLoaded = (plan, code = "") => `Checklist could not load this view${code}.${plan === "shown" ? " Showing earlier data." : ""}`;

export function failureText(error, isList = false, plan = null) {
  if (error instanceof Unavailable) return error.message;
  if (error instanceof TemporaryReadFailure) return `Checklist is temporarily unavailable. ${plans[plan] ?? "Try again in a moment."}`;
  if (error instanceof ReadRefused && error.status === 404) return isList ? refusedList : "This item is no longer available.";
  if (error instanceof ReadRefused && error.code) return notLoaded(plan, ` (${error.code})`);
  return `${notLoaded(plan)} Try Refresh.`;
}

/** Index the loaded pages once. Keep the first ticket and the last Triage at its original position. */
function mergeTicketPages(pages) {
  const last = pages.at(-1), facets = pages.reduce((all, page) => mergeFacets(all, page.tickets_page.facets), null);
  const units = [], triageIndex = new Map(), seenTickets = new Set();
  for (const unit of pages.flatMap(page => page.tickets_page.units)) {
    if (unit.kind === "triage") {
      const key = scopedKey(unit.triage.project_id, unit.triage.id);
      if (triageIndex.has(key)) units[triageIndex.get(key)] = unit;
      else { triageIndex.set(key, units.length); units.push(unit); }
    } else {
      const key = scopedKey(unit.ticket.project_id, unit.ticket.id);
      if (!seenTickets.has(key)) { seenTickets.add(key); units.push(unit); }
    }
  }
  return {...last, tickets_page: {...last.tickets_page, units, facets}};
}

export const mergeTickets = (base, addition) => mergeTicketPages([base, addition]);

/** Merge two row-based pages without duplicating project-scoped rows. */
export function mergeRows(base, addition) {
  const seen = new Set();
  const rows = [...base.rows, ...addition.rows].filter(row => { const key = scopedKey(row.project_id, row.id); return !seen.has(key) && Boolean(seen.add(key)); });
  return {...addition, rows};
}

const mergePage = (kind, base, addition) => kind === "tickets" ? mergeTickets(base, addition) : mergeRows(base, addition);
export const nextCursor = (kind, data) => { const src = kind === "tickets" ? data.tickets_page : data; return src.has_more ? src.next_cursor : null; };
export const pageCounts = (kind, data) => kind !== "tickets"
  ? {loaded: data.rows.length, total: null}
  : {loaded: data.tickets_page.units.filter(u => u.kind === "ticket").length, total: Number(data.tickets_page.counts.matched)};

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
  return {
    kind, data, pagesLoaded, loadedPaths, pageCursors: meta?.pageCursors ?? [null],
    pageBuckets: meta?.pageBuckets ?? [data], next: nextCursor(kind, data), olderFrom: meta?.olderFrom ?? null,
  };
}

export const backgroundPages = 30;

export class ReadPart {
  #left;
  #end;
  constructor(requests = backgroundPages, milliseconds = deadlineMilliseconds / 2) { [this.#left, this.#end] = [requests, performance.now() + milliseconds]; }
  get hasTime() { return performance.now() <= this.#end; }
  hasRoom(cursor) { return this.#left >= (cursor ? 2 : 1) && this.hasTime; }
  mayRestart() { return true; }

  async page(reader, build, cursor, decoder, scope, signal) {
    this.#left -= cursor ? 2 : 1;
    const page = await reader.page(build, cursor, decoder, scope, signal, () => this.mayRestart());
    if (cursor && !page.reset) this.#left += 1;
    return page;
  }
}

export class SearchPart extends ReadPart { mayRestart() { return this.hasTime; } }
export const isFurther = (list, before) => list.pagesLoaded !== before.pagesLoaded || list.olderFrom !== before.olderFrom || list.next !== before.next;

const unitsOf = (kind, data) => kind === "tickets" ? data.tickets_page.units : data.rows;
const withUnits = (kind, data, units) => kind === "tickets" ? {...data, tickets_page: {...data.tickets_page, units}} : {...data, rows: units};
const unitKey = unit => { const row = unit.ticket ?? unit.triage ?? unit; return `${unit.triage ? "triage" : ""}${scopedKey(row.project_id, row.id)}`; };

function olderTail(kind, fresh, {pageBuckets, pageCursors, loadedPaths}) {
  const keys = fresh.flatMap(data => unitsOf(kind, data).map(unitKey)), known = new Set(keys);
  const all = pageBuckets.flatMap(data => unitsOf(kind, data)), places = new Map(all.map((unit, at) => [unitKey(unit), at]));
  const from = Math.min(...keys.filter(key => places.has(key)).slice(-5).map(key => places.get(key)), keys.length);
  const kept = new Set(all.slice(from).filter(unit => !known.has(unitKey(unit))));
  const tail = pageBuckets.map((data, at) => ({data: withUnits(kind, data, unitsOf(kind, data).filter(unit => kept.has(unit))), cursor: pageCursors[at], path: loadedPaths[at]})).filter(({data}) => unitsOf(kind, data).length);
  while (tail.length > Math.max(1, pageBuckets.length - fresh.length)) {
    const [{data: part}] = tail.splice(0, 1);
    tail[0] = {...tail[0], data: withUnits(kind, tail[0].data, [...unitsOf(kind, part), ...unitsOf(kind, tail[0].data)])};
  }
  return tail;
}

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
    this.start = olderFrom ?? (isMore ? pageBuckets.length : 0);
    this.at = current.refreshFacets && current.kind === "tickets" ? 0 : this.start;
  }

  get cursor() { return this.at ? this.ahead[this.at] : null; }
  get build() { return alignContinuationPath(this.current.build, this.at ? this.pages[this.at - 1]?.path : null); }
  get isDone() { return this.#hasEnded || this.at >= this.wanted; }
  get isSpent() { return this.#resets > 2 || !this.part.hasRoom(this.cursor); }
  get canStop() { return (this.#isChanged && this.at > 0) || this.at === this.existing.olderFrom; }

  take({data, reset}) {
    const {kind, refreshFacets} = this.current;
    if (reset) [this.at, this.#isChanged, this.#resets] = [0, true, this.#resets + 1];
    this.pages[this.at] = {data, cursor: this.cursor, path: this.build(this.cursor)};
    if (kind === "tickets") Object.assign(this.#updates, {counts: data.tickets_page.counts}, refreshFacets && !this.at ? {facets: data.tickets_page.facets} : {});
    this.#goOn(nextCursor(kind, data));
  }

  #goOn(following) {
    const next = this.at + 1;
    this.#hasEnded = !following;
    this.#isChanged ||= this.at === this.existing.olderFrom || (next < this.ahead.length && following !== this.ahead[next]);
    this.ahead[next] = following;
    this.at = this.#isChanged || this.#hasEnded ? next : next <= this.start ? this.start : this.wanted;
  }

  result() {
    const {kind} = this.current, olderFrom = this.#cut(), pageBuckets = this.pages.map(page => page.data);
    const merged = pageBuckets.length === 1 ? pageBuckets[0]
      : kind === "tickets" ? mergeTicketPages(pageBuckets) : pageBuckets.reduce(mergeRows);
    const hasUpdates = kind === "tickets" && Object.keys(this.#updates).length > 0;
    const data = hasUpdates ? {...merged, tickets_page: {...merged.tickets_page, ...this.#updates}} : merged;
    return makePage(kind, data, this.pages.length, this.pages.map(page => page.path),
      {pageCursors: this.pages.map(page => page.cursor), pageBuckets, olderFrom});
  }

  #cut() {
    if (!this.#isChanged && !this.#hasEnded) return this.existing.olderFrom;
    this.pages.length = Math.min(this.at, this.pages.length);
    const [first, ...others] = this.isDone ? [] : olderTail(this.current.kind, this.pages.map(page => page.data), this.existing);
    if (first) this.pages.push({...first, cursor: this.cursor, path: this.build(this.cursor)}, ...others);
    return first ? this.at : null;
  }
}

export async function fetchLoadedPages(reader, current, existing, signal, isMore = false, part = new ReadPart()) {
  const run = new Rereading(current, existing, isMore, part);
  while (!run.isDone && !run.isSpent) {
    try { run.take(await part.page(reader, run.build, run.cursor, current.decoder, current.scope, signal)); }
    catch (error) {
      if (!run.canStop || !(error instanceof TemporaryReadFailure || error instanceof ReadRefused)) throw error;
      break;
    }
  }
  return run.result();
}

export async function loadSurfacePage(reader, current, existing, mode, signal, part = new ReadPart()) {
  if (mode === "passive" && existing?.kind === current.kind && (existing.pagesLoaded ?? 1) > 1) return fetchLoadedPages(reader, current, existing, signal, false, part);
  const {data} = await part.page(reader, current.build, null, current.decoder, current.scope, signal);
  return makePage(current.kind, data, 1, [current.build(null)], {pageCursors: [null], pageBuckets: [data]});
}

export function appendPageBucket(existing, kind, path, cursor, data) {
  return makePage(kind, mergePage(kind, existing.data, data), (existing.pagesLoaded ?? 1) + 1, [...(existing.loadedPaths ?? []), path],
    {pageCursors: [...(existing.pageCursors ?? [null]), cursor], pageBuckets: [...(existing.pageBuckets ?? [existing.data]), data]});
}

export const categoryAliases = {cancelled: "canceled", completed: "done", in_progress: "active", working: "active", in_review: "review"};
const closedCategories = new Set(["done", "canceled"]);
const scopedId = value => scopedParts(value)?.[1] || value || "";
const matchesGroupFilter = (filterValue, actual) => { const want = scopedId(filterValue); return !want || want === "all" ? true : want === "none" ? !actual : actual === want; };

/** Normalized active tag IDs from either `tag_ids` array or legacy single `tag`. */
export function selectedTagIds(filters) {
  if (Array.isArray(filters?.tag_ids) && filters.tag_ids.length) return [...filters.tag_ids];
  return filters?.tag ? [filters.tag] : [];
}

function matchesAssignee(actual, filterVal) {
  if (!filterVal || filterVal === "all") return true;
  if (filterVal === "unassigned") return !actual;
  return filterVal === "agent" ? Boolean(actual) : actual === filterVal;
}

function matchesTags(ticket, filters) {
  const wanted = selectedTagIds(filters).map(scopedId).filter(id => id && id !== "all");
  if (!wanted.length) return true;
  const have = new Set((ticket.tags ?? []).map(item => item.id));
  const mode = filters?.tag_mode || "any";
  if (mode === "all") return wanted.every(id => have.has(id));
  return mode === "none" ? wanted.every(id => !have.has(id)) : wanted.some(id => have.has(id));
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

function matchesNonStatusFacets(ticket, filters) {
  return matchesTags(ticket, filters)
    && matchesGroupFilter(filters?.epic || filters?.epic_id, ticket.epic_id)
    && matchesGroupFilter(filters?.triage || filters?.triage_id, ticket.triage_id)
    && matchesAssignee(ticket.actual_assignee, filters?.actual_assignee || filters?.assignee)
    && matchesAssignee(ticket.planned_assignee, filters?.planned_assignee)
    && matchesSourceFilters(ticket, filters);
}

/** True when `ticket` satisfies the active non-text ticket view filters (including Trash, multi-tag modes and assignees). */
export function ticketMatchesFilters(ticket, filters) {
  const wantTrash = filters?.surface === "trash" || Boolean(filters?.trash);
  if (Boolean(ticket.trashed) !== wantTrash) return false;
  if (wantTrash) return matchesNonStatusFacets(ticket, filters);
  const raw = categoryAliases[ticket.status_category] ?? ticket.status_category;
  const closed = Boolean(ticket.archived) || closedCategories.has(raw);
  return closed === Boolean(filters?.archived)
    && matchesStatusFilter(ticket, scopedId(filters?.status) || "all", closed)
    && matchesNonStatusFacets(ticket, filters);
}

const normalizedCategory = t => { const r = categoryAliases[t.status_category] ?? t.status_category; return t.readiness === "draft" && r === "queued" ? "draft" : r; };

function groupChanged(next, prev, group) {
  if (next.triage_id !== prev.triage_id || Boolean(next.trashed) !== Boolean(prev.trashed)) return true;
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
  const nextMatched = Math.max(0, Number(prevCounts.matched) - removed), useDelta = !crossProject && Boolean(deltaCounts);
  const nextScoped = useDelta ? Math.max(nextMatched, Number(deltaCounts.scoped)) : Math.max(nextMatched, Number(prevCounts.scoped));
  return {scoped: String(nextScoped), matched: String(nextMatched), categories: useDelta ? (deltaCounts.categories ?? prevCounts.categories) : prevCounts.categories};
}

/** Patch a loaded tickets page in place from a `?ids=` delta response. */
export function applyTicketDeltas(pageData, deltaData, requestedKeys, filters, options = null) {
  if (!canFilterDelta(filters)) return {applied: false, reason: "unsupported_filter"};
  const returned = new Map((deltaData?.tickets_page?.units ?? []).filter(u => u.kind === "ticket").map(u => [scopedKey(u.ticket.project_id, u.ticket.id), u.ticket]));
  if ([...returned.values()].some(ticket => !hasSourceFilterFields(ticket, filters))) return {applied: false, reason: "source_filter_ambiguous"};
  const requested = new Set(requestedKeys), patched = patchUnitList(pageData.tickets_page.units, returned, requested, filters);
  if (!patched) return {applied: false, reason: "order_or_group_changed"};
  const entered = [...requested].some(key => !patched.existingKeys.has(key) && returned.has(key) && ticketMatchesFilters(returned.get(key), filters));
  if (entered) return {applied: false, reason: "membership_entered"};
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
