/* The reads of the Agents page: their paths, and a list that is read page by page. `view=work` asks for the work beside each session. A server that does not
 * know it gets the plain reads. The page then shows what those say. */
import {Lane, interrupted, settledFailure} from "./loader.js";
import {ReadRefused} from "./read.js";
import {paths, projectSelector, query, scopedKey} from "./routes.js";

const limit = "50";
/** Of a list that changes all the time so many further pages are read before it counts as read. */
const spareReads = 4;

export const computerKey = computer => `machine:${scopedKey(computer.project_id, computer.id)}`;
export const sessionKey = agent => `session:${scopedKey(agent.project_id, agent.id)}`;

/** The part of the page that this read belongs to is not there any more, or the reader may not see it. A retry cannot mend that. */
export const isGone = error => settledFailure(error) || (error instanceof ReadRefused && error.status === 404);

/** What one list reads. `project` is null for all projects, and `allowed` are those that the reader may see. */
export const sources = {
  roster: ({project, isQuiet, hasWork}, allowed) => ({
    build: cursor => `/v1/agents/roster${query({project_id: project && projectSelector(project), include_quiet: isQuiet ? "true" : null, view: hasWork ? "work" : null, limit, cursor})}`,
    decoder: "decodeAgentsRoster", scope: project ? {project_id: project} : {allowed_projects: allowed},
  }),
  sessions: ({project, machine, isEnded, hasWork}) => ({
    build: cursor => `/v1/agents${query({project_id: projectSelector(project), machine_id: machine, include_ended: isEnded ? "true" : null, view: hasWork ? "work" : null, limit, cursor})}`,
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
  #wanted = 1;
  #pages = 0;
  #lane = new Lane();

  /** `isOver` tells which failures no retry can mend. A refused list of all agents is read again, but not one session that is gone. */
  constructor(app, source, isOver = settledFailure) { Object.assign(this, {app, source, isOver}); }

  get isBusy() { return this.#lane.busy; }
  get path() { return this.source().build(null); }

  /** Reads all opened pages again. What was read before stays on the screen until then. Throws only what a retry can mend, and then the old rows stay. */
  read() { return this.#run({rows: [], next: null, pages: 0}); }

  /** One further page. When another read comes in between, that one reads it too. */
  more() {
    this.#wanted = this.#pages + 1;
    return this.#run({rows: this.rows, next: this.next, pages: this.#pages});
  }

  async #run(start) {
    this.isLoading = true;
    try {
      const {rows, next, pages} = await this.app.run(this.#lane, signal => this.#follow(start, signal));
      Object.assign(this, {rows, next, error: null, isRead: true, isLoading: false});
      this.#pages = pages;
    } catch (error) {
      if (interrupted(error)) throw error; // A newer read goes on, or the session ended.
      Object.assign(this, {error, isLoading: false});
      if (!this.isOver(error)) throw error;
      Object.assign(this, {rows: [], next: null, isRead: false});
    }
  }

  async #follow({rows, next, pages}, signal) {
    const {build, decoder, scope} = this.source();
    for (let asked = 0; asked < this.#wanted + spareReads; asked += 1) {
      const {data, reset} = await this.app.reader.page(build, next, decoder, scope, signal);
      signal.throwIfAborted();
      if (reset) [rows, pages] = [[], 0];
      rows = withoutRepeats([...rows, ...data.rows]);
      next = data.has_more ? data.next_cursor : null;
      pages += 1;
      if (!next || pages >= this.#wanted) break;
    }
    return {rows, next, pages};
  }

  /** Forgets the rows of projects that the reader may no longer see. */
  keep(granted) { this.rows = this.rows.filter(row => granted.has(row.project_id)); }
  abort() { this.#lane.abort(); }
}
