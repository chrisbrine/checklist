import {cachedRead} from "./cache.js";
import {AccessRequired, CapabilityRefused, CursorReset, ReadRefused, TemporaryReadFailure, readResponse} from "./read.js";
import {describe} from "./routes.js";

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
