import {changeClasses} from "./events.js";
import {projectSelector} from "./routes.js";

const maxTicketIds = 50;
const maxProjects = 2048 + 1; // Includes the installation integration sentinel.

export function emptyBatch(generation) {
  return {cursor: null, generation, all: false, changes: new Map(), facets: new Set(), tickets: new Map(), ticketScopeComplete: new Map()};
}

/** One applied and one pending SSE frontier with coalesced invalidations. */
export class LiveFrontier {
  applied = null;
  pending = null;
  generation = 0;

  /** Record a frame. `decode(data)` returns a decoded change or throws for unknown scope. */
  receive(frame, data, decode) {
    const batch = this.pending ?? emptyBatch(this.generation);
    batch.cursor = frame.cursor;
    if (frame.type === "change") mergeBatch(batch, this.#change(data, decode));
    this.pending = batch;
  }

  #change(data, decode) {
    const batch = emptyBatch(this.generation);
    try {
      const change = decode(data);
      const selector = projectSelector(change.project_id);
      const classes = change.project_id === "" && change.projection === "integration"
        ? new Set(["integrations"]) : changeClasses(change);
      batch.changes.set(selector, classes);
      const deltas = classes.has("tickets") || classes.has("history") ? extractTicketDeltas(change, data) : null;
      if (deltas?.size) batch.tickets.set(selector, deltas);
      if (deltas) batch.ticketScopeComplete.set(selector, deltas.size > 0);
      if (facetChanged(change, deltas)) batch.facets.add(selector);
    } catch {
      batch.all = true;
    }
    return batch;
  }

  take() {
    const batch = this.pending;
    this.pending = null;
    return batch;
  }

  /** Put an unfinished batch back under any newer frames without losing invalidations. */
  restore(batch) {
    if (batch.generation !== this.generation) return;
    if (!this.pending) {
      this.pending = batch;
      return;
    }
    this.pending.cursor ??= batch.cursor;
    mergeBatch(this.pending, batch);
  }

  complete(batch) {
    if (batch.generation === this.generation && batch.cursor !== null) this.applied = batch.cursor;
  }

  reset(cursor = null) {
    this.applied = cursor;
    this.pending = null;
    this.generation += 1;
  }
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

/** Merge two coalesced SSE invalidation batches without dropping scope completeness guarantees. */
export function mergeBatch(target, source) {
  if (target.all || source.all) return resync(target);
  mergeNested(target.changes, source.changes, () => new Set(), (set, value) => set.add(value));
  if (target.changes.size > maxProjects) return resync(target);
  if (source.facets?.size) { target.facets ??= new Set(); for (const s of source.facets) target.facets.add(s); }
  mergeHints(target, source);
}

function mergeHints(target, source) {
  if (source.tickets && !target.broad && !source.broad) {
    target.tickets ??= new Map();
    mergeNested(target.tickets, source.tickets, () => new Map(), (map, [id, rev]) => map.set(id, rev));
  }
  if (target.broad || source.broad || tooManyTickets(target.tickets)) {
    target.broad = true;
    target.tickets.clear();
    target.ticketScopeComplete.clear();
    return;
  }
  mergeCompleteness(target, source);
}

function mergeCompleteness(target, source) {
  if (!source.ticketScopeComplete) return;
  target.ticketScopeComplete ??= new Map();
  for (const [project, complete] of source.ticketScopeComplete) {
    const prev = target.ticketScopeComplete.get(project);
    target.ticketScopeComplete.set(project, prev === undefined ? complete : prev && complete);
  }
}

// Fall back to conditional reads of just the affected projects, even after a failed batch is restored.
function tooManyTickets(tickets) {
  let size = 0;
  for (const items of tickets.values()) {
    size += items.size;
    if (size > maxTicketIds) return true;
  }
  return false;
}

function resync(target) {
  if (!target.all) Object.assign(target, emptyBatch(target.generation), {all: true, cursor: target.cursor});
}
