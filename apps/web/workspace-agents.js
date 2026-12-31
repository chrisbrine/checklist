/* The Agents page: who works, on which computer and on what, and what each session received. It only reads. A note is written in the app's own composer, or in the
 * one that a browser may use, and a computer is changed in the app's own sheets. */
import {el} from "./dom.js";
import {showList, ui} from "./layout.js";
import {failureOfAll} from "./live-unread.js";
import {failureText, interrupted} from "./loader.js";
import {AccessRequired} from "./read.js";
import {updateRelativeTimes} from "./web-helpers.js";
import {ago, counted, everyMinute, projectPick, toggle} from "./workspace-agents-pieces.js";
import {Evidence, projectOf} from "./workspace-agents-evidence.js";
import {redraw, scrollerOf} from "./workspace-agents-place.js";
import {PagedList, computerKey, isGone, pressed, sessionKey, sources} from "./workspace-agents-reads.js";
import {rosterNodes} from "./workspace-agents-roster.js";
import {sendToSession} from "./agents-session-actions.js";
import {isCurrent} from "./workspace-agents-roster.js";
import {SessionPanel} from "./workspace-agents-session.js";

const typing = "input, textarea, select, [contenteditable]";

export class AgentsPage {
  scope = {project: null, isQuiet: false};
  /** Sessions that were read for one computer: all of them, or with ":ended" at the end of the key those that ended. */
  parts = new Map();
  /** What all reads said about where each session is, also those of lists that are closed again. */
  #evidence = new Evidence();
  /** What the reader opened or closed. Everything else stands as the page finds it best. */
  #folds = new Map();
  /** Why something left the page. It stands above the list until the reader goes on. */
  notice = null;
  /** Projects that a read of this visit was refused for. An answer that comes late can still have their rows. */
  #refused = new Set();
  /** Lists that are read once more, because the number of sessions did not fit them. */
  #again = null;
  #stopClock = null;
  #activated = () => {
    if (!document.hidden && !this.list.isRunning) void this.#ask(this.load("enter"), () => {});
  };
  #listTop = 0;

  /**
   * `app` runs the reads: `run`, `reader`, `state.projects`, `projectName` and `notify` as in app.js. `ports` are what can be opened from here, and one that is missing has
   * no button: `openProject(project)`, `openTicket(project, id)`, `openTriage(project, id)`, `openWork(project, session)`, `sendNote({project, session, ticket})` for the composer of the desktop app,
   * `composer(agent)` for the form of a browser or null, and `changeComputer(kind, {project, machine, session})`. `hasWork` says that the server knows `view=work`.
   */
  constructor(app, ports = {}, {hasWork = true} = {}) {
    Object.assign(this, {app, ports, hasWork, panel: new SessionPanel(this)});
    this.list = this.#newList();
    this.escape = event => {
      if (event.key !== "Escape" || event.defaultPrevented || event.target.closest?.(typing)) return;
      this.close();
    };
  }

  #newList() {
    const {project} = this.scope, source = () => sources.roster({...this.scope, hasWork: this.hasWork}, this.app.state.projects.map(one => one.id));
    return new PagedList(this.app, source, {onDenied: error => this.denied(error, project), keeps: row => this.#maySee(row.project_id)});
  }

  #maySee(project) { return !this.#refused.has(project) && this.app.state.projects.some(({id}) => id === project); }

  /** Opens the page, for all projects or for one. The other calls need this one first. */
  enter(project = null) {
    this.scope = {...this.scope, project};
    this.#forget();
    if (!this.#stopClock) document.getElementById("detail").addEventListener("keydown", this.escape);
    globalThis.window?.addEventListener?.("focus", this.#activated);
    this.#stopClock ??= everyMinute(() => updateRelativeTimes([ui.list, ui.detailBody], ago));
    return this.load("enter");
  }

  #forget() {
    this.list.abort(); this.#again = null; this.#close(""); this.panel.clear();
    this.#refused.clear(); this.#evidence = new Evidence(); this.notice = null;
    this.list = this.#newList(); ui.list.replaceChildren(); scrollerOf(ui.list).scrollTop = 0;
  }

  /** Leaves the page. Nothing that was read stays on the screen or in memory. */
  clear() {
    this.scope = {...this.scope, project: null};
    globalThis.window?.removeEventListener?.("focus", this.#activated);
    this.#stopClock?.(); this.#stopClock = null;
    document.getElementById("detail").removeEventListener("keydown", this.escape);
    this.#forget(); ui.toolbar.replaceChildren();
  }

  /** Forgets the reads and the folds whose key begins with `start`. A computer that is opened again is read again. `hasLeft` says that the computer itself went away. */
  #close(start, hasLeft = false) {
    for (const key of [...this.parts.keys()]) if (key.startsWith(start)) this.#dropPart(key, hasLeft);
    for (const key of this.#folds.keys()) if (key.startsWith(start)) this.#folds.delete(key);
  }

  /** Ended sessions cannot stand open without their list. */
  #dropPart(key, hasLeft = false) {
    const part = this.parts.get(key);
    part.abort();
    if (!hasLeft) this.#evidence.letGo(key, part);
    this.parts.delete(key);
    if (key.endsWith(":ended")) this.#folds.delete(key);
  }

  /** Lists of a computer that left, and lists that nobody sees, are read no more. The one with the open session is, or nobody would know where that session is now. */
  #dropIdle() {
    const here = this.list.rows.map(computerKey);
    for (const [key, part] of [...this.parts]) {
      const isSeen = this.isOpen(key) && this.isOpen(key.replace(/:ended$/, ""));
      if (!this.list.error && !here.some(computer => key.startsWith(computer))) this.#close(key, !this.list.next);
      else if (!isSeen && !this.#hasOpenSession(part)) this.#dropPart(key);
    }
  }

  #hasOpenSession(part) { return part.rows.some(agent => sessionKey(agent) === this.panel.key); }

  /** What the page shows now. A live change of one of these has to be read again. */
  paths() { return [this.list.path, ...[...this.parts.values()].map(part => part.path), ...this.panel.paths()]; }

  /**
   * Reads what the page shows. Resolves true when it is current or definitely refused, and gives the error when what the reader asked for failed for now.
   * A `passive` read, after a live change, throws that error instead: the page keeps what it has, and the live updates try again.
   */
  async load(mode) {
    const {list, panel} = this, lists = this.#lists(), reads = lists.map(one => (one === panel.notes ? panel.read() : one.read()));
    this.draw();
    // Each answer shows as soon as it is there, so that no button stands beside what another answer changed already.
    for (const read of reads) read.catch(() => {}).then(() => { if (this.list === list) this.#answered(); });
    const failures = (await Promise.allSettled(reads)).map(({reason}, at) => this.#failure(lists[at], reason));
    await this.#again;
    const failure = failureOfAll([...failures, ...[...this.parts.values()].map(({error}) => (error && !isGone(error) ? error : null))].filter(Boolean));
    if (this.list !== list) throw failure ?? new DOMException("Another list took its place", "AbortError");
    if (failure && (mode === "passive" || interrupted(failure))) throw failure;
    return failure ?? true;
  }

  /** What failed for the page. A list that left it in the meantime, for example after a refusal, is nobody's failure. */
  #failure(list, reason) { return reason instanceof AccessRequired || this.#lists().includes(list) ? reason : null; }

  #lists() { return [this.list, ...this.parts.values(), this.panel.notes].filter(Boolean); }

  #ask(read, done = () => this.#sayCount()) { return pressed(this.app, read, done); }

  #sayCount() {
    const count = this.list.rows.reduce((sum, computer) => sum + BigInt(computer.session_count), 0n);
    this.app.notify(`${counted(count, "session")}${this.list.next ? " so far" : ""}`);
  }

  retry() {
    this.notice = null;
    this.#refused.clear();
    return this.#ask(this.load("enter"));
  }

  more() { return this.#partRead(this.list.more()); }
  setProject(project) { return this.#ask(this.enter(project)); }

  setQuiet(isQuiet) {
    this.scope = {...this.scope, isQuiet};
    this.list.renew();
    for (const key of [...this.parts.keys()].filter(one => one.endsWith(":ended"))) this.#close(key);
    return this.retry();
  }

  /** The projects of the reader changed. What belongs to one that went away leaves the page and its memory at once, and the rest is read again. */
  applyGrants() {
    const {project} = this.scope;
    this.#refused.clear();
    if (project && !this.#maySee(project)) return this.enter();
    this.#keepProjects(id => this.#maySee(id));
    for (const list of this.#lists()) list.renew(); // Each cursor belongs to the grants that it was made for.
    return this.load("passive");
  }

  /** Everything of the other projects leaves the page and its memory. */
  #keepProjects(isKept) {
    for (const key of new Set([...this.parts.keys(), ...this.#folds.keys()])) if (!isKept(projectOf(key))) this.#close(key);
    this.list.keep(isKept);
    this.#evidence.keep(isKept);
    if (this.panel.agent && !isKept(this.panel.agent.project_id)) this.#leaveSession();
  }

  /**
   * A read was refused, so what it belongs to goes before anything is drawn again: all of it without a session of the browser or when all projects were asked for, and else
   * that project. Rows of the other projects stay. The cursor of the list goes in any case, because it was made with the project that is refused now, and so does an answer
   * that is still under way.
   */
  denied(error, project) {
    if (error instanceof AccessRequired) return this.clear();
    if (project !== null) this.#refused.add(project);
    this.#keepProjects(id => project !== null && id !== project);
    this.list.renew();
    // A refused list says it itself. Among several projects the one that is meant has to be named.
    const name = project !== null && !this.scope.project ? `${this.app.projectName(project)}: ` : "";
    this.notice = this.list.error ? null : `${name}${failureText(error)}`;
    if (this.notice) this.app.notify(this.notice);
    this.draw();
    // Without that project the list has another first page. A read that runs begins again by itself.
    if (project !== null && !this.scope.project && !this.list.isRunning) void this.#ask(this.load("enter"), () => {});
    return undefined;
  }

  /** The server does not have the open session any more, or not for this reader. */
  sessionGone() {
    if (!this.panel.agent) return;
    this.#leaveSession();
    this.notice = "The session that was open is not available any more.";
    this.draw();
  }

  #leaveSession() {
    const hadFocus = document.getElementById("detail").contains(document.activeElement);
    this.panel.clear();
    if (hadFocus) ui.mainHeading.focus();
  }

  /** What is known about a session: its newest entry as `agent`, `isListed`, and `isCertain` when its computer can be changed. */
  lookUp(key) {
    this.#hear();
    return this.#evidence.about(key, this.list, this.parts);
  }

  #hear() { this.#evidence.hear(this.list, this.parts, this.scope.isQuiet); }

  /** After each read, and when a list was folded: the open session follows, and then everything is drawn. */
  settle() {
    this.#hear();
    this.#dropIdle();
    this.#follow();
    this.draw();
  }

  /** An answer came. If all are there and the number of sessions still does not fit a list, that list is read once more. Folding alone never reads. */
  #answered() {
    this.settle();
    const keys = this.#evidence.unsettled(this.parts, this.scope.isQuiet);
    if (!keys.length) return;
    const chain = Promise.all([this.#again, ...keys.map(key => this.readPart(key))]);
    this.#again = chain;
    void chain.finally(() => { if (this.#again === chain) this.#again = null; });
  }

  /** The open session shows what the newest read that found it says. An older row in another list never brings it back to where it was before. */
  #follow() {
    const {panel} = this, known = panel.agent && this.lookUp(panel.key);
    if (known) Object.assign(panel, {agent: known.agent, isListed: known.isListed});
  }

  computerOf(agent) { return this.list.rows.find(computer => computer.project_id === agent.project_id && computer.id === (agent.machine_id ?? "unknown")) ?? null; }

  isSelected(agent) { return this.panel.key === sessionKey(agent); }

  messageAction(agent) {
    const {project_id: project} = agent;
    const allowed = () => this.app.owner?.writable(project) && isCurrent(agent) &&
      this.app.state.projects.some(row => row.id === project && !row.archived);
    if (!allowed()) return null;
    return () => {
      const key = sessionKey(agent), current = this.lookUp(key);
      if (!allowed() || !current?.isListed || !isCurrent(current.agent) || current.agent.provider !== agent.provider) return;
      if (!this.isSelected(agent)) this.open(key);
      if (this.panel.key === key && this.panel.canChange(project)) sendToSession(this.panel, null);
    };
  }

  open(key) {
    const known = this.lookUp(key);
    if (!known) return null;
    this.notice = null;
    if (ui.shell.dataset.view === "list") this.#listTop = scrollerOf(ui.list).scrollTop;
    const read = this.panel.open(known.agent);
    this.settle();
    return read;
  }

  /** Back to the list, where it was, and to the row of the session. */
  close() {
    const {key} = this.panel;
    if (!key) return;
    this.panel.clear();
    this.settle();
    scrollerOf(ui.list).scrollTop = this.#listTop;
    showList(key);
  }

  /** A computer is open when its sessions came with it, until the reader decides otherwise. */
  isOpen(key) { return this.#folds.get(key) ?? this.list.rows.some(computer => computerKey(computer) === key && computer.sessions?.length > 0); }

  toggle(key) {
    const isOpen = !this.isOpen(key), computer = this.list.rows.find(one => key.startsWith(computerKey(one)));
    this.#folds.set(key, isOpen);
    if (isOpen && !this.parts.has(key) && (key.endsWith(":ended") || !computer.sessions?.length)) return this.readPart(key);
    return this.settle();
  }

  #partOf(key) {
    const computer = this.list.rows.find(one => key.startsWith(computerKey(one))), isEnded = key.endsWith(":ended");
    const source = {project: computer.project_id, machine: computer.id, isEnded, hasWork: this.hasWork};
    const part = new PagedList(this.app, () => sources.sessions(source), {isOver: isGone, onDenied: error => this.denied(error, source.project),
      needs: () => (this.#hasOpenSession(part) ? [this.panel.agent.id] : [])});
    this.parts.set(key, part);
    return part;
  }

  /** Reads the sessions of one computer, for the first time or again. */
  readPart(key) { return this.#partRead((this.parts.get(key) ?? this.#partOf(key)).read()); }
  morePart(key) { return this.#partRead(this.parts.get(key).more()); }

  /** The list shows its failure itself, and the live updates read the page again. */
  failed(error) { if (!interrupted(error)) this.app.onFailed?.(error); }

  async #partRead(read) {
    const settled = read.catch(error => this.failed(error));
    this.draw();
    await settled;
    this.#answered();
  }

  draw() {
    if (!this.#stopClock) return; // The page was left.
    const {app, scope} = this, how = {isPassive: true, announce: text => app.notify(text)};
    redraw(ui.toolbar, [el("div", {className: "scope-bar", data: {item: "scope"}}, projectPick(app.state.projects, scope.project, project => void this.setProject(project)),
      toggle("scope:quiet", "Show quiet", scope.isQuiet, () => void this.setQuiet(!this.scope.isQuiet)))], how);
    redraw(ui.list, rosterNodes(this), how);
    this.panel.draw();
  }
}
