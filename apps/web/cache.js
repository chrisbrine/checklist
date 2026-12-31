import {hasSourceFilterFields} from "./integrations-filter.js";
import {readResponse} from "./read.js";
import {cacheable, describe, normalize, paths, projectSelector} from "./routes.js";

export const maxEntries = 64;
export const maxBytes = 24 * 1024 * 1024;
export const maxFacetProjects = 16;
const auxLimits = {maxEntries: 4, maxBytes: 4 * 1024 * 1024};
const placeLimits = {maxEntries: 8, maxBytes: 8 * 1024 * 1024};
const strongTag = /^"[\x21\x23-\x7e]*"$/;
const deltaOnlyClasses = new Set(["tickets", "triages", "epics", "history"]);
const facetKeys = ["statuses", "tags", "epics", "triages"];
const emptyStats = () => ({requests: 0, revalidated: 0, fullReads: 0, bytesReceived: 0, bytesSaved: 0, evictions: 0});
const utf16Bytes = (text, wireBytes) => Math.max(wireBytes, typeof text === "string" ? text.length * 2 : 0);

/** In-page memory of the last permitted representations, keyed by URL, session and decoder. */
export class ProjectionCache {
  #primary = {map: new Map(), bytes: 0, heapBytes: 0, maxEntries, maxBytes};
  #aux = {map: new Map(), bytes: 0, heapBytes: 0, ...auxLimits};
  #places = new Map();
  #stats = emptyStats();
  /** How often the server has answered a read. A page that fails without a further answer has lost the server and not one list. */
  answers = 0;

  constructor(decoderVersion, limits = {}) {
    this.decoderVersion = decoderVersion;
    this.sessionGeneration = 0;
    this.#primary.maxEntries = limits.maxEntries ?? maxEntries;
    this.#primary.maxBytes = limits.maxBytes ?? maxBytes;
  }

