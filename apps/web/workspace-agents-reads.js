/* The reads of the Agents page: their paths, and a list that is read page by page. `view=work` asks for the work beside each session. A server that does not
 * know it gets the plain reads. The page then shows what those say. */
import {Lane, interrupted, settledFailure} from "./loader.js";
import {AccessRequired, CapabilityRefused, ReadRefused} from "./read.js";
import {paths, projectSelector, query, scopedKey} from "./routes.js";

const limit = "50";
/** Of a list that changes all the time so many further pages are read before it counts as read. */
const spareReads = 4;
const firstPage = {rows: [], next: null, pages: 0};
/** Counts the reads of all lists, so that two lists can tell which of them knows better. */
let readCount = 0;
export const latestRead = () => readCount;
/** The number of the read that each row came with. A further page is newer than the rows above it. */
const reads = new WeakMap();
export const readOf = row => reads.get(row) ?? 0;

export const computerKey = computer => `machine:${scopedKey(computer.project_id, computer.id)}`;
export const sessionKey = agent => `session:${scopedKey(agent.project_id, agent.id)}`;

const isRefused = error => error instanceof CapabilityRefused || settledFailure(error);

/** The reader may not see this, or not any more. What was read before must go at once. */
export const isDenied = error => error instanceof AccessRequired || isRefused(error);

/** The part of the page that this read belongs to is not there any more, or the reader may not see it. A retry cannot mend that. */
export const isGone = error => isRefused(error) || (error instanceof ReadRefused && error.status === 404);

/**
 * One answer of the server. One that was cut off says nothing, whatever it looks like: a scoped refusal that ends in the middle of its words reads like the end of the browser
 * session, and that would empty the whole app.
 */
export async function answered(signal, read) {
  try {
    const answer = await read();
    signal.throwIfAborted();
    return answer;
  } catch (error) {
    signal.throwIfAborted();
    throw error;
  }
}

/** What a press asked for. A newer read can take its place, and after a failure the live updates try again too. */
export async function pressed(app, read, done = () => {}) {
  try {
    const result = await read;
    if (result instanceof Error) app.onFailed?.(result);
    else done();
  } catch (error) { if (!interrupted(error)) throw error; }
}

/** What one list reads. `project` is null for all projects, and `allowed` are those that the reader may see. */
export const sources = {
  roster: ({project, isQuiet, hasWork}, allowed) => ({
    hasWork,
    build: (cursor, plain) => `/v1/agents/roster${query({project_id: project && projectSelector(project), include_quiet: isQuiet ? "true" : null, view: hasWork && !plain ? "work" : null, limit, cursor})}`,
    decoder: "decodeAgentsRoster", scope: project ? {project_id: project} : {allowed_projects: allowed},
  }),
  sessions: ({project, machine, isEnded, hasWork}) => ({
    hasWork,
    build: (cursor, plain) => `/v1/agents${query({project_id: projectSelector(project), machine_id: machine, include_ended: isEnded ? "true" : null, view: hasWork && !plain ? "work" : null, limit, cursor})}`,
    decoder: "decodeAgents", scope: {project_id: project, machine_id: machine},
  }),
  received: (project, session) => ({
    build: cursor => paths.received(project, session, cursor), decoder: "decodeAgentReceived", scope: {project_id: project, parent_id: session},
  }),
};

function withoutRepeats(rows) {
  const seen = new Set();
  return rows.filter(row => { const key = scopedKey(row.project_id, row.id); return !seen.has(key) && Boolean(seen.add(key)); });
}

/** A list with as many pages as the reader opened. `source` gives what to read, asked anew for each read, because the projects of the reader can change. */
export class PagedList {
  rows = [];
  next = null;
  error = null;
  isRead = false;
  isLoading = false;
  /** The number of the last read that was answered. */
  number = 0;
  #wanted = 1;
  #pages = 0;
  #lane = new Lane();
  #running = null;
  #turn = 0;
  /** Changes with each change of the scope. */
  #scope = 0;
  #plain = false;

