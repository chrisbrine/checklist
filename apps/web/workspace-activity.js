/* The Activity page: one timeline of what happened in the projects of the reader. An older page stays as it is until the reader leaves it, and a live change only
 * says that there is something newer. */
import {ui} from "./layout.js";
import {Lane, Unavailable, interrupted, settledFailure} from "./loader.js";
import {CapabilityRefused} from "./read.js";
import {clampText, projectSelector, query} from "./routes.js";
import {activityBar, timelineNodes} from "./workspace-activity-view.js";
import {everyMinute} from "./workspace-agents-pieces.js";
import {redraw, scrollerOf} from "./workspace-agents-place.js";

const limit = "50";
/** The search starts when the reader has stopped to type for so many milliseconds. */
export const typingPause = 220;
/** The decoder of the shared Wasm core for this read. */
export const activityDecoder = "decodeWorkspaceActivity";

const activityPath = ({project, text}, cursor) => `/v1/workspace/activity${query({project_id: project && projectSelector(project), text, limit, cursor})}`;
const headOf = data => JSON.stringify([data.total, data.rows[0]?.project_id, data.rows[0]?.id]);

export class ActivityPage {
  scope = {project: null, text: ""};
  /** What stands in the search field, also before it is searched. */
  typed = "";
  isExact = false;
  #blank = {data: null, error: null, isSearching: false, hasNewer: false};
  #cursor = null;
  /** The newest page as the reader last saw it, and as the last live change found it. */
  #seen = null;
  #latest = null;
  /** The projects that the last read covered. */
  #covered = [];
  #lane = new Lane();
  #timer = null;
  #stopClock = null;

  /** `app` runs the reads as in app.js. `ports` can have `openProject(project)` and `openTicket(project, id)`. */
  constructor(app, ports = {}) { Object.assign(this, this.#blank, {app, ports}); }

  /** Opens the page, for all projects or for one. */
  enter(project = null) {
    this.#forget();
    Object.assign(this, {scope: {project, text: ""}, typed: ""});
    this.#stopClock ??= everyMinute(() => this.draw());
    return this.load("enter");
  }

  #forget() {
    clearTimeout(this.#timer);
    this.#lane.abort();
    Object.assign(this, this.#blank);
    this.#cursor = this.#seen = this.#latest = null;
    ui.list.replaceChildren();
    scrollerOf(ui.list).scrollTop = 0;
  }

  /** Leaves the page. Nothing that was read stays on the screen or in memory. */
  clear() {
    this.#stopClock?.();
    this.#stopClock = null;
    this.#forget();
    Object.assign(this, {scope: {project: null, text: ""}, typed: ""});
    ui.toolbar.replaceChildren();
  }

  /** A live change of the newest page matters, also while an older one is open. */
  paths() { return [activityPath(this.scope, null)]; }

  /**
   * Reads the newest page. Resolves true when the page is current or definitely refused, and gives the error when what the reader asked for failed for now.
   * A `passive` read, after a live change, throws that error instead. It leaves an older page alone and only learns whether there is something newer.
   */
  async load(mode) {
    const isPassive = mode === "passive";
    try {
      const {data} = await this.#read(isPassive ? null : this.#cursor);
      if (isPassive && this.#cursor !== null) this.#noteNewer(data);
      else this.#show(data);
    } catch (reason) { this.#failed(reason, mode); }
    this.draw();
    return this.error && !settledFailure(this.error) ? this.error : true;
  }

  /** What is newer than the page that the reader looks at waits for a press. */
  #noteNewer(data) {
    this.#latest = data;
    this.hasNewer = headOf(data) !== this.#seen;
  }

  #failed(reason, mode) {
    if (interrupted(reason)) throw reason;
    const error = reason instanceof CapabilityRefused ? new Unavailable("ticket_detail_read", true) : reason;
    if (settledFailure(error)) this.#forget();
    else if (mode === "passive") throw error;
    // Rows of the search before would stand under the wrong words.
    Object.assign(this, {error, isSearching: false, ...(mode === "search" ? {data: null} : {})});
  }

  async #read(cursor) {
    this.draw();
    return this.app.run(this.#lane, async signal => {
      this.#covered = this.app.state.projects.map(one => one.id);
      const {project} = this.scope, scope = project ? {project_id: project} : {allowed_projects: this.#covered};
      const result = await this.app.reader.page(next => activityPath(this.scope, next), cursor, activityDecoder, scope, signal);
      signal.throwIfAborted();
      if (result.reset) { this.#cursor = null; this.app.notify("The list changed. This is the latest activity."); }
      return result;
    });
  }

  #show(data) {
    if (this.#cursor === null) { this.#seen = headOf(data); this.#latest = null; this.hasNewer = false; }
    Object.assign(this, {data, error: null, isSearching: false});
  }

  /** What a press asked for. A newer read can take its place, and after a failure the live updates try again too. */
  async #ask(read, done = () => {}) {
    try {
      const result = await read;
      if (result instanceof Error) this.app.onFailed?.(result);
      else done();
    } catch (error) { if (!interrupted(error)) throw error; }
  }

  retry() { return this.#ask(this.load("enter")); }

  /** Another page of the same timeline. It begins at its top, and the number of matches gets the focus, as the button can be gone. */
  move(cursor) {
    this.#cursor = cursor;
    return this.#ask(this.load("move"), () => this.#top());
  }

  /** What the last live change found is the newest page already, so this needs no read. */
  showLatest() {
    const data = this.#latest;
    if (!data) return;
    this.#cursor = null;
    this.#show(data);
    this.draw();
    this.#top();
  }

  #top() {
    scrollerOf(ui.list).scrollTop = 0;
    ui.list.querySelector("[data-key='count']")?.focus({preventScroll: true});
    if (this.data) this.app.notify(`${BigInt(this.data.total).toLocaleString()} matching`);
  }

  setExact(isExact) {
    this.isExact = isExact;
    this.draw();
  }

  setProject(project) {
    const {typed} = this, text = clampText(typed.trim());
    this.#forget();
    this.scope = {project, text};
    return this.#ask(this.load("enter"));
  }

  type(text) {
    this.typed = text;
    clearTimeout(this.#timer);
    this.#timer = setTimeout(() => void this.search(), typingPause);
  }

  /** Searches what stands in the field, from the first page. The old rows stay until the new ones are there. */
  search() {
    clearTimeout(this.#timer);
    const text = clampText(this.typed.trim());
    if (text === this.scope.text) return null;
    Object.assign(this, {scope: {...this.scope, text}, isSearching: Boolean(this.data), hasNewer: false});
    this.#cursor = this.#latest = null;
    return this.#ask(this.load("search"), () => this.app.notify(this.data ? `${BigInt(this.data.total).toLocaleString()} matching` : ""));
  }

  /** The projects of the reader changed. The number of matches counts all of them, so with one that went away the whole page goes, and it is read again. */
  applyGrants() {
    const granted = new Set(this.app.state.projects.map(project => project.id)), {project} = this.scope;
    if (project && !granted.has(project)) return this.enter();
    if (project || this.#covered.every(id => granted.has(id))) return this.load("passive");
    this.#forget();
    return this.load("enter");
  }

  draw() {
    const how = {isPassive: true, announce: text => this.app.notify(text)};
    redraw(ui.toolbar, [activityBar(this)], how);
    redraw(ui.list, timelineNodes(this), how);
  }
}
