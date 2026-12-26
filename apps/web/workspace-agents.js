/* The Agents page: who works, on which computer and on what, and what each session received. It only reads. A note is written in the app's own composer, or in the
 * one that a browser may use, and a computer is changed in the app's own sheets. */
import {el} from "./dom.js";
import {showList, ui} from "./layout.js";
import {interrupted} from "./loader.js";
import {counted, everyMinute, projectPick, toggle} from "./workspace-agents-pieces.js";
import {redraw, scrollerOf} from "./workspace-agents-place.js";
import {PagedList, computerKey, isGone, sessionKey, sources} from "./workspace-agents-reads.js";
import {rosterNodes} from "./workspace-agents-roster.js";
import {SessionPanel} from "./workspace-agents-session.js";

const typing = "input, textarea, select, [contenteditable]";

export class AgentsPage {
  scope = {project: null, isQuiet: false};
  /** Sessions that were read for one computer: all of them, or with ":ended" at the end of the key those that ended. */
  parts = new Map();
  /** What the reader opened or closed. Everything else stands as the page finds it best. */
  #folds = new Map();
  /** Whether the reader asked for the last read, and not a live change. */
  isAsked = false;
  #stopClock = null;
  #listTop = 0;

  /**
   * `app` runs the reads: `run`, `reader`, `state.projects`, `projectName` and `notify` as in app.js. `ports` are what can be opened from here, and one that is missing has
   * no button: `openProject(project)`, `openTicket(project, id)`, `openTriage(project, id)`, `openWork(project, session)`, `sendNote({project, session, ticket})` for the composer of the desktop app,
   * `composer(agent)` for the form of a browser or null, and `changeComputer(kind, {project, machine})`. `hasWork` says that the server knows `view=work`.
   */
  constructor(app, ports = {}, {hasWork = true} = {}) {
    Object.assign(this, {app, ports, hasWork, panel: new SessionPanel(this)});
    this.list = this.#newList();
    this.escape = event => {
      if (event.key !== "Escape" || event.defaultPrevented || event.target.closest?.(typing)) return;
      this.close();
    };
  }

  #newList() { return new PagedList(this.app, () => sources.roster({...this.scope, hasWork: this.hasWork}, this.app.state.projects.map(project => project.id))); }

  /** Opens the page, for all projects or for one. */
  enter(project = null) {
    this.#forget();
    this.scope = {...this.scope, project};
    if (!this.#stopClock) document.getElementById("detail").addEventListener("keydown", this.escape);
    this.#stopClock ??= everyMinute(() => this.draw());
    return this.load("enter");
  }

  #forget() {
    this.list.abort();
    this.#close("");
    this.panel.clear();
    this.list = this.#newList();
    ui.list.replaceChildren();
    scrollerOf(ui.list).scrollTop = 0;
  }

  /** Leaves the page. Nothing that was read stays on the screen or in memory. */
  clear() {
    this.#stopClock?.();
    this.#stopClock = null;
    document.getElementById("detail").removeEventListener("keydown", this.escape);
    this.#forget();
    ui.toolbar.replaceChildren();
  }

  /** Forgets the reads and the folds whose key begins with `start`. A computer that is opened again is read again. */
  #close(start) {
    for (const [key, part] of this.parts) if (key.startsWith(start)) { part.abort(); this.parts.delete(key); }
    for (const key of this.#folds.keys()) if (key.startsWith(start)) this.#folds.delete(key);
  }

  /** What the page shows now. A live change of one of these has to be read again. */
  paths() { return [this.list.path, ...[...this.parts.values()].map(part => part.path), ...this.panel.paths()]; }

  /**
   * Reads what the page shows. Resolves true when it is current or definitely refused, and gives the error when what the reader asked for failed for now.
   * A `passive` read, after a live change, throws that error instead: the page keeps what it has, and the live updates try again.
   */
  async load(mode) {
    this.isAsked = mode !== "passive";
    const reads = [this.list.read(), ...[...this.parts.values()].map(part => part.read()), this.panel.read()];
    this.draw();
    const errors = (await Promise.allSettled(reads)).filter(read => read.status === "rejected").map(read => read.reason);
    const stopped = errors.find(interrupted);
    if (stopped) throw stopped;
    this.#follow();
    this.draw();
    if (errors.length && mode === "passive") throw errors[0];
    return errors[0] ?? true;
  }

