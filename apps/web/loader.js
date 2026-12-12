import {cachedRead} from "./cache.js";
import {AccessRequired, CapabilityRefused, CursorReset, ReadRefused, TemporaryReadFailure, readResponse} from "./read.js";
import {describe, scopedKey} from "./routes.js";

export const deadlineMilliseconds = 15000;

const capabilityNames = {
  projects_read: "Project reading",
  tickets_read: "Ticket reading",
  epics_read: "Epic reading",
  ticket_detail_read: "Ticket detail reading",
  needs_you_read: "Needs You reading",
  agents_read: "Agent reading",
};

/** A capability this browser grant does not include for one project. */
export class Unavailable extends Error {
  constructor(capability, fresh) {
    super(`${capabilityNames[capability] ?? "This read"} is not granted for this project.`);
    this.capability = capability;
    this.fresh = fresh;
  }
}

function pathname(path) {
  return new URL(path, "https://checklist.invalid").pathname;
}

/** Decoded scoped reads over the ETag cache, with capability memory and cursor-reset restart. */
export class Reader {
  #missing = new Map();

  constructor(cache, core) {
    this.cache = cache;
    this.core = core;
  }

  clear() { this.#missing.clear(); }

  #check(info) {
    if (info?.project && this.#missing.get(info.project)?.has(info.capability)) {
      throw new Unavailable(info.capability, false);
    }
  }

  /** A scoped CAPABILITY_FORBIDDEN keeps the session; remember it per project and show "not granted". */
  #refused(info, error) {
    if (!(error instanceof CapabilityRefused) || !info) return error;
    if (info.project) {
      const known = this.#missing.get(info.project) ?? new Set();
      known.add(info.capability);
      this.#missing.set(info.project, known);
    }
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
    } catch (error) {
      throw this.#refused(info, error);
    }
  }

  /**
   * Read one page from `build(cursor)`. On CURSOR_RESET, forget that route's cursors and
   * validators and restart from the first page once. Returns {data, cursor, reset}.
   */
  async page(build, cursor, decoder, scope, signal) {
    try {
      return {...await this.json(build(cursor), decoder, scope, signal), cursor, reset: false};
    } catch (error) {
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
    try {
      return (await readResponse(path, signal, {type: "text/plain"})).text;
    } catch (error) {
      throw this.#refused(info, error);
    }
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
    try {
      return await operation(controller.signal);
    } finally {
      clearTimeout(timer);
      if (this.#controller === controller) this.#controller = null;
    }
  }

  abort() {
    this.#controller?.abort();
    this.#controller = null;
  }
}

/** A read that a newer navigation canceled, or an explicit refusal BrowserSession already handled. */
export function interrupted(error) {
  return error?.name === "AbortError" || error instanceof AccessRequired;
}

/** A scoped capability denial ("not granted") that leaves the view settled without retrying. */
export function settledFailure(error) {
  return error instanceof Unavailable;
}

/** Plain-language status for a failed read. */
export function failureText(error) {
  if (error instanceof Unavailable) return error.message;
  if (error instanceof TemporaryReadFailure) return "Checklist is temporarily unavailable. Showing earlier data; retrying.";
  if (error instanceof ReadRefused && error.status === 404) return "This item is no longer available.";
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
    if (seenTickets.has(key)) continue;
    seenTickets.add(key);
    units.push(unit);
  }
  return {...addition, tickets_page: {...addition.tickets_page, units}};
}

/** Merge two row-based pages without duplicating project-scoped rows. */
export function mergeRows(base, addition) {
  const rows = [];
  const seen = new Set();
  for (const row of [...base.rows, ...addition.rows]) {
    const key = scopedKey(row.project_id, row.id);
    if (seen.has(key)) continue;
    seen.add(key);
    rows.push(row);
  }
  return {...addition, rows};
}

export function mergePage(kind, base, addition) {
  return kind === "tickets" ? mergeTickets(base, addition) : mergeRows(base, addition);
}

export function nextCursor(kind, data) {
  const source = kind === "tickets" ? data.tickets_page : data;
  return source.has_more ? source.next_cursor : null;
}

export function pageCounts(kind, data) {
  if (kind === "tickets") {
    const loaded = data.tickets_page.units.filter(unit => unit.kind === "ticket").length;
    return {loaded, total: Number(data.tickets_page.counts.matched)};
  }
  return {loaded: data.rows.length, total: null};
}

/** Fetch all pages of a Triage member list (up to `maxPages`) and deduplicate rows. */
export async function fetchAllRows(reader, build, decoder, scope, signal, maxPages = 10) {
  let merged = null;
  let cursor = null;
  for (let page = 0; page < maxPages; page += 1) {
    const result = await reader.page(build, cursor, decoder, scope, signal);
    merged = merged ? mergeRows(merged, result.data) : result.data;
    cursor = nextCursor("rows", merged);
    if (!cursor) break;
  }
  return merged?.rows ?? [];
}

export function makePage(kind, data, pagesLoaded, loadedPaths) {
  return {kind, data, pagesLoaded, loadedPaths, next: nextCursor(kind, data)};
}

/** Read and accumulate `targetPages` pages for one surface, restarting once if a mid-stream cursor resets. */
export async function fetchPages(reader, current, targetPages, signal) {
  for (let attempt = 0; attempt < 2; attempt += 1) {
    let merged = null;
    let cursor = null;
    const loadedPaths = [];
    let restarted = false;
    while (loadedPaths.length < targetPages) {
      const path = current.build(cursor);
      const result = await reader.page(current.build, cursor, current.decoder, current.scope, signal);
      if (result.reset && loadedPaths.length > 0) { restarted = true; break; }
      loadedPaths.push(path);
      merged = merged ? mergePage(current.kind, merged, result.data) : result.data;
      cursor = nextCursor(current.kind, merged);
      if (!cursor) break;
    }
    if (!restarted) return makePage(current.kind, merged, loadedPaths.length, loadedPaths);
  }
  const first = await reader.page(current.build, null, current.decoder, current.scope, signal);
  return makePage(current.kind, first.data, 1, [current.build(null)]);
}
