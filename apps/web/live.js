import {readEvents} from "./events.js";
import {Lane, failureText, interrupted} from "./loader.js";
import {AccessRequired, TemporaryReadFailure, readAllProjects, readPage} from "./read.js";
import {describe, normalize, projectSelector} from "./routes.js";

const minimumDelay = 1000;
const maximumDelay = 10000;

const expansions = {
  tickets: ["tickets", "triages", "epics"],
  triages: ["triages", "tickets"],
  epics: ["epics", "tickets"],
  projects: ["projects", "policy"],
};

/** Projection classes a decoded change invalidates, including dependent Triage/Epic headers. */
export function changeClasses(change) {
  const classes = new Set();
  for (const projection of [change.projection, ...(change.projections ?? [])]) {
    for (const value of expansions[projection] ?? [projection]) classes.add(value);
  }
  return classes;
}

function emptyBatch(generation) {
  return {cursor: null, generation, all: false, changes: new Map()};
}

function merge(target, source) {
  target.all ||= source.all;
  for (const [project, classes] of source.changes) {
    const known = target.changes.get(project) ?? new Set();
    for (const value of classes) known.add(value);
    target.changes.set(project, known);
  }
}

/** True when a route description ({project, classes}) is covered by the batch. */
export function affects(batch, info) {
  if (!info) return batch.all;
  if (batch.all) return true;
  for (const [project, classes] of batch.changes) {
    if (info.project !== null && info.project !== project) continue;
    if (info.classes.some(value => classes.has(value))) return true;
  }
  return false;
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
    if (frame.type === "change") merge(batch, this.#change(data, decode));
    this.pending = batch;
  }

  #change(data, decode) {
    const batch = emptyBatch(this.generation);
    try {
      const change = decode(data);
      batch.changes.set(projectSelector(change.project_id), changeClasses(change));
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
    merge(this.pending, batch);
  }

  complete(batch) {
    if (batch.generation === this.generation) this.applied = batch.cursor;
  }

  reset(cursor = null) {
    this.applied = cursor;
    this.pending = null;
    this.generation += 1;
  }
}

/** Bounded exponential backoff between one and ten seconds. */
export class Backoff {
  delay = minimumDelay;

  next() {
    const current = this.delay;
    this.delay = Math.min(this.delay * 2, maximumDelay);
    return current;
  }

  reset() { this.delay = minimumDelay; }
}

function projectsChanged(batch) {
  return batch.all || [...batch.changes.values()].some(classes => classes.has("projects"));
}

/** Wait for every read; reject unless all finished with a current result. */
async function allCurrent(work) {
  const results = await Promise.allSettled(work);
  const failed = results.find(result => result.status === "rejected");
  if (failed) throw failed.reason;
  const error = results.find(result => result.value instanceof Error)?.value;
  if (error) throw error;
  if (results.some(result => result.value === false)) throw new TemporaryReadFailure();
}

/**
 * Session, bootstrap and live-update control over the page adapter `app` (app.js), which owns the DOM.
 * The applied SSE frontier moves only after every affected visible read is current.
 */
export class Workspace {
  frontier = new LiveFrontier();
  boot = new Lane();
  rail = new Lane();
  #stream = null;
  #retry = null;
  #pause = null;
  #running = false;
  #epoch = 0;
  #backoff = new Backoff();

  constructor(app) {
    this.app = app;
  }

  /** Explicit auth refusal or pagehide: cancel every read, stop reconnecting and clear the page. */
  revoke(message) {
    this.boot.abort();
    this.rail.abort();
    this.stop();
    this.app.wipe(message);
  }

