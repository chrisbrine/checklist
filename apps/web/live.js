import {affects, cachedAuxRead, cachedRead, invalidateBatchFacets, rowDeltaPayload} from "./cache.js";
import {Backoff, changeClasses, minimumDelay} from "./events.js";
import {integrationsPath, normalizeIntegrationsPayload, setIntegrationsAvailability} from "./integrations-model.js";
import {Lane, failureText, interrupted, settledFailure} from "./loader.js";
import {AccessRequired, CapabilityRefused, ReadRefused, TemporaryReadFailure, readAllProjects} from "./read.js";
import {describe, normalize} from "./routes.js";
import {applyTicketProjects} from "./ticket-window.js";
import {LiveConnection, batchDelay, pause, startupWaiter} from "./live-refresh.js";
import {LiveFrontier, emptyBatch, extractTicketDeltas} from "./live-frontier.js";

export {LiveFrontier, Backoff, affects, changeClasses, extractTicketDeltas};

function integrationFlag(text, projects) {
  const raw = JSON.parse(text);
  const {links} = normalizeIntegrationsPayload(raw, projects.map(p => p.id));
  if (!Array.isArray(raw.links) || raw.links.length > 1 || links.length !== raw.links.length
      || links.some(link => typeof link.id !== "string" || !link.id) || (!links.length && raw.has_more)) {
    throw new Error("Invalid integration availability");
  }
  return links.length > 0;
}

/** Keep the batch pending until a scoped reply confirms whether the rail entry is visible. */
export async function refreshIntegrationsFlag(app, signal) {
  if (app.state.integrationsSupported === false) return true;
  const path = integrationsPath(null, 1);
  let reply;
  try {
    reply = await cachedRead(app.cache, path, signal);
  } catch (error) {
    if (!(error instanceof ReadRefused && error.status === 404)) throw error;
    setIntegrationsAvailability(app, false, false);
    return true;
  }
  signal.throwIfAborted();
  let hasLinks;
  try {
    hasLinks = integrationFlag(reply.text, app.state.projects);
  } catch (error) {
    // A malformed 200 with an ETag must not be reused on each retry.
    app.cache.invalidate((_, url) => url === path);
    throw error;
  }
  setIntegrationsAvailability(app, true, hasLinks);
  return true;
}

const projectsInfo = {project: null, classes: ["projects"], capability: "projects_read"};

const projectsChanged = batch => batch.all || [...batch.changes.values()].some(classes => classes.has("projects"));

// Only project links change rail availability. Installation checks update the status page alone.
function refreshFlagFor(batch, state) {
  if (state.surface === "integrations") return false;
  if (batch.all && batch.cursor !== null && typeof state.hasIntegrations === "boolean") return true;
  return [...batch.changes.values()].some(classes => classes.has("integration"));
}

