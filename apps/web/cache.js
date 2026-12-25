import {readResponse} from "./read.js";
import {cacheable, describe, normalize, paths, projectSelector} from "./routes.js";

export const maxEntries = 64;
export const maxBytes = 24 * 1024 * 1024;
const auxLimits = {maxEntries: 4, maxBytes: 8 * 1024 * 1024};
const strongTag = /^"[\x21\x23-\x7e]*"$/;
const deltaOnlyClasses = new Set(["tickets", "triages", "epics", "history"]);
const facetKeys = ["statuses", "tags", "epics", "triages"];

function emptyStats() {
  return {requests: 0, revalidated: 0, fullReads: 0, bytesReceived: 0, bytesSaved: 0, evictions: 0};
}

/** In-page memory of the last permitted representations, keyed by URL, session and decoder. */
export class ProjectionCache {
  #primary = {map: new Map(), bytes: 0, maxEntries, maxBytes};
  #aux = {map: new Map(), bytes: 0, ...auxLimits};
  #stats = emptyStats();

  constructor(decoderVersion, limits = {}) {
    this.decoderVersion = decoderVersion;
    this.sessionGeneration = 0;
    this.#primary.maxEntries = limits.maxEntries ?? maxEntries;
    this.#primary.maxBytes = limits.maxBytes ?? maxBytes;
  }

