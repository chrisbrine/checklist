import {affects, cachedAuxRead, extractTicketDeltas, facetChanged, invalidateBatchFacets, mergeBatch, rowDeltaPayload} from "./cache.js";
import {Backoff, changeClasses, minimumDelay, readEvents} from "./events.js";
import {Lane, failureText, interrupted} from "./loader.js";
import {AccessRequired, ReadRefused, TemporaryReadFailure, readAllProjects} from "./read.js";
import {describe, normalize, projectSelector} from "./routes.js";

export {Backoff, affects, changeClasses, extractTicketDeltas};

const projectsInfo = {project: null, classes: ["projects"], capability: "projects_read"};

function emptyBatch(generation) {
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
      const classes = changeClasses(change);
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
    mergeBatch(this.pending, batch);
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

function projectsChanged(batch) {
  return batch.all || [...batch.changes.values()].some(classes => classes.has("projects"));
}

/** Why the visible lists are not current. A detail settles its own 404, so here a list was refused, and it is read again. */
const waitText = (error, {main}) => (error instanceof ReadRefused && error.status === 404 ? "The server refused this list. Trying again…" : failureText(error, true, main.page ? "shown" : "empty"));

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
  #disconnected = false;
  #epoch = 0;
  #backoff = new Backoff();
  #rest = null;
  #restFrom = null;
  #restPause = new Backoff();

  constructor(app) {
    this.app = app;
    app.onFailed = error => this.#tryAgain(error);
    app.onOlder = () => this.#readRest();
  }

  /** A long background read ended early. Its next part comes after a pause, and the pauses grow while the same page stops it. */
  #readRest(pause = null) {
    const {main} = this.app, from = main.page?.olderFrom ?? null;
    if (from !== this.#restFrom) this.#restPause.reset();
    this.#restFrom = from;
    this.#rest ??= setTimeout(() => {
      this.#rest = null;
      if (!this.app.session.active || document.hidden) return;
      if (this.#running || this.#retry !== null || main.lane.busy || main.moreLane.busy) return void this.#readRest(minimumDelay);
      main.goOn().catch(error => { if (!interrupted(error)) this.#tryAgain(error); });
    }, pause ?? this.#restPause.next());
  }

  /** The page that the owner opened could not be read. It is read again after a pause, as on the first load, until it or the next page is current. */
  #tryAgain(error) {
    if (!this.app.session.active) return;
    this.app.status(waitText(error, this.app), true);
    this.frontier.restore({...emptyBatch(this.frontier.generation), cursor: this.frontier.applied, all: true});
    this.#retry ??= setTimeout(() => {
      this.#retry = null;
      void this.#reconcile();
    }, this.#backoff.next());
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
    clearTimeout(this.#rest);
    this.#rest = null;
    this.#retry = null;
    this.#pause = null;
    this.#disconnected = false;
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
    this.app.main.invalidateFacets?.(null);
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
          this.app.status(waitText(error, this.app), true);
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
        this.app.status(waitText(error, this.app), true);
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
    await allCurrent([this.app.main.load(mode)]);
    if (this.app.detail.view) await allCurrent([this.app.detail.load("passive")]);
  }

  async #refreshProjects() {
    const decode = this.app.core.decodeProjects;
    const {projects} = await this.app.run(this.rail, signal => readAllProjects(
      async () => JSON.parse(decode((await cachedAuxRead(this.app.cache, "/v1/projects", signal, projectsInfo)).text)),
      signal, decode));
    return this.app.applyProjects(projects);
  }

  async #refreshMain(batch, listed, detailed) {
    const deltas = typeof this.app.main.applyDeltas === "function" ? rowDeltaPayload(batch, listed) : null;
    if (deltas) {
      const handled = await this.app.main.applyDeltas(deltas);
      if (handled === true) {
        const keep = new Set(detailed.map(normalize));
        if (projectsChanged(batch)) keep.add("/v1/projects");
        this.app.cache.invalidate((info, path) => affects(batch, info, path), keep);
        return true;
      }
    }
    return this.app.main.load("passive");
  }

  /** Re-read every visible surface the batch affects; forget hidden cached views it affects. */
  async #refreshVisible(batch) {
    const facets = invalidateBatchFacets(this.app.main, batch);
    const listed = this.app.main.paths(), detailed = this.app.detail.paths(), counted = this.app.reviewPaths?.() ?? [];
    const keep = new Set([...listed, ...detailed, ...counted].map(normalize));
    if (projectsChanged(batch)) keep.add("/v1/projects");
    this.app.cache.invalidate((info, path) => affects(batch, info, path), keep);
    const hit = pathsList => pathsList.some(path => affects(batch, describe(path), path));
    const mainHit = hit(listed), detailHit = hit(detailed), work = [];
    if (projectsChanged(batch)) work.push(this.#refreshProjects());
    if (hit(counted)) work.push(this.app.loadReviews());
    if (mainHit) work.push(this.#refreshMain(batch, listed, detailed));
    if (facets && mainHit && detailHit) { await allCurrent(work); return allCurrent([this.app.detail.load("passive")]); }
    if (detailHit) work.push(this.app.detail.load("passive"));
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
      if (this.#disconnected) {
        this.#disconnected = false;
        this.app.status("Connected", false);
      }
      this.app.markStale(false);
    } catch (error) {
      if (error instanceof AccessRequired || epoch !== this.#epoch) return;
      this.frontier.restore(batch);
      if (error?.name !== "AbortError") this.app.status(waitText(error, this.app), true);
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
        this.#disconnected = true;
        if (error instanceof TemporaryReadFailure) this.app.status("Live updates are temporarily unavailable. Retrying…", true);
      }
      if (signal.aborted) return;
      this.#disconnected = true;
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
    if (!this.app.session.active) return;
    // A running read may have left out what a hidden tab does not read.
    if (this.#running) return this.frontier.restore({...emptyBatch(this.frontier.generation), cursor: this.frontier.applied, all: true});
    void this.#refreshVisible({all: true, changes: new Map()}).catch(error => {
      if (error instanceof TemporaryReadFailure || error instanceof ReadRefused) this.#tryAgain(error);
      else if (!interrupted(error)) this.app.status(failureText(error, true), true);
    });
  }
}