  /** What a press on the page asked for. A newer read can take its place, and after a failure the live updates try again too. */
  async #ask(read) {
    try {
      const result = await read, count = this.list.rows.reduce((sum, computer) => sum + BigInt(computer.session_count), 0n);
      if (result instanceof Error) this.app.onFailed?.(result);
      else this.app.notify(`${counted(count, "session")}${this.list.next ? " so far" : ""}`);
    } catch (error) { if (!interrupted(error)) throw error; }
  }

  retry() { return this.#ask(this.load("enter")); }
  more() { return this.#partRead(this.list.more()); }
  setProject(project) { return this.#ask(this.enter(project)); }

  setQuiet(isQuiet) {
    this.scope = {...this.scope, isQuiet};
    for (const key of [...this.parts.keys()].filter(one => one.endsWith(":ended"))) this.#close(key);
    return this.retry();
  }

  /** The projects of the reader changed. What belongs to one that went away leaves the page and its memory at once, and the rest is read again. */
  applyGrants() {
    const granted = new Set(this.app.state.projects.map(project => project.id)), {project} = this.scope, lost = this.list.rows.filter(computer => !granted.has(computer.project_id));
    if (project && !granted.has(project)) return this.enter();
    if (this.panel.agent && !granted.has(this.panel.agent.project_id)) this.#leaveSession();
    for (const computer of lost) this.#close(computerKey(computer));
    this.list.keep(granted);
    return this.load("passive");
  }

  #leaveSession() {
    const hadFocus = document.getElementById("detail").contains(document.activeElement);
    this.panel.clear();
    if (hadFocus) ui.mainHeading.focus();
  }

  #agents() { return [...this.list.rows.flatMap(computer => computer.sessions ?? []), ...[...this.parts.values()].flatMap(part => part.rows)]; }

  /** The open session shows what the newest read says about it, and a computer that left the list is read no more. */
  #follow() {
    const {panel} = this, here = this.list.rows.map(computerKey);
    if (!this.list.error) for (const key of [...this.parts.keys()].filter(one => !here.some(computer => one.startsWith(computer)))) this.#close(key);
    if (!panel.agent) return;
    const found = this.#agents().find(agent => sessionKey(agent) === panel.key);
    panel.isListed = Boolean(found);
    if (found) panel.agent = found;
  }

  computerOf(agent) { return this.list.rows.find(computer => computer.project_id === agent.project_id && computer.id === (agent.machine_id ?? "unknown")) ?? null; }

  isSelected(agent) { return this.panel.key === sessionKey(agent); }

  open(key) {
    const agent = this.#agents().find(one => sessionKey(one) === key);
    if (!agent) return null;
    if (ui.shell.dataset.view === "list") this.#listTop = scrollerOf(ui.list).scrollTop;
    const read = this.panel.open(agent);
    this.draw();
    return read;
  }

  /** Back to the list, where it was, and to the row of the session. */
  close() {
    const {key} = this.panel;
    if (!key) return;
    this.panel.clear();
    this.draw();
    scrollerOf(ui.list).scrollTop = this.#listTop;
    showList(key);
  }

  /** A computer is open when its sessions came with it, until the reader decides otherwise. */
  isOpen(key) { return this.#folds.get(key) ?? this.list.rows.some(computer => computerKey(computer) === key && computer.sessions?.length > 0); }

  toggle(key) {
    const isOpen = !this.isOpen(key), computer = this.list.rows.find(one => key.startsWith(computerKey(one)));
    if (!isOpen) this.#close(key);
    this.#folds.set(key, isOpen);
    if (isOpen && !this.parts.has(key) && (key.endsWith(":ended") || !computer.sessions?.length)) return this.readPart(key);
    return this.draw();
  }

  #partOf(key) {
    const computer = this.list.rows.find(one => key.startsWith(computerKey(one))), isEnded = key.endsWith(":ended");
    const source = {project: computer.project_id, machine: computer.id, isEnded, hasWork: this.hasWork};
    const part = new PagedList(this.app, () => sources.sessions(source), isGone);
    this.parts.set(key, part);
    return part;
  }

  /** Reads the sessions of one computer, for the first time or again. */
  readPart(key) { return this.#partRead((this.parts.get(key) ?? this.#partOf(key)).read()); }
  morePart(key) { return this.#partRead(this.parts.get(key).more()); }

  async #partRead(read) {
    const settled = read.catch(() => {});
    this.draw();
    await settled;
    this.draw();
  }

  draw() {
    const {app, scope} = this, how = {isPassive: true, announce: text => app.notify(text)};
    redraw(ui.toolbar, [el("div", {className: "scope-bar", data: {item: "scope"}}, projectPick(app.state.projects, scope.project, project => void this.setProject(project)),
      toggle("scope:quiet", "Show quiet", scope.isQuiet, () => void this.setQuiet(!this.scope.isQuiet)))], how);
    redraw(ui.list, rosterNodes(this), how);
    this.panel.draw();
  }
}