  get size() { return this.#primary.map.size; }
  get bytes() { return this.#primary.bytes; }

  get stats() {
    const s = this.#stats;
    return {
      ...s,
      hitRate: s.requests > 0 ? s.revalidated / s.requests : 0,
      entries: this.#primary.map.size,
      bytes: this.#primary.bytes,
    };
  }

  resetStats() { this.#stats = emptyStats(); }
  recordHit(bytes) { this.#stats.requests += 1; this.#stats.revalidated += 1; this.#stats.bytesSaved += bytes; }
  recordMiss(bytes) { this.#stats.requests += 1; this.#stats.fullReads += 1; this.#stats.bytesReceived += bytes; }
  key(path) { return `${normalize(path)}\n${this.sessionGeneration}\n${this.decoderVersion}`; }

  get(path) { return this.#touch(this.#primary, this.key(path)); }
  getAux(path) { return this.#touch(this.#aux, this.key(path)); }

  /** Remember one permitted representation for the current session generation. */
  put(path, etag, text, bytes, generation = this.sessionGeneration) {
    if (generation !== this.sessionGeneration) return;
    const key = this.key(path);
    this.#remove(this.#primary, key);
    if (!cacheable(path)) return;
    this.#store(this.#primary, key, {path, etag, text, bytes, info: describe(path)});
  }

  /** Auxiliary strong-ETag entry for routes excluded from `routes.cacheable` (e.g. `/v1/projects`). */
  putAux(path, etag, text, bytes, info, generation = this.sessionGeneration) {
    if (generation !== this.sessionGeneration) return;
    const key = this.key(path);
    this.#remove(this.#aux, key);
    this.#store(this.#aux, key, {path, etag, text, bytes, info});
  }

  #touch(bucket, key) {
    const entry = bucket.map.get(key);
    if (!entry) return null;
    bucket.map.delete(key);
    bucket.map.set(key, entry);
    return entry;
  }

  #store(bucket, key, entry) {
    if (!strongTag.test(entry.etag ?? "") || entry.bytes > bucket.maxBytes) return;
    bucket.map.set(key, entry);
    bucket.bytes += entry.bytes;
    for (const [evictKey] of bucket.map) {
      if (bucket.map.size <= bucket.maxEntries && bucket.bytes <= bucket.maxBytes) break;
      this.#remove(bucket, evictKey);
      this.#stats.evictions += 1;
    }
  }

  #remove(bucket, key) {
    const entry = bucket.map.get(key);
    if (!entry) return;
    bucket.bytes -= entry.bytes;
    bucket.map.delete(key);
  }

  /** Forget entries whose route matches `predicate(info, path)`, except the kept normalized paths. */
  invalidate(predicate, keep = new Set()) {
    for (const bucket of [this.#primary, this.#aux]) {
      for (const [key, entry] of [...bucket.map]) {
        if (!keep.has(normalize(entry.path)) && predicate(entry.info, entry.path)) this.#remove(bucket, key);
      }
    }
  }

  /** Drop everything and start a new session generation. */
  clear() {
    this.#primary.map.clear();
    this.#primary.bytes = 0;
    this.#aux.map.clear();
    this.#aux.bytes = 0;
    this.#stats = emptyStats();
    this.sessionGeneration += 1;
  }
}

async function revalidate(cache, path, signal, options, access) {
  const generation = cache.sessionGeneration;
  const entry = access.allow ? access.get() : null;
  const headers = entry ? {"If-None-Match": entry.etag} : {};
  let reply = await readResponse(path, signal, {...options, headers});
  current(cache, generation);
  if (reply.status === 304) {
    if (entry && reply.etag === entry.etag) {
      cache.recordHit(entry.bytes);
      return {text: entry.text, revalidated: true};
    }
    reply = await readResponse(path, signal, options);
    current(cache, generation);
    if (reply.status === 304) throw new Error("Checklist returned an unrequested 304");
  }
  if (access.allow) cache.recordMiss(reply.bytes);
  access.put(reply, generation);
  return {text: reply.text, revalidated: false};
}

/** Read `path`, revalidating a cached representation with its exact strong tag. */
export function cachedRead(cache, path, signal, options = {}) {
  return revalidate(cache, path, signal, options, {
    allow: cacheable(path),
    get: () => cache.get(path),
    put: (reply, gen) => cache.put(path, reply.etag, reply.text, reply.bytes, gen),
  });
}

/** Revalidate an auxiliary JSON route such as `/v1/projects` whenever the server emits a strong ETag. */
export function cachedAuxRead(cache, path, signal, info, options = {}) {
  return revalidate(cache, path, signal, options, {
    allow: true,
    get: () => cache.getAux(path),
    put: (reply, gen) => cache.putAux(path, reply.etag, reply.text, reply.bytes, info, gen),
  });
}

/** A read that started before an auth wipe or session reset never returns or stores its result. */
function current(cache, generation) {
  if (cache.sessionGeneration !== generation) throw new DOMException("The browser session changed", "AbortError");
}

function parseRawObject(data) {
  if (typeof data !== "string") return null;
  try {
    const parsed = JSON.parse(data);
    return parsed && typeof parsed === "object" ? parsed : null;
  } catch {
    return null;
  }
}

function addTicketDelta(target, id, revision) {
  if (typeof id !== "string" || !id || id.length > 512) return;
  const rev = typeof revision === "number" || typeof revision === "string" ? revision : null;
  target.set(id, rev);
}

function collectTicketEntry(deltas, item) {
  if (typeof item === "string") addTicketDelta(deltas, item, null);
  else if (item && typeof item === "object") addTicketDelta(deltas, item.id ?? item.ticket_id, item.revision);
}

function collectSourceDeltas(deltas, source) {
  if (Array.isArray(source.tickets)) source.tickets.forEach(item => collectTicketEntry(deltas, item));
  if (Array.isArray(source.ticket_ids)) source.ticket_ids.forEach(id => addTicketDelta(deltas, id, null));
  if (typeof source.ticket_id === "string") addTicketDelta(deltas, source.ticket_id, source.revision);
  const isTicket = source.entity_kind === "task" || source.entity_kind === "ticket";
  if (isTicket && typeof source.entity_id === "string") {
    addTicketDelta(deltas, source.entity_id, source.revision ?? source.entity_revision);
  }
}

/** Extract optional row-level ticket IDs/revisions from a validated SSE change frame. */
export function extractTicketDeltas(change, rawData = null) {
  const deltas = new Map();
  collectSourceDeltas(deltas, change);
  const raw = parseRawObject(rawData);
  if (raw) collectSourceDeltas(deltas, raw);
  return deltas;
}

function mergeNested(targetMap, sourceMap, makeEmpty, addEntry) {
  if (!sourceMap) return;
  for (const [project, entries] of sourceMap) {
    const known = targetMap.get(project) ?? makeEmpty();
    for (const item of entries) addEntry(known, item);
    targetMap.set(project, known);
  }
}

/** True when a decoded SSE change modifies project statuses, tags, epics, triages or project list. */
export function facetChanged(change, deltas = null) {
  const raw = [change.projection, ...(change.projections ?? [])];
  if (raw.includes("taxonomy") || raw.includes("projects")) return true;
  return !(deltas?.size) && (raw.includes("epics") || raw.includes("triages"));
}

/** Invalidate cached facets for every project affected by a batch; returns true if anything cleared. */
export function invalidateBatchFacets(main, batch) {
  if (batch.all) { main.invalidateFacets?.(null); return true; }
  if (!batch.facets?.size) return false;
  for (const selector of batch.facets) main.invalidateFacets?.(selector);
  return true;
}

/** Preserve populated facets when a continuation or facets=none page omits them. */
export function mergeFacets(base, addition) {
  if (!base || !addition) return addition ?? base;
  return Object.fromEntries(facetKeys.map(key => [key, addition[key]?.length ? addition[key] : (base[key] ?? [])]));
}

/** Preserve and cache populated facets on a tickets page. */
export function cachePageFacets(cache, key, page) {
  if (page?.kind !== "tickets") return page;
  const merged = mergeFacets(cache.get(key), page.data.tickets_page.facets);
  if (facetKeys.some(name => merged[name]?.length)) cache.set(key, merged);
  return {...page, data: {...page.data, tickets_page: {...page.data.tickets_page, facets: merged}}};
}

/** Delete cached facet entries matching a raw project ID or canonical `p1_` selector (or all if null). */
export function deleteFacetEntries(cache, projectId = null) {
  if (projectId === null) return cache.clear();
  cache.delete(projectId);
  cache.delete("__all__");
  for (const key of [...cache.keys()]) {
    if (key !== "__all__" && projectSelector(key) === projectId) cache.delete(key);
  }
}

/** Merge two coalesced SSE invalidation batches without dropping scope completeness guarantees. */
export function mergeBatch(target, source) {
  target.all ||= source.all;
  mergeNested(target.changes, source.changes, () => new Set(), (set, value) => set.add(value));
  if (source.facets?.size) { target.facets ??= new Set(); for (const s of source.facets) target.facets.add(s); }
  if (source.tickets) {
    target.tickets ??= new Map();
    mergeNested(target.tickets, source.tickets, () => new Map(), (map, [id, rev]) => map.set(id, rev));
  }
  if (!source.ticketScopeComplete) return;
  target.ticketScopeComplete ??= new Map();
  for (const [project, complete] of source.ticketScopeComplete) {
    const prev = target.ticketScopeComplete.get(project);
    target.ticketScopeComplete.set(project, prev === undefined ? complete : prev && complete);
  }
}

function ticketPathTarget(path) {
  if (typeof path !== "string") return null;
  const url = new URL(path, "https://checklist.invalid");
  const detail = url.pathname.match(/^\/v1\/projects\/([^/]+)\/tickets\/([^/]+)(?:\/([a-z]+))?$/);
  if (detail) {
    if (detail[3] === "relations") return null;
    try { return {project: detail[1], ticketId: decodeURIComponent(detail[2])}; } catch { return null; }
  }
  const history = url.pathname.match(/^\/v1\/projects\/([^/]+)\/history$/);
  const taskId = history ? url.searchParams.get("task_id") : null;
  return history && taskId ? {project: history[1], ticketId: taskId} : null;
}

function matchesProjectChange(batch, info, target, project, classes) {
  if (info.project !== null && info.project !== project) return false;
  if (!info.classes.some(value => classes.has(value))) return false;
  if (!target || target.project !== project || batch.ticketScopeComplete?.get(project) !== true) return true;
  if (info.classes.some(value => value !== "tickets" && value !== "history" && classes.has(value))) return true;
  return batch.tickets?.get(project)?.has(target.ticketId) === true;
}

/** True when a route description ({project, classes}) — and optional path — is covered by the batch. */
export function affects(batch, info, path = null) {
  if (!info) return batch.all;
  if (batch.all) return true;
  const target = path ? ticketPathTarget(path) : null;
  for (const [project, classes] of batch.changes) {
    if (matchesProjectChange(batch, info, target, project, classes)) return true;
  }
  return false;
}

function collectDeltaProjects(batch, info, affected) {
  for (const [project, classes] of batch.changes) {
    if (info.project !== null && info.project !== project) continue;
    if (!info.classes.some(value => classes.has(value))) continue;
    if (batch.ticketScopeComplete?.get(project) !== true) return false;
    if (batch.facets?.has(project)) return false;
    if ([...classes].some(value => !deltaOnlyClasses.has(value))) return false;
    const deltas = batch.tickets.get(project);
    if (!deltas?.size) return false;
    affected.set(project, deltas);
  }
  return true;
}

/** Build a row-level delta payload when every affected list project has complete ticket IDs. */
export function rowDeltaPayload(batch, listed) {
  if (batch.all || !batch.tickets?.size) return null;
  const affected = new Map();
  for (const path of listed) {
    const info = describe(path);
    if (!info || !affects(batch, info, path)) continue;
    if (!collectDeltaProjects(batch, info, affected)) return null;
  }
  return affected.size > 0 ? affected : null;
}

function canApplyDelta(page, {filters}, loadingMore) {
  return page?.kind === "tickets" && !loadingMore && !filters.text && (!filters.assignee || filters.assignee === "all");
}

function hasExpandedTriage(triageLoads, state, projectId) {
  return Boolean(triageLoads) && [...triageLoads.entries()].some(
    ([key, entry]) => entry.triage.project_id === projectId && state.expanded.has(`triage:${key}`),
  );
}

function resolveProjectDelta(selector, tickets, state, triageLoads) {
  const project = state.projects.find(p => (p.selector ?? projectSelector(p.id)) === selector || p.id === selector);
  if (!project) return null;
  if (state.surface === "project" && state.project !== project.id) return {skip: true};
  const ids = [...tickets.keys()];
  if (!ids.length || ids.length > 50 || hasExpandedTriage(triageLoads, state, project.id)) return null;
  return {projectId: project.id, ids};
}

/** Resolve a row-delta map into per-project `{projectId, ids}` batches, or null to fall back. */
export function resolveDeltaUpdates(deltas, page, state, {loadingMore = false, triageLoads = null} = {}) {
  if (!deltas?.size || !canApplyDelta(page, state, loadingMore)) return null;
  const updates = [];
  for (const [selector, tickets] of deltas) {
    const item = resolveProjectDelta(selector, tickets, state, triageLoads);
    if (!item) return null;
    if (!item.skip) updates.push(item);
  }
  return updates;
}

/** Fetch project facets from separate cacheable taxonomy/epics/triages reads. */
export async function fetchProjectFacets(reader, project, signal) {
  const scope = {project_id: project}, [tax, epics, triages] = await Promise.all([
    reader.json(paths.taxonomy(project), "decodeTaxonomy", scope, signal),
    reader.json(paths.epics(project, null), "decodeEpics", scope, signal),
    reader.json(paths.triages(project, null), "decodeTriages", scope, signal),
  ]);
  return {
    statuses: tax.data.item.statuses ?? [], tags: tax.data.item.tags ?? [],
    epics: (epics.data.rows ?? []).map(row => ({id: row.id, project_id: row.project_id, name: row.title})),
    triages: (triages.data.rows ?? []).map(row => ({id: row.id, project_id: row.project_id, name: row.name}))};
}