  /** Stop the event stream and any pending retry; forget both frontiers. */
  stop() {
    this.#stream?.abort();
    this.#stream = null;
    clearTimeout(this.#retry);
    clearTimeout(this.#pause);
    this.#retry = null;
    this.#pause = null;
    this.#epoch += 1;
    this.#backoff.reset();
    this.frontier.reset(null);
  }

  /** Establish the browser session and render the workspace. `preserve` keeps navigation. */
  async bootstrap(preserve) {
    this.rail.abort();
    this.app.abort();
    this.stop();
    this.app.cache.clear();
    if (!preserve) this.app.detail.clear();
    this.app.status("Loading Checklist…");
    const epoch = this.#epoch;
    const backoff = new Backoff();
    while (true) {
      try {
        const {core} = this.app;
        const snapshot = await this.boot.run(signal => this.app.session.bootstrap(signal, core.decodeBootstrap, core.decodeProjects));
        if (epoch !== this.#epoch) return;
        this.app.adopt(snapshot.projects, preserve);
        await this.#settle(snapshot.events_covered ? snapshot.event_cursor : null, preserve ? "passive" : "initial");
        return;
      } catch (error) {
        if (interrupted(error) || epoch !== this.#epoch) return;
        if (error instanceof TemporaryReadFailure) {
          this.app.status(failureText(error), true);
          await new Promise(resolve => { this.#pause = setTimeout(resolve, backoff.next()); });
          if (epoch !== this.#epoch) return;
          continue;
        }
        this.app.status("Checklist could not start this session. Try Refresh.");
        return;
      }
    }
  }

  /** Read the visible surfaces until all are current, retrying with backoff; only then install `cursor`. */
  async #settle(cursor, mode) {
    const epoch = this.#epoch;
    const backoff = new Backoff();
    while (true) {
      try {
        await this.#visibleCurrent(mode);
        break;
      } catch (error) {
        if (error instanceof AccessRequired || epoch !== this.#epoch) return;
        this.app.status(failureText(error), true);
        await new Promise(resolve => { this.#pause = setTimeout(resolve, backoff.next()); });
        if (epoch !== this.#epoch) return;
        mode = "passive";
      }
    }
    if (epoch !== this.#epoch) return;
    this.frontier.reset(cursor);
    if (cursor !== null) this.#startLive();
  }

  async #visibleCurrent(mode) {
    const work = [this.app.main.load(mode)];
    if (this.app.detail.view) work.push(this.app.detail.load("passive"));
    await allCurrent(work);
  }

  async #refreshProjects() {
    const decode = this.app.core.decodeProjects;
    const {projects} = await this.app.run(this.rail, signal => readAllProjects(
      async () => JSON.parse(decode(await readPage("/v1/projects", signal))), signal, decode));
    return this.app.applyProjects(projects);
  }

  /** Re-read every visible surface the batch affects; forget hidden cached views it affects. */
  async #refreshVisible(batch) {
    const listed = this.app.main.paths();
    const detailed = this.app.detail.paths();
    this.app.cache.invalidate(info => affects(batch, info), new Set([...listed, ...detailed].map(normalize)));
    const work = [];
    if (projectsChanged(batch)) work.push(this.#refreshProjects());
    if (listed.some(path => affects(batch, describe(path)))) work.push(this.app.main.load("passive"));
    if (detailed.some(path => affects(batch, describe(path)))) work.push(this.app.detail.load("passive"));
    await allCurrent(work);
  }

  async #reconcile() {
    if (this.#running || this.#retry !== null || !this.frontier.pending) return;
    const batch = this.frontier.take();
    const epoch = this.#epoch;
    this.#running = true;
    try {
      await this.#refreshVisible(batch);
      this.frontier.complete(batch);
      this.#backoff.reset();
      this.app.markStale(false);
    } catch (error) {
      if (error instanceof AccessRequired || epoch !== this.#epoch) return;
      this.frontier.restore(batch);
      if (error?.name !== "AbortError") this.app.status(failureText(error), true);
      this.#retry = setTimeout(() => {
        this.#retry = null;
        void this.#reconcile();
      }, this.#backoff.next());
    } finally {
      this.#running = false;
    }
    void this.#reconcile();
  }

  #decodeChange(data) {
    const scope = JSON.stringify({allowed_projects: this.app.state.projects.map(project => project.id)});
    return JSON.parse(this.app.core.decodeChange(data, scope));
  }

  #receive(frame, data) {
    if (frame.type === "reset") {
      this.app.notify("Live updates restarted. Reloading the current view.");
      void this.bootstrap(true);
      return false;
    }
    this.frontier.receive(frame, data, text => this.#decodeChange(text));
    void this.#reconcile();
    return true;
  }

  async #follow(signal) {
    const backoff = new Backoff();
    while (!signal.aborted) {
      try {
        await this.app.session.protect(signal, () => readEvents(this.frontier.applied, signal, (frame, data) => {
          backoff.reset();
          return this.#receive(frame, data);
        }));
      } catch (error) {
        if (signal.aborted || error instanceof AccessRequired) return;
        if (error instanceof TemporaryReadFailure) this.app.status("Live updates are temporarily unavailable. Retrying…", true);
      }
      if (signal.aborted) return;
      await new Promise(resolve => setTimeout(resolve, backoff.next()));
    }
  }

  #startLive() {
    if (this.#stream) return;
    this.#stream = new AbortController();
    void this.#follow(this.#stream.signal);
  }

  /** Visibility return or a restored page: recheck visible data without moving the live frontier. */
  recheck() {
    if (!this.app.session.active || this.#running) return;
    void this.#refreshVisible({all: true, changes: new Map()}).catch(error => {
      if (!interrupted(error)) this.app.status(failureText(error), true);
    });
  }
}
