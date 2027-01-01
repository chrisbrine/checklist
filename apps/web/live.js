import {affects, cachedAuxRead, cachedRead, invalidateBatchFacets, rowDeltaPayload} from "./cache.js";
import {Backoff, changeClasses, minimumDelay} from "./events.js";
import {host} from "./host.js";
import {integrationsPath, normalizeIntegrationsPayload, setIntegrationsAvailability} from "./integrations-model.js";
import {Lane, failureText, interrupted} from "./loader.js";
import {AccessRequired, ReadRefused, TemporaryReadFailure, deadlineMilliseconds, readAllProjects} from "./read.js";
import {describe, normalize} from "./routes.js";
import {applyTicketProjects} from "./ticket-window.js";
import {LiveConnection, batchDelay, pause, startupWaiter, streamAway} from "./live-refresh.js";
import {LiveFrontier, emptyBatch, extractTicketDeltas} from "./live-frontier.js";
import {Unread, failureOf, isTransient, isUnanswered} from "./live-unread.js";
import {encodeScope} from "./web-helpers.js";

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
/** What stands beside the view, in the rail. The view itself is current when one of them failed. */
const rail = {projects: "The list of projects", flag: "The Integrations entry"};
/** The tab of the reviews shows no number when it could not be read, and other parts can have a place of their own for their message. */
const tells = (app, part) => part === "reviews" || Boolean(app[part]?.tells);
/** A first list that takes longer than this comes later, and the page opens without it. */
const firstWait = deadlineMilliseconds / 2;

/**
 * Session, bootstrap and live-update control over the page adapter `app` (app.js), which owns the DOM.
 * The applied SSE frontier moves when every visible part that the change affects was read after it, or is owed a whole new read (live-unread.js).
 */
export class Workspace {
  frontier = new LiveFrontier(); boot = new Lane(); rail = new Lane(); integrationsLane = new Lane();
  #connection = null; #flush = null; #pause = null; #running = false; disconnected = false;
  #epoch = 0; #rest = null; #restFrom = null; #restPause = new Backoff();
  #unread = new Unread(() => void this.#reconcile()); #said = null;

  /** Runs with the session of the browser each time that this page began one. */
  onSession = () => {};

  /** A ready frame alone has no reads. Changes behind a busy reader still count. */
  get readsPending() {
    const {pending} = this.frontier;
    return this.#running || this.#unread.size > 0 || Boolean(pending?.all || pending?.changes.size);
  }

  constructor(app) {
    this.app = app;
    app.onFailed = (error, part = "main") => this.#tryAgain(error, part);
    app.onOlder = () => this.#readRest();
    app.onAccessLost = message => { this.revoke(message); };
    app.onViewChanged = isNewList => this.resumeView(isNewList);
  }