  /**
   * `isOver` tells which failures no retry can mend. A refused list of all agents is read again, but not one session that is gone. `onDenied` runs after a refusal has emptied
   * the list and before anything can be drawn again. `keeps` names the rows that may be kept, also from an answer that comes late. `needs` gives the IDs of rows that
   * the reader has open: when they have moved further down, the list is read as far as that.
   */
  constructor(app, source, {isOver = isRefused, onDenied = () => {}, keeps = () => true, needs = () => []} = {}) {
    Object.assign(this, {app, source, isOver, onDenied, keeps, needs});
  }

  get path() { return this.source().build(null, this.#plain); }
  get isRunning() { return this.#running !== null; }

  /** Reads all opened pages again. What was read before stays on the screen until then. Throws only what a retry can mend, and then the old rows stay. */
  read() { return this.#start(firstPage); }

  /** One further page. A read that runs already reads it too, so that no press ends it. */
  more() {
    if (!this.next) return this.#running ?? Promise.resolve();
    this.#wanted = this.#pages + 1;
    // A failed refresh can replace the host's cursor while the old rows and button stay visible.
    if (this.#running) return this.#running;
    if (this.error) return this.read();
    return this.#start({rows: this.rows, next: this.next, pages: this.#pages});
  }

  /**
   * A cursor belongs to one scope. When that changes, the old one is gone at once, and only a new first page gives another. An answer that is still under way belongs to the
   * old scope with all it brings. It is given up, and the read that waits for it begins again.
   */
  renew() {
    this.next = null;
    this.#pages = 0;
    this.#scope += 1;
    this.#lane.abort();
  }

  #start(from) {
    const running = this.#run(from, this.#turn += 1).finally(() => { if (this.#running === running) this.#running = null; });
    this.#running = running;
    return running;
  }

  async #run(from, turn) {
    this.isLoading = true;
    try {
      const {rows, next, pages, number, plain} = await this.#complete(from, turn);
      for (const row of rows) if (!reads.has(row)) reads.set(row, number);
      Object.assign(this, {rows: rows.filter(row => this.keeps(row)), next, number, error: null, isRead: true, isLoading: false});
      this.#pages = pages;
      this.#plain = plain;
      this.#wanted = Math.max(this.#wanted, pages);
    } catch (error) { this.#failed(error); }
  }

  /** Reads until an answer belongs to the scope of the moment. A read that another one took the place of ends instead. */
  async #complete(from, turn) {
    for (let start = from; ; start = firstPage) {
      const scope = this.#scope, number = readCount += 1;
      try { return {...await this.app.run(this.#lane, signal => this.#follow(start, signal)), number}; }
      catch (error) { if (error?.name !== "AbortError" || scope === this.#scope || turn !== this.#turn) throw error; }
    }
  }

  #failed(error) {
    const isOver = this.isOver(error);
    if (isOver) Object.assign(this, {rows: [], next: null, isRead: false});
    // After an interruption a newer read goes on, or the page is closed.
    if (!interrupted(error)) Object.assign(this, {error, isLoading: false});
    if (isDenied(error)) this.onDenied(error);
    if (!isOver) throw error;
  }

  // An older server can reject the work view. Never reuse a cursor across views.
  async #page(source, next, signal) {
    const build = cursor => source.build(cursor, source.plain);
    const read = () => this.app.reader.page(build, next, source.decoder, source.scope, signal);
    try { return await answered(signal, read); }
    catch (error) {
      if (!source.hasWork || source.plain || next || !(error instanceof ReadRefused) || error.status !== 400) throw error;
      source.plain = true;
      return answered(signal, read);
    }
  }

  async #follow({rows, next, pages}, signal) {
    // Commit the view and cursor together only after every requested page succeeds.
    const source = {...this.source(), plain: this.#plain};
    const isComplete = () => pages >= this.#wanted && this.needs().every(id => rows.some(row => row.id === id));
    for (let asked = 0; asked < this.#wanted + spareReads; asked += 1) {
      const {data, reset} = await this.#page(source, next, signal);
      if (reset) [rows, pages] = [[], 0];
      rows = withoutRepeats([...rows, ...data.rows]);
      next = data.has_more ? data.next_cursor : null;
      pages += 1;
      if (!next || isComplete()) break;
    }
    return {rows, next, pages, plain: source.plain};
  }

  /** Forgets the rows of projects that the reader may no longer see. */
  keep(isKept) { this.rows = this.rows.filter(row => isKept(row.project_id)); }
  abort() { this.#lane.abort(); }
}