/** Why the visible lists are not current. A detail settles its own 404, so here a list was refused, and it is read again. */
const waitText = (error, {main}) => (error instanceof ReadRefused && error.status === 404 ? "The server refused this list. Trying again…" : failureText(error, true, main.page ? "shown" : "empty"));
const maxNonTransientRetries = 3;
const isTransient = error => error instanceof TemporaryReadFailure || error instanceof TypeError;
const isTerminal = error => error instanceof CapabilityRefused || settledFailure(error)
  || (error instanceof ReadRefused && (error.status === 400 || error.status === 422));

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
  frontier = new LiveFrontier(); boot = new Lane(); rail = new Lane(); integrationsLane = new Lane();
  #connection = null; #flush = null; #retry = null; #pause = null; #running = false; disconnected = false;
  #epoch = 0; #backoff = new Backoff(); #rest = null; #restFrom = null; #restPause = new Backoff();
  #halted = false; #nonTransientFailures = 0;

  constructor(app) {
    this.app = app;
    app.onFailed = error => this.#tryAgain(error);
    app.onOlder = () => this.#readRest();
    app.onAccessLost = message => { this.revoke(message); };
    app.onViewChanged = () => this.resumeView();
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
    if (!this.app.session.active || interrupted(error)) return;
    if (isTerminal(error)) { this.app.status(failureText(error, true, this.app.main.page ? "shown" : "empty"), true); return; }
    this.#halted = false;
    this.app.status(waitText(error, this.app), true);
    this.frontier.restore({...emptyBatch(this.frontier.generation), all: true});
    this.#retry ??= setTimeout(() => { this.#retry = null; void this.#reconcile(); }, this.#backoff.next());
  }

  /** Explicit auth refusal or pagehide: cancel every read, stop reconnecting and clear the page. */
  revoke(message) {
    this.boot.abort(); this.rail.abort(); this.integrationsLane.abort();
    this.stop();
    this.app.wipe(message);
  }

  /** Stop the event stream and any pending retry; forget both frontiers. */
  stop() {
    this.#connection?.stop(); this.#connection = null;
    clearTimeout(this.#flush); clearTimeout(this.#retry); clearTimeout(this.#rest);
    this.#pause?.abort();
    this.#flush = this.#retry = this.#rest = this.#pause = null;
    this.disconnected = this.#halted = false; this.#nonTransientFailures = 0;
    this.#epoch += 1; this.#backoff.reset(); this.frontier.reset(null);
  }

  /** Establish the browser session and render the workspace. `preserve` keeps navigation. */
  async bootstrap(preserve) {
    this.rail.abort();
    this.integrationsLane.abort();
    this.app.abort();
    this.stop();
    this.#pause = new AbortController();
    this.app.cache.clear();
    this.app.reader?.clear();
    this.app.main.invalidateFacets?.(null);
    if (!preserve) this.app.detail.clear();
    this.app.status("Loading Checklist…");
    const epoch = this.#epoch;
    const backoff = new Backoff();
    const wait = startupWaiter(this.#pause.signal);
    while (true) {
      try {
        await wait();
        if (epoch !== this.#epoch) return;
        const {core} = this.app;
        const snapshot = await this.boot.run(signal => this.app.session.bootstrap(signal, core.decodeBootstrap, core.decodeProjects));
        if (epoch !== this.#epoch) return;
        this.app.adopt(snapshot.projects, preserve, snapshot.has_integrations ?? null);
        await this.#settle(snapshot.events_covered ? snapshot.event_cursor : null, preserve ? "passive" : "initial");
        return;
      } catch (error) {
        if (interrupted(error) || epoch !== this.#epoch) return;
        if (error instanceof TemporaryReadFailure) {
          this.app.status(waitText(error, this.app), true);
          await pause(backoff.next(), this.#pause.signal);
          continue;
        }
        this.app.status("Checklist could not start this session. Try Refresh.");
        return;
      }
    }
  }

  /** Read the visible surfaces until all are current, retrying with backoff; only then install `cursor`. */
  async #settle(cursor, mode) {
    const epoch = this.#epoch, backoff = new Backoff(), wait = startupWaiter(this.#pause.signal);
    let nonTransient = 0;
    while (true) {
      try {
        await wait();
        if (epoch !== this.#epoch) return;
        await this.#visibleCurrent(mode);
        break;
      } catch (error) {
        if (interrupted(error) || epoch !== this.#epoch) return;
        if (isTerminal(error) || (!isTransient(error) && ++nonTransient > maxNonTransientRetries)) {
          this.app.status(failureText(error, true, this.app.main.page ? "shown" : "empty"), true);
          return;
        }
        this.app.status(waitText(error, this.app), true);
        await pause(backoff.next(), this.#pause.signal);
        if (epoch !== this.#epoch) return;
        mode = "passive";
      }
    }
    if (epoch !== this.#epoch) return;
    this.frontier.reset(cursor);
    this.#connection = new LiveConnection(this);
    this.#connection.resume();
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
    return applyTicketProjects(this.app, projects);
  }

  async #refreshMain(batch, listed, detailed) {
    const deltas = typeof this.app.main.applyDeltas === "function" ? rowDeltaPayload(batch, listed) : null;
    if (deltas?.size === 1) {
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

  #detailTouched(batch, detailed, hit) {
    return hit(detailed) || Boolean(this.app.detail.touches?.(batch));
  }

  #invalidateHidden(batch, visible, updateFlag) {
    const keep = new Set(visible.map(normalize));
    if (projectsChanged(batch)) keep.add("/v1/projects");
    if (updateFlag) keep.add(normalize(integrationsPath(null, 1)));
    this.app.cache.invalidate((info, path) => affects(batch, info, path), keep);
  }

  /** Re-read every visible surface the batch affects; forget hidden cached views it affects. */
  async #refreshVisible(batch) {
    const facets = invalidateBatchFacets(this.app.main, batch);
    const listed = this.app.main.paths(), detailed = this.app.detail.paths(), counted = this.app.reviewPaths?.() ?? [];
    const updateFlag = refreshFlagFor(batch, this.app.state);
    this.#invalidateHidden(batch, [...listed, ...detailed, ...counted], updateFlag);
    const hit = pathsList => pathsList.some(path => affects(batch, describe(path), path));
    const mainHit = hit(listed) || (this.app.main.page?.kind === "rounds" && this.app.rounds.touches(batch));
    const detailHit = this.#detailTouched(batch, detailed, hit), work = [];
    if (projectsChanged(batch)) { this.app.reader?.clear(); work.push(this.#refreshProjects()); }
    if (updateFlag) work.push(this.app.run(this.integrationsLane, signal => refreshIntegrationsFlag(this.app, signal)));
    if (hit(counted)) work.push(this.app.loadReviews());
    if (mainHit) work.push(this.#refreshMain(batch, listed, detailed));
    if (facets && mainHit && detailHit) { await allCurrent(work); return allCurrent([this.app.detail.load("passive")]); }
    if (detailHit) work.push(this.app.detail.load("passive"));
    await allCurrent(work);
  }

  #schedule() {
    if (this.#flush !== null || this.#running || this.#retry !== null || this.#halted || !this.frontier.pending) return;
    this.#flush = setTimeout(() => { this.#flush = null; void this.#reconcile(); }, batchDelay);
  }

  #handleReconcileError(error, batch) {
    this.frontier.restore(batch);
    if (error?.name === "AbortError") return;
    if (isTerminal(error) || (!isTransient(error) && ++this.#nonTransientFailures > maxNonTransientRetries)) {
      this.#halted = true;
      this.app.status(failureText(error, true, this.app.main.page ? "shown" : "empty"), true);
      return;
    }
    this.app.status(waitText(error, this.app), true);
    this.#retry = setTimeout(() => { this.#retry = null; void this.#reconcile(); }, this.#backoff.next());
  }

  async #reconcile() {
    if (this.#running || this.#retry !== null || !this.frontier.pending || this.#connection?.suspended) return;
    const batch = this.frontier.take(), epoch = this.#epoch;
    this.#running = true;
    try {
      await this.#refreshVisible(batch);
      if (epoch !== this.#epoch) return;
      this.frontier.complete(batch); this.#backoff.reset();
      this.#halted = false; this.#nonTransientFailures = 0;
      if (this.disconnected) { this.disconnected = false; this.app.status("Connected", false); }
      this.app.markStale(false);
    } catch (error) {
      if (error instanceof AccessRequired || epoch !== this.#epoch) return;
      this.#handleReconcileError(error, batch);
    } finally {
      this.#running = false;
      this.#schedule();
    }
  }

  #decodeChange(data) {
    const scope = JSON.stringify({allowed_projects: this.app.state.projects.map(project => project.id)});
    return JSON.parse(this.app.core.decodeChange(data, scope));
  }

  receive(frame, data) {
    if (frame.type === "reset") {
      this.app.notify("Live updates restarted. Reloading the current view.");
      void this.bootstrap(true);
      return false;
    }
    let isProjects = false;
    this.frontier.receive(frame, data, text => {
      const decoded = this.#decodeChange(text);
      if (changeClasses(decoded).has("projects")) isProjects = true;
      return decoded;
    });
    if (this.#halted && isProjects) { this.#halted = false; this.#nonTransientFailures = 0; }
    this.#schedule();
    return true;
  }

  /** Clear terminal/non-transient halt state when the owner switches view, filter or detail. */
  resumeView() {
    clearTimeout(this.#retry); this.#retry = null;
    this.#halted = false; this.#nonTransientFailures = 0; this.#backoff.reset();
    this.#schedule();
  }

  /** Refresh the visible views once and resume replay at the last successfully applied change. */
  recheck() {
    if (!this.app.session.active || (this.#pause && !this.#connection) || this.#connection?.suspended) return;
    clearTimeout(this.#retry); this.#retry = null;
    clearTimeout(this.#flush); this.#flush = null;
    this.#halted = false; this.#nonTransientFailures = 0; this.#backoff.reset();
    this.#connection?.resume();
    this.frontier.restore({...emptyBatch(this.frontier.generation), all: true});
    void this.#reconcile();
  }
}