  /** A long background read ended early. Its next part comes after a pause, and the pauses grow while the same page stops it. */
  #readRest(pause = null) {
    const {main} = this.app, from = main.page?.olderFrom ?? null;
    if (from !== this.#restFrom) this.#restPause.reset();
    this.#restFrom = from;
    this.#rest ??= setTimeout(() => {
      this.#rest = null;
      if (!this.app.session.active || document.hidden) return;
      if (this.#unread.has("main")) return; // Its next read is a whole one and asks for the rest again.
      if (this.#running || main.lane.busy || main.moreLane.busy) return void this.#readRest(minimumDelay);
      main.goOn().catch(error => { if (!interrupted(error)) this.#tryAgain(error, "main"); });
    }, pause ?? this.#restPause.next());
  }

  /** What the owner opened could not be read. It is read again after a pause, as on the first load, until it or the next page is current. */
  #tryAgain(error, part) {
    if (!this.app.session.active || interrupted(error)) return;
    this.#unread.owe(part, error, {isFirst: !this.#unread.has(part)});
    this.#tell();
    this.#connection?.refreshOwner();
  }

  #say(text, isStale = true) { this.#said = text; this.app.status(text, isStale); }

  /** Explicit auth refusal or pagehide: cancel every read, stop reconnecting and clear the page. */
  revoke(message) {
    this.boot.abort(); this.rail.abort(); this.integrationsLane.abort();
    this.stop();
    this.app.wipe(message);
  }

  /** Stop the event stream and any pending retry; forget both frontiers. */
  stop() {
    this.#connection?.stop(); this.#connection = null;
    clearTimeout(this.#flush); clearTimeout(this.#rest);
    this.#pause?.abort(); this.#unread.clear();
    this.#flush = this.#rest = this.#pause = this.#said = null;
    this.disconnected = this.#running = false;
    this.#epoch += 1; this.frontier.reset(null);
  }

  /** Establish the browser session and render the workspace. `preserve` keeps navigation. */
  async bootstrap(preserve) {
    this.rail.abort(); this.integrationsLane.abort(); this.app.abort(); this.stop();
    this.#pause = new AbortController();
    this.app.cache.clear(); this.app.reader?.clear(); this.app.main.invalidateFacets?.(null);
    if (!preserve) this.app.detail.clear();
    this.#say("Loading Checklist…", false);
    const epoch = this.#epoch, backoff = new Backoff(), wait = startupWaiter(this.#pause.signal);
    while (true) {
      try {
        await wait();
        if (epoch !== this.#epoch) return;
        const {core} = this.app;
        const snapshot = await this.boot.run(signal => this.app.session.bootstrap(signal, core.decodeBootstrap, core.decodeProjects));
        if (epoch !== this.#epoch) return;
        this.onSession(this.app.session);
        this.app.adopt(snapshot.projects, preserve, snapshot.has_integrations ?? null);
        host().forgot?.(snapshot.event_cursor); // Nothing of a project that is not in this list is left, so the app may show the page.
        await this.#settle(snapshot.events_covered ? snapshot.event_cursor : null, preserve ? "passive" : "initial");
        return;
      } catch (error) {
        if (interrupted(error) || epoch !== this.#epoch) return;
        if (error instanceof TemporaryReadFailure) {
          this.#say(waitText(error, this.app));
          await pause(backoff.next(), this.#pause.signal);
          continue;
        }
        this.app.reader?.onMisfit?.();
        this.app.status("Checklist could not start this session. Try Refresh.");
        return;
      }
    }
  }

  /**
   * Read the visible lists, then follow the changes from `cursor` on, which is older than all of these reads. A list that could not be read holds back neither the others nor
   * their changes. Only when nothing at all can be read does the page wait, because the server or the network is away then. In a desktop app the stream asks no server, and
   * the app shows the page only when it follows changes, so there it says that by itself.
   */
  async #settle(cursor, mode) {
    const epoch = this.#epoch, backoff = new Backoff(), wait = startupWaiter(this.#pause.signal), before = this.app.cache.answers;
    for (let how = mode; ; how = "passive") {
      await wait();
      if (epoch !== this.#epoch) return;
      const {away, isOver} = await this.#enough(this.#round(() => this.#first(how, before), before, true), before);
      if (isOver || epoch !== this.#epoch) return;
      if (!away || host().kind === "desktop") break;
      this.#say(waitText(away, this.app));
      await pause(backoff.next(), this.#pause.signal);
      if (epoch !== this.#epoch) return;
    }
    this.frontier.reset(cursor);
    this.#connection = new LiveConnection(this);
    this.#connection.resume();
    this.#schedule();
  }

  async #first(mode, before) {
    const {main, detail} = this.app, failure = await failureOf(main.load(mode));
    return new Map([["main", failure], ...(detail.view ? [["detail", await this.#detailAfter(failure, before)]] : [])]);
  }

  /**
   * The end of the first round, or of half its time when one list takes too long. That list then comes later. A browser page waits on while the server has answered nothing else.
   */
  #enough(round, before) {
    const {cache} = this.app;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { if (cache.answers !== before || host().kind === "desktop") resolve({away: null}); }, firstWait);
      round.then(resolve, reject).finally(() => clearTimeout(timer));
    });
  }

  /**
   * One round of reads. `read` gives what failed, or null, for each part of the page that it read. A part that failed is owed, and all others are current. `away` is the
   * failure when nothing at all could be read since the server had given `before` answers. The start of a browser page waits for that end by itself and owes nothing then.
   */
  async #round(read, before = this.app.cache.answers, isStart = false) {
    const {cache} = this.app, epoch = this.#epoch;
    this.#running = true;
    try {
      const failures = await read().catch(error => new Map([["main", error]])), all = [...failures.values()]; // Whatever breaks, the change that this round is for is not lost.
      if (epoch !== this.#epoch || all.some(error => error instanceof AccessRequired)) return {away: null, isOver: true};
      const away = cache.answers === before && all.every(isUnanswered) ? all[0] ?? null : null;
      if (!isStart || !away || host().kind === "desktop") this.#keep(failures, Boolean(away));
      this.#confirmStartup(isStart, failures);
      return {away};
    } finally {
      if (epoch === this.#epoch) this.#finishRound(isStart);
    }
  }

  #finishRound(isStart) {
    this.#running = false;
    this.#schedule();
    // A slow initial list can finish after the first ready frame.
    if (isStart) this.#connection?.refreshOwner();
  }

  // Rail adoption and the early startup timeout can both precede the first render.
  #confirmStartup(isStart, failures) {
    if (isStart && failures.get("main") === null) this.app.owner?.updates?.workspaceReady();
  }

  /** What a round means for each part that it read. */
  #keep(failures, isDown) {
    for (const [part, error] of failures) {
      if (error === null) this.#unread.pay(part);
      else if (interrupted(error)) this.#unread.again(part);
      else this.#unread.owe(part, error, {isDown});
    }
    if ([...failures.values()].some(error => error && !interrupted(error) && !isTransient(error))) this.app.reader?.onMisfit?.();
    this.#tell(isDown);
  }

  /** Says what is not current. A part that `tells` it beside its own lists does not need this line, unless nothing at all could be read. */
  #tell(isAway = false) {
    const {name, error} = this.#unread.failure(part => isAway || !tells(this.app, part)) ?? {};
    if (error) return this.#say(rail[name] && !isAway ? `${rail[name]} could not be read again and can be old. Trying again…` : waitText(error, this.app));
    if (this.#said) this.app.unsay?.(this.#said);
    this.#said = null;
    const isOld = this.#unread.size > 0;
    if (this.disconnected && this.#connection?.reachable) {
      this.disconnected = false;
      if (isOld) this.app.unsay?.(streamAway); // The stream is back, but not every part is new.
      else this.app.status("Connected", false);
    }
    this.app.markStale?.(isOld);
  }

  /** Gives what failed for the parts that the new projects made the page read again. That is the page and not the list of projects. */
  async #refreshProjects(late) {
    const decode = this.app.core.decodeProjects;
    const {projects} = await this.app.run(this.rail, signal => readAllProjects(
      async () => JSON.parse(decode((await cachedAuxRead(this.app.cache, "/v1/projects", signal, projectsInfo)).text)),
      signal, decode));
    for (const [part, error] of await applyTicketProjects(this.app, projects)) if (error && !interrupted(error)) late.set(part, error);
    return true;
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

  #invalidateHidden(batch, visible, updateFlag) {
    const keep = new Set(visible.map(normalize));
    if (projectsChanged(batch)) keep.add("/v1/projects");
    if (updateFlag) keep.add(normalize(integrationsPath(null, 1)));
    this.app.cache.invalidate((info, path) => affects(batch, info, path), keep);
  }

  /** The parts of the page that the batch affects or that are owed a read. */
  #wanted(batch, listed, detailed, counted) {
    const {app} = this, {main, detail} = app, unread = this.#unread, touched = pathsList => pathsList.filter(path => affects(batch, describe(path), path));
    const mains = touched(listed), details = touched(detailed), isRound = main.page?.kind === "rounds" && app.rounds.touches(batch);
    return {
      projects: unread.wants("projects", projectsChanged(batch)), flag: unread.wants("flag", refreshFlagFor(batch, app.state)), reviews: unread.wants("reviews", touched(counted).length > 0),
      main: unread.wants("main", mains.length > 0 || isRound, main.tells && unread.isBeside("main", mains)),
      detail: unread.wants("detail", details.length > 0 || Boolean(detail.touches?.(batch)), unread.isBeside("detail", details)),
    };
  }

  /** Reads these parts again; forget hidden cached views that the batch affects. Gives what failed, or null, for each part. */
  async #refreshVisible(batch) {
    const {app} = this, {main, detail} = app, before = app.cache.answers, facets = invalidateBatchFacets(main, batch);
    const listed = main.paths(), detailed = detail.paths(), counted = app.reviewPaths?.() ?? [], wanted = this.#wanted(batch, listed, detailed, counted), work = new Map();
    app.owner?.onBatch(batch);
    this.#invalidateHidden(batch, [...listed, ...detailed, ...counted], wanted.flag);
    const late = new Map(); // What the new projects made the page read again, after the reads of this round.
    if (wanted.projects) { app.reader?.clear(); work.set("projects", this.#refreshProjects(late)); }
    if (wanted.flag) work.set("flag", app.run(this.integrationsLane, signal => refreshIntegrationsFlag(app, signal)));
    if (wanted.reviews) work.set("reviews", app.loadReviews());
    if (wanted.main) work.set("main", this.#unread.has("main") ? main.load("passive") : this.#refreshMain(batch, listed, detailed));
    const isLast = wanted.detail && wanted.main && facets;
    if (wanted.detail && !isLast) work.set("detail", detail.load("passive"));
    const failures = new Map([...await Promise.all([...work].map(async ([part, read]) => [part, await failureOf(read)])), ...late]);
    return isLast ? failures.set("detail", await this.#detailAfter(failures.get("main"), before)) : failures;
  }

  /** The detail after the list. With the server away nothing else is asked. */
  #detailAfter(failure, before) {
    return isUnanswered(failure) && this.app.cache.answers === before ? failure : failureOf(this.app.detail.load("passive"));
  }

  #schedule() {
    if (this.#flush !== null || this.#running || !(this.frontier.pending || this.#unread.isDue)) return;
    this.#flush = setTimeout(() => { this.#flush = null; void this.#reconcile(); }, batchDelay);
  }

  async #reconcile() {
    if (this.#running || !(this.frontier.pending || this.#unread.isDue) || this.#connection?.suspended) return;
    const batch = this.frontier.take() ?? emptyBatch(this.frontier.generation), {isOver} = await this.#round(() => this.#refreshVisible(batch));
    if (!isOver) {
      this.frontier.complete(batch);
      this.#connection?.refreshOwner();
    }
  }

  #decodeChange(data) {
    const scope = encodeScope(this.app.core, {allowed_projects: this.app.state.projects.map(project => project.id)});
    return JSON.parse(this.app.core.decodeChange(data, scope));
  }

  receive(frame, data) {
    if (frame.type === "reset") {
      this.app.notify("Live updates restarted. Reloading the current view.");
      void this.bootstrap(true);
      return false;
    }
    if (this.disconnected && host().replayGap?.(this.frontier.pending?.cursor ?? this.frontier.applied, frame)) {
      this.frontier.restore({...emptyBatch(this.frontier.generation), all: true});
    }
    let isProjects = false;
    this.frontier.receive(frame, data, text => {
      const decoded = this.#decodeChange(text);
      if (changeClasses(decoded).has("projects")) isProjects = true;
      return decoded;
    });
    // A new stream begins when the server came back too. What it could not say before can be right now.
    if (isProjects || frame.type === "ready") this.#unread.wake(isProjects);
    this.#schedule();
    return true;
  }

  /** The owner switched view, filter or detail, so what rests or was refused is asked again. A new list is read by itself. */
  resumeView(isNewList = false) {
    if (isNewList) this.#unread.pay("main");
    this.#unread.wake(true);
    this.#schedule();
  }

  /** Refresh the visible views once and resume replay at the last successfully applied change. */
  recheck() {
    if (!this.app.session.active || (this.#pause && !this.#connection) || this.#connection?.suspended) return;
    clearTimeout(this.#flush); this.#flush = null;
    this.#unread.wake(true);
    this.#connection?.resume();
    this.frontier.restore({...emptyBatch(this.frontier.generation), all: true});
    void this.#reconcile();
  }
}
