/* The Activity page: one timeline of what happened in the projects of the reader. An older page stays as it is until the reader leaves it, and a live change only
 * says that there is something newer. What the reader asks for and what a live change checks are separate reads: neither ends the other, and an answer counts only
 * for the question that is still open. */
import {host} from "./host.js";
import {ui} from "./layout.js";
import {Lane, Unavailable, interrupted, settledFailure} from "./loader.js";
import {AccessRequired, CapabilityRefused} from "./read.js";
import {clampText, projectSelector, query} from "./routes.js";
import {updateRelativeTimes} from "./web-helpers.js";
import {activityBar, timelineNodes} from "./workspace-activity-view.js";
import {ago, everyMinute} from "./workspace-agents-pieces.js";
import {redraw, scrollerOf} from "./workspace-agents-place.js";
import {answered, pressed} from "./workspace-agents-reads.js";

const limit = "50";
/** The search starts when the reader has stopped to type for so many milliseconds. */
export const typingPause = 220;
const activityDecoder = "decodeWorkspaceActivity";

const activityPath = ({project, text}, cursor) => `/v1/workspace/activity${query({project_id: project && projectSelector(project), text, limit, cursor})}`;
const headOf = data => JSON.stringify([data.total, data.rows[0]?.project_id, data.rows[0]?.id]);
const superseded = () => new DOMException("A newer question took its place", "AbortError");

export class ActivityPage {
  scope = {project: null, text: ""};
  /** What stands in the search field, also before it is searched. */
  typed = "";
  isExact = false;
  #blank = {data: null, isSearching: false, isTrying: false, hasNewer: false};
  /** The cursor of the page that is shown. It changes together with its rows. */
  #cursor = null;
  /** The page that the reader asked for and that is not there yet. */
  #wish = null;
  /** What failed, and is not mended: the page that the reader asked for, and the look at what is new. One of them never answers for the other. */
  #failedWish = null;
  #failedCheck = null;
  /** Each read has a number. A first page counts only when no younger one was shown. */
  #number = 0;
  #shown = 0;
  /** The newest page as the reader last saw it, and as the last live change found it. */
  #seen = null;
  #latest = null;
  /** The projects that the last read covered. */
  #covered = [];
  #lane = new Lane();
  #liveLane = new Lane();
  #timer = null;
  #stopClock = null;
  #lastDay = new Date().toDateString();