  get size() { return this.#primary.map.size; }
  get bytes() { return this.#primary.bytes; }
  get heapBytes() { return this.#primary.heapBytes; }

  get stats() {
    const s = this.#stats;
    return {...s, hitRate: s.requests > 0 ? s.revalidated / s.requests : 0, entries: this.#primary.map.size, bytes: this.#primary.bytes};
  }

  resetStats() { this.#stats = emptyStats(); }
  recordHit(bytes) { this.#stats.requests += 1; this.#stats.revalidated += 1; this.#stats.bytesSaved += bytes; }
  recordMiss(bytes) { this.#stats.requests += 1; this.#stats.fullReads += 1; this.#stats.bytesReceived += bytes; }
  key(path) { return `${normalize(path)}\n${this.sessionGeneration}\n${this.decoderVersion}`; }

  get(path) { return this.#touch(this.#primary, this.key(path)); }
  getAux(path) { return this.#touch(this.#aux, this.key(path)); }

  /** Per-window view state, never a validator or a substitute for reading the current list. */
  rememberTickets(project, view) {
    this.#places.delete(project);
    const path = view.page.loadedPaths[0];
    const bytes = 2 * JSON.stringify(view).length;
    if (!path || bytes > placeLimits.maxBytes) return;
    this.#places.set(project, {view, bytes, path, info: describe(path)});
    let total = 0;
    for (const entry of this.#places.values()) total += entry.bytes;
    for (const [key, entry] of this.#places) {
      if (this.#places.size <= placeLimits.maxEntries && total <= placeLimits.maxBytes) break;
      this.#places.delete(key);
      total -= entry.bytes;
    }
  }

  ticketFilters(project) { return this.#places.get(project)?.view.filters; }
  takeTickets(project) {
    const view = this.#places.get(project)?.view;
    this.#places.delete(project);
    return view;
  }
  forgetTickets() { this.#places.clear(); }

  /** Remember one permitted representation for the current session generation. */
  put(path, etag, text, bytes, generation = this.sessionGeneration) {
    if (generation !== this.sessionGeneration) return;
    const key = this.key(path);
    this.#remove(this.#primary, key);
    if (!cacheable(path)) return;
    this.#store(this.#primary, key, {path, etag, text, bytes, heapBytes: utf16Bytes(text, bytes), info: describe(path)});
  }

  /** Auxiliary strong-ETag entry for routes excluded from `routes.cacheable` (e.g. `/v1/projects`). */
  putAux(path, etag, text, bytes, info, generation = this.sessionGeneration) {
    if (generation !== this.sessionGeneration) return;
    const key = this.key(path);
    this.#remove(this.#aux, key);
    this.#store(this.#aux, key, {path, etag, text, bytes, heapBytes: utf16Bytes(text, bytes), info});
  }

  #touch(bucket, key) {
    const entry = bucket.map.get(key);
    if (!entry) return null;
    bucket.map.delete(key);
    bucket.map.set(key, entry);
    return entry;
  }

  #store(bucket, key, entry) {
    if (!strongTag.test(entry.etag ?? "") || entry.heapBytes > bucket.maxBytes) return;
    bucket.map.set(key, entry);
    bucket.bytes += entry.bytes;
    bucket.heapBytes += entry.heapBytes;
    for (const [evictKey] of bucket.map) {
      if (bucket.map.size <= bucket.maxEntries && bucket.heapBytes <= bucket.maxBytes) break;
      this.#remove(bucket, evictKey);
      this.#stats.evictions += 1;
    }
  }

  #remove(bucket, key) {
    const entry = bucket.map.get(key);
    if (!entry) return;
    bucket.bytes -= entry.bytes;
    bucket.heapBytes -= entry.heapBytes;
    bucket.map.delete(key);
  }

  /** Forget entries whose route matches `predicate(info, path)`, except the kept normalized paths. */
  invalidate(predicate, keep = new Set()) {
    for (const [project, {info, path}] of this.#places) {
      if (predicate(info, path)) this.#places.delete(project);
    }
    for (const bucket of [this.#primary, this.#aux]) {
      for (const [key, entry] of [...bucket.map]) {
        if (!keep.has(normalize(entry.path)) && predicate(entry.info, entry.path)) this.#remove(bucket, key);
      }
    }
  }

  /** Drop everything and start a new session generation. */
  clear() {
    this.forgetTickets();
    this.#primary.map.clear(); this.#primary.bytes = this.#primary.heapBytes = 0;
    this.#aux.map.clear(); this.#aux.bytes = this.#aux.heapBytes = 0;
    this.#stats = emptyStats();
    this.sessionGeneration += 1;
  }
}

async function revalidate(cache, path, signal, options, access) {
  const generation = cache.sessionGeneration;
  const entry = access.allow ? access.get() : null;
  const headers = entry ? {"If-None-Match": entry.etag} : {};
  let reply = await readResponse(path, signal, {...options, headers});
  cache.answers += 1;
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

function current(cache, generation) {
  if (cache.sessionGeneration !== generation) throw new DOMException("The browser session changed", "AbortError");
}

/** Invalidate cached facets for every project affected by a batch; returns true if anything cleared. */
export function invalidateBatchFacets(main, batch) {
  if (batch.all) { main.invalidateFacets?.(null); return true; }
  let cleared = false;
  for (const selector of batch.facets ?? []) { main.invalidateFacets?.(selector); cleared = true; }
  for (const [selector, classes] of batch.changes ?? []) {
    if (classes.has("integration") || classes.has("integrations")) { main.invalidateFacets?.(selector); cleared = true; }
  }
  return cleared;
}

/** Preserve populated facets when a continuation or facets=none page omits them. */
export function mergeFacets(base, addition) {
  if (!base || !addition) return addition ?? base;
  const merged = Object.fromEntries(facetKeys.map(key => [key, addition[key]?.length ? addition[key] : (base[key] ?? [])]));
  const sources = addition.sources?.length ? addition.sources
    : base.sources?.length ? base.sources
      : (Array.isArray(addition.sources) || Array.isArray(base.sources) ? [] : null);
  if (sources !== null) merged.sources = sources;
  return merged;
}

/** Insert one project's facets into an LRU-bounded Map (max 16 projects). */
export function setBoundedFacet(cache, key, facets) {
  cache.delete(key);
  cache.set(key, facets);
  while (cache.size > maxFacetProjects) cache.delete(cache.keys().next().value);
}

/** Preserve and cache populated facets on a tickets page. */
export function cachePageFacets(cache, key, page) {
  if (page?.kind !== "tickets") return page;
  const merged = mergeFacets(cache.get(key), page.data.tickets_page.facets);
  if (facetKeys.some(name => merged[name]?.length) || Array.isArray(merged.sources)) setBoundedFacet(cache, key, merged);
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
    if (batch.ticketScopeComplete?.get(project) !== true || batch.facets?.has(project)) return false;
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

const isOpaqueAssignee = value => Boolean(value && value !== "all");

/** A text or assignee predicate needs a server-side list refresh, even for a single changed ID. */
export const canFilterDelta = filters => !filters?.text &&
  ![filters?.assignee, filters?.actual_assignee, filters?.planned_assignee].some(isOpaqueAssignee);

function canApplyDelta(page, {filters}, loadingMore) {
  if (page?.kind !== "tickets" || loadingMore || !canFilterDelta(filters)) return false;
  if ((!filters.source_provider || filters.source_provider === "none") && !filters.external_state) return true;
  return (page.data?.tickets_page?.units ?? []).every(u => u.kind !== "ticket" || hasSourceFilterFields(u.ticket, filters));
}

/** Expand delta ticket IDs to include loaded rows waiting on them (`waits_ids` or `waits_more`); null when over 50. */
export function expandPrerequisiteDeltas(page, projectId, ids) {
  const next = new Set(ids);
  for (const unit of page?.data?.tickets_page?.units ?? []) {
    if (unit.kind !== "ticket" || unit.ticket.project_id !== projectId) continue;
    const {id, waits_ids: waitsIds, waits_more: waitsMore} = unit.ticket;
    if (waitsMore || (Array.isArray(waitsIds) && waitsIds.some(dep => next.has(dep)))) next.add(id);
  }
  return next.size <= 50 ? [...next] : null;
}

function hasExpandedTriage(triageLoads, state, projectId) {
  return Boolean(triageLoads) && [...triageLoads.entries()].some(
    ([key, entry]) => entry.triage.project_id === projectId && state.expanded.has(`triage:${key}`),
  );
}

function resolveProjectDelta(selector, tickets, state, page, triageLoads) {
  const project = state.projects.find(p => (p.selector ?? projectSelector(p.id)) === selector || p.id === selector);
  if (!project) return null;
  if (state.surface === "project" && state.project !== project.id) return {skip: true};
  const baseIds = [...tickets.keys()];
  if (!baseIds.length || baseIds.length > 50 || hasExpandedTriage(triageLoads, state, project.id)) return null;
  const ids = expandPrerequisiteDeltas(page, project.id, baseIds);
  return ids ? {projectId: project.id, ids} : null;
}

/** Resolve a row-delta map into per-project `{projectId, ids}` batches, or null to fall back. */
export function resolveDeltaUpdates(deltas, page, state, {loadingMore = false, triageLoads = null} = {}) {
  if (!deltas?.size || !canApplyDelta(page, state, loadingMore)) return null;
  const updates = [];
  for (const [selector, tickets] of deltas) {
    const item = resolveProjectDelta(selector, tickets, state, page, triageLoads);
    if (!item) return null;
    if (!item.skip) updates.push(item);
  }
  return updates;
}

/** Keep continuation `facets` aligned with the cursor-issuing page so DesktopProjection cursor bindings match. */
export function alignContinuationPath(build, prevPath) {
  if (!prevPath || prevPath.includes("facets=none")) return build;
  return cursor => (cursor ? build(cursor).replace(/([?&])facets=none(&|$)/, (_, a, b) => (b ? a : "")) : build(cursor));
}

/** Fetch project facets from separate cacheable taxonomy/epics/triages reads, preserving known `sources`. */
export async function fetchProjectFacets(reader, project, signal, existing = null) {
  const scope = {project_id: project}, [tax, epics, triages] = await Promise.all([
    reader.json(paths.taxonomy(project), "decodeTaxonomy", scope, signal),
    reader.json(paths.epics(project, null), "decodeEpics", scope, signal),
    reader.json(paths.triages(project, null), "decodeTriages", scope, signal),
  ]);
  return {
    statuses: tax.data.item.statuses ?? [], tags: tax.data.item.tags ?? [],
    epics: (epics.data.rows ?? []).map(row => ({id: row.id, project_id: row.project_id, name: row.title})),
    triages: (triages.data.rows ?? []).map(row => ({id: row.id, project_id: row.project_id, name: row.name})),
    ...(Array.isArray(existing?.sources) ? {sources: existing.sources} : {}),
  };
}