  /** `app` runs the reads as in app.js. `ports` can have `openProject(project)` and `openTicket(project, id)`. */
  constructor(app, ports = {}) { Object.assign(this, this.#blank, {app, ports}); }

  /** What failed. The reader's own wish counts first. */
  get error() { return this.#failedWish?.error ?? this.#failedCheck; }
  /** The live updates look for what is new again. A page that the reader asked for waits for a press. */
  get isRetried() { return this.#failedWish === null; }

  /** Apply the window selection once. Refreshes use the picker’s current value. */
  open(bridge) {
    if (bridge.can("place")) this.ports.activityShown = shown => bridge.ask("place", {place: JSON.stringify(shown)}).catch(() => {});
    const {kind, capabilities} = host(), start = capabilities?.start;
    const selected = kind === "desktop" && start?.surface === "activity" ? start.activity_project : null;
    return this.enter(this.app.state.projects.some(row => row.id === selected) ? selected : null);
  }

  /** Opens the page, for all projects or for one. The other calls need this one first. */
  enter(project = null) {
    this.#forget();
    Object.assign(this, {scope: {project, text: ""}, typed: ""});
    this.#lastDay = new Date().toDateString();
    this.#stopClock ??= everyMinute(() => {
      const today = new Date().toDateString();
      if (today !== this.#lastDay) { this.#lastDay = today; this.draw(); }
      else updateRelativeTimes([ui.list], ago);
    });
    return this.load("enter");
  }

  /** Ends every read and forgets what was read, with all cursors. */
  #forget() {
    clearTimeout(this.#timer);
    this.#lane.abort();
    this.#liveLane.abort();
    Object.assign(this, this.#blank);
    this.#cursor = this.#seen = this.#latest = this.#wish = this.#failedWish = this.#failedCheck = null;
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
   * Reads the page that is shown, or for a `passive` read after a live change the newest one. Resolves true when the page is current or definitely refused, and gives the
   * error when what the reader asked for failed for now. A passive read throws that error instead, and the live updates try again.
   */
  load(mode) { return mode === "passive" ? this.#check() : this.#ask({cursor: this.#cursor, mode}); }

  /** Learns what is new. An older page, or one that the reader waits for, stays alone. */
  async #check() {
    try {
      const {data, number} = await this.#read(this.#liveLane, null);
      this.#failedCheck = null;
      if (this.#cursor === null && !this.#wish?.cursor) this.#show(data, null, number);
      else this.#noteNewer(data, number);
    } catch (reason) {
      const error = this.#failedCheck = this.#failed(reason);
      this.draw();
      if (!settledFailure(error)) throw error;
    }
    this.draw();
    return true;
  }

  /** Reads what the reader asked for. A newer wish ends an older one, and a live change ends none. */
  async #ask(wish) {
    this.#wish = wish;
    this.draw();
    try {
      const {data, reset, number} = await this.#read(this.#lane, wish.cursor);
      if (this.#wish !== wish) throw superseded();
      this.#wish = null;
      if (reset || wish.cursor === null) this.#failedCheck = null; // This was the newest page.
      this.#show(data, reset ? null : wish.cursor, number);
      if (reset) this.app.notify("The list changed. This is the latest activity.");
    } catch (reason) {
      if (this.#wish === wish) this.#wish = null;
      const error = this.#failed(reason);
      this.#failedWish = {error, wish: settledFailure(error) ? {mode: "enter", cursor: null} : wish}; // No cursor outlives a refusal.
      // Rows of the search before would stand under the wrong words.
      Object.assign(this, {isSearching: false, ...(wish.mode === "search" ? {data: null} : {})});
      this.draw();
      return settledFailure(error) ? true : error;
    }
    this.draw();
    return true;
  }

  /** One page of the present scope. When the scope is another one before the answer comes, the answer is worth nothing. */
  async #read(lane, cursor) {
    const {scope} = this, number = this.#number += 1;
    return this.app.run(lane, async signal => {
      this.#covered = this.app.state.projects.filter(one => !one.archived).map(one => one.id);
      const {project} = scope, about = project ? {project_id: project} : {allowed_projects: this.#covered};
      const {data, reset} = await answered(signal, () => this.app.reader.page(next => activityPath(scope, next), cursor, activityDecoder, about, signal));
      if (this.scope !== scope) throw superseded();
      return {data, reset, number};
    });
  }

  /** Rows and cursor change together. A first page that was asked for before the one that is shown says nothing new. */
  #show(data, cursor, number) {
    Object.assign(this, {isSearching: false, isTrying: false});
    this.#failedWish = null;
    if (cursor === null && this.#cursor === null && number < this.#shown) return;
    if (cursor === null) {
      Object.assign(this, {hasNewer: false});
      this.#seen = headOf(data);
      this.#latest = null;
      this.#shown = number;
    }
    this.data = data;
    this.#cursor = cursor;
    this.ports.activityShown?.({
      project: this.scope.project ?? "", isExact: this.isExact,
      activity: {latest: cursor === null, project: data.rows[0]?.project_id ?? "", id: data.rows[0]?.id ?? ""},
    });
  }

  /** What is newer than the page that the reader looks at waits for a press. */
  #noteNewer(data, number) {
    Object.assign(this, {isTrying: false, hasNewer: headOf(data) !== this.#seen});
    this.#latest = {data, number};
  }

  /** Keeps what is shown and says what failed. A refusal empties the page, and the end of the browser session also what the reader typed. */
  #failed(reason) {
    if (reason instanceof AccessRequired) this.clear();
    if (interrupted(reason)) throw reason;
    const error = reason instanceof CapabilityRefused ? new Unavailable("ticket_detail_read", true) : reason;
    if (settledFailure(error)) this.#forget();
    this.isTrying = false;
    return error;
  }

  /** Tries again exactly what failed: the page that the reader asked for, or else the look at what is new, which leaves an older page alone. */
  retry() {
    const {wish} = this.#failedWish ?? {};
    this.isTrying = true;
    if (wish) return pressed(this.app, this.#ask(wish), () => { if (wish.mode === "move") this.#top(); });
    this.draw();
    return pressed(this.app, this.#check().catch(error => { if (interrupted(error)) throw error; return error; }));
  }

  /** Another page of the same timeline. It begins at its top, and the number of matches gets the focus, as the button can be gone. */
  move(cursor) { return pressed(this.app, this.#ask({mode: "move", cursor}), () => this.#top()); }

  /** What the last live change found is the newest page already, so this needs no read. A page that is still under way is not wanted any more. */
  showLatest() {
    if (!this.#latest) return;
    const {data, number} = this.#latest;
    this.#wish = null;
    this.#lane.abort();
    this.#show(data, null, number);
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
    const text = clampText(this.typed.trim());
    this.#forget();
    this.scope = {project, text};
    return pressed(this.app, this.load("enter"));
  }

  type(text) {
    this.typed = text;
    clearTimeout(this.#timer);
    this.#timer = setTimeout(() => void this.search(), typingPause);
  }

  /** Searches what stands in the field, from the first page. The old rows stay until the new ones are there, but their cursors belong to the search before. */
  search() {
    clearTimeout(this.#timer);
    const text = clampText(this.typed.trim());
    if (text === this.scope.text) return null;
    this.scope = {...this.scope, text};
    this.#dropCursors();
    this.isSearching = Boolean(this.data);
    return pressed(this.app, this.#ask({mode: "search", cursor: null}), () => this.app.notify(this.data ? `${BigInt(this.data.total).toLocaleString()} matching` : ""));
  }

  /** The rows stay, and no cursor of theirs can be used again. */
  #dropCursors() {
    this.#liveLane.abort();
    this.#cursor = this.#latest = this.#failedWish = this.#failedCheck = null;
    this.#shown = 0;
    this.hasNewer = false;
    if (this.data) this.data = {...this.data, has_more: false, next_cursor: null, previous_cursor: null};
  }

  /** The projects of the reader changed. The number of matches counts all of them, so with one that went away the whole page goes. Cursors go with every change. */
  applyGrants() {
    const {projects} = this.app.state, {project} = this.scope;
    if (project) return projects.some(row => row.id === project) ? this.load("passive") : this.enter();
    const granted = new Set(projects.filter(row => !row.archived).map(row => row.id));
    if (this.#covered.every(id => granted.has(id))) {
      if (granted.size === this.#covered.length) return this.load("passive");
      this.#dropCursors();
    } else this.#forget();
    return this.load("enter");
  }

  draw() {
    if (!this.#stopClock) return; // The page was left.
    const how = {isPassive: true, announce: text => this.app.notify(text)};
    redraw(ui.toolbar, [activityBar(this)], how);
    redraw(ui.list, timelineNodes(this), how);
  }
}
