/* The Needs You page: what waits for the owner on the left, and one request on the right. In a browser the owner answers below the request. In a desktop app the
 * strip of the app answers, and this page only proposes (docs/server/shared-needs-you.md). */
import {el, releaseMedia} from "./dom.js";
import {showDetail, showList, ui} from "./layout.js";
import {interrupted} from "./loader.js";
import {PageHost} from "./needs-you-host.js";
import {settleFields} from "./needs-you-fields.js";
import {questionParts} from "./needs-you-form.js";
import {PageKeys} from "./needs-you-keys.js";
import {listNodes, toolbarNodes} from "./needs-you-list.js";
import {leaves} from "./needs-you-model.js";
import {RequestPane} from "./needs-you-pane.js";
import {PlaceTeller} from "./needs-you-place.js";
import {requestKey, requestList, ticketList} from "./needs-you-reads.js";
import {requestNodes} from "./needs-you-request.js";
import {PageSteps} from "./needs-you-steps.js";
import {clampText} from "./routes.js";
import {typingPause} from "./workspace-activity.js";
import {everyMinute} from "./workspace-agents-pieces.js";
import {redraw} from "./workspace-agents-place.js";

const receiptTime = 8_000;

export class NeedsYouPage {
  segment = "requests";
  filter = {status: "open", project: "", text: ""};
  /** What stands in the search field, also before it is searched. */
  typed = "";
  counts = {open: null, snoozed: null, tickets: null};
  /** What was recorded last, for some seconds. */
  receipt = null;
  /** The requests with saved text. Only a desktop app knows them. */
  drafted = new Set();
  #timers = {search: null, receipt: null};
  #stopClock = null;
  #near = null;
  /** Where the list was before a request took its place. */
  #scrolled = 0;

  /**
   * `app` runs the reads and sends the commands: `run`, `reader`, `core`, `writes`, `state.projects`, `projectName`, `media`, `notify` and `onFailed` as in app.js.
   * `ports` can have `openTicket(project, id)` for a browser. Around the page of a desktop app, `host` answers what the page may ask.
   */
  constructor(app, ports = {}, host = new PageHost()) {
    Object.assign(this, {app, ports, host});
    this.list = this.#newList();
    this.tickets = this.#newTickets();
    this.pane = new RequestPane(this);
    this.keys = new PageKeys(this);
    this.place = new PlaceTeller(this);
    this.steps = new PageSteps(this);
    /** The rows have a pane of their own, so that they scroll beside the open request. */
    this.rows = el("div", {className: "pane ask-list"});
  }

  #newList() { return requestList(this.app, () => this.filter, data => this.#count(data)); }
  #newTickets() { return ticketList(this.app, count => { this.counts.tickets = count; }); }

  /** The number of open requests, also while a search or another filter is on. */
  #count({open_count: open, snoozed_count: snoozed}) {
    if (!this.filter.text) Object.assign(this.counts, {open, snoozed});
  }

  /** Opens the page: at one request {project, id}, where a page before this one was, or at the first thing that waits. */
  async enter(request = null) {
    this.#forget();
    const before = this.place.read();
    if (before) Object.assign(this, {segment: before.segment, filter: {...this.filter, ...before.filter}});
    ui.list.replaceChildren(this.rows);
    document.getElementById("detail").setAttribute("role", "region");
    this.keys.start();
    this.#watchEnd();
    this.#stopClock ??= everyMinute(() => this.draw());
    this.host.offer({refresh: () => this.quiet(this.load("passive")), move: step => this.steps.move(step), select: chosen => this.steps.select(chosen), find: () => this.keys.find(), showField: id => this.pane.showField(id), draft: told => this.#told(told)});
    const wanted = request ?? before?.request;
    if (wanted) this.pane.row = {project_id: wanted.project, id: wanted.id, title: "", status: null};
    const result = await this.load("enter");
    if (!wanted) this.#arrive();
    else if (request) this.#reveal(true);
    else if (before.isOpen) this.#reveal(false);
    this.place.restore(before);
    return result;
  }

  /** With one thing to do the page opens it. With none it shows the tickets of the owner, when there are some. */
  #arrive() {
    if (this.pane.row || this.filter.status !== "open" || this.filter.text) return;
    if (this.list.rows.length === 1 && !this.list.next) void this.open(requestKey(this.list.rows[0]), false);
    else if (this.list.isRead && !this.list.rows.length && Number(this.counts.tickets)) this.show("tickets");
  }

  #forget() {
    for (const timer of Object.values(this.#timers)) clearTimeout(timer);
    this.list.abort();
    this.tickets.abort();
    this.pane.clear();
    Object.assign(this, {receipt: null, typed: "", segment: "requests", filter: {status: "open", project: "", text: ""}, counts: {open: null, snoozed: null, tickets: null}, drafted: new Set()});
    Object.assign(this, {list: this.#newList(), tickets: this.#newTickets()});
    this.rows.replaceChildren();
  }

  /** Leaves the page. Nothing that was read stays on the screen or in memory. */
  clear() {
    this.#stopClock?.();
    this.#stopClock = null;
    this.#near?.disconnect();
    this.#near = null;
    this.keys.stop();
    this.place.stop();
    this.#forget();
    document.getElementById("detail").removeAttribute("role");
    ui.toolbar.replaceChildren();
    ui.list.replaceChildren();
    delete ui.detailHeading.dataset.isQuiet;
  }

  /** What the page shows now. A live change of one of these has to be read again. */
  paths() { return [this.list.path, this.tickets.path, ...this.pane.paths()]; }

  /**
   * Reads what the page shows. Resolves true when it is current or definitely refused, and gives the error when what the owner asked for failed for now.
   * A `passive` read, after a live change, throws that error instead: the page keeps what it has, and the live updates try again.
   */
  async load(mode) {
    const reads = [this.list.read(), this.tickets.read(), this.pane.load()];
    this.draw();
    const errors = (await Promise.allSettled(reads)).filter(read => read.status === "rejected").map(read => read.reason), stopped = errors.find(interrupted);
    if (stopped) throw stopped;
    this.draw();
    if (errors.length && mode === "passive") throw errors[0];
    return errors[0] ?? true;
  }

  /** What a press on the page asked for. After a failure the live updates try again too. */
  async #ask(read) {
    try {
      const result = await read;
      if (result instanceof Error) this.app.onFailed?.(result);
    } catch (error) { if (!interrupted(error)) this.app.onFailed?.(error); }
  }

  quiet(read) { return read.catch(error => { if (!interrupted(error)) this.app.onFailed?.(error); }); }
  retry() { return this.#ask(this.load("enter")); }

  async more() {
    const read = (this.segment === "tickets" ? this.tickets : this.list).more().catch(() => {}); // The list keeps its failure and shows it.
    this.draw();
    await read;
    this.draw();
  }

  /** The next rows come before the owner reaches the end of the list. */
  #watchEnd() {
    this.#near ??= new IntersectionObserver(seen => {
      const list = this.segment === "tickets" ? this.tickets : this.list;
      if (seen.some(one => one.isIntersecting) && list.next && !list.isLoading && !list.error) void this.more();
    }, {rootMargin: "300px"});
  }

  #how = {isPassive: true, announce: text => this.app.notify(text)};

  /** The projects of the reader changed. What belongs to one that went away leaves the page and its memory at once, and the rest is read again. */
  applyGrants() {
    const granted = new Set(this.app.state.projects.map(project => project.id));
    this.list.keep(id => granted.has(id));
    this.tickets.keep(id => granted.has(id));
    if (this.filter.project && !granted.has(this.filter.project)) this.filter = {...this.filter, project: ""};
    if (this.pane.row && !granted.has(this.pane.row.project_id)) this.close();
    this.draw();
    return this.load("passive");
  }

  /** While the page shows the tickets no request stands beside them. The one that was open comes back with the requests. */
  show(segment) {
    const {row} = this.pane, back = segment === "requests" ? this.steps.parked : null;
    this.steps.parked = segment === "tickets" ? row : null;
    this.segment = segment;
    if (segment === "tickets") this.pane.clear();
    if (back) void this.openRow(back, false);
    this.draw();
    this.app.notify(segment === "tickets" ? "Your tickets" : "Requests");
  }

  setFilter(change) {
    this.filter = {...this.filter, ...change};
    this.list.abort();
    this.list = this.#newList(); // Rows of another filter would stand under the wrong name.
    return this.#ask(this.#readList());
  }

  async #readList() {
    const read = this.list.read();
    this.draw();
    try { await read; } finally { this.draw(); }
    return this.list.error ?? true;
  }

  search(text, isNow = false) {
    this.typed = clampText(text);
    clearTimeout(this.#timers.search);
    const start = () => void this.setFilter({text: this.typed.trim()});
    if (isNow) return start();
    this.#timers.search = setTimeout(start, typingPause);
    return this.draw();
  }

  /** Opens a request of the list. `movesFocus` is false when the page opens it by itself. */
  open(key, movesFocus = true) {
    const row = this.list.rows.find(one => requestKey(one) === key);
    return row ? this.openRow(row, movesFocus) : null;
  }

  openRow(row, movesFocus) {
    const read = this.quiet(this.pane.open(row)).then(() => this.draw());
    this.#reveal(movesFocus);
    return read;
  }

  /** Shows the request. In the narrow layout it takes the place of the list. */
  #reveal(movesFocus) {
    this.#scrolled = this.rows.scrollTop;
    this.draw();
    showDetail(this.pane.summary?.title || "Request", movesFocus);
    const detail = document.getElementById("detail");
    if (detail.scrollTop) detail.scrollTop = 0;
  }

  /** Back to the list, where it was, and to the row of the request. */
  close() {
    const {key} = this.pane;
    this.pane.clear();
    this.draw();
    showList(key);
    this.rows.scrollTop = this.#scrolled;
  }

  /** A command was recorded. When the request left the list, the page goes on to the next one. */
  async recorded(row, action, result, text) {
    const key = requestKey(row), isOpen = this.pane.key === key, hasLeft = leaves(this.filter.status, result), next = hasLeft ? this.steps.after(key) : null;
    this.#say(text);
    if (hasLeft) this.list.rows = this.list.rows.filter(one => requestKey(one) !== key);
    this.app.notify(isOpen && next ? `${text}. Next: ${next.title}` : text);
    if (isOpen && hasLeft && next) void this.openRow(next, true);
    else if (isOpen && hasLeft) this.close();
    else if (isOpen) this.pane.setMode(null);
    await this.quiet(this.load("passive"));
  }

  #say(text) {
    clearTimeout(this.#timers.receipt);
    this.receipt = text;
    this.#timers.receipt = setTimeout(() => { this.receipt = null; this.draw(); }, receiptTime);
  }

  openTicket(project, id) {
    if (this.host.can("open_ticket")) return this.host.ask("open_ticket", {project_id: project, task_id: id}).catch(() => {});
    return this.ports.openTicket?.(project, id);
  }

  /** The app tells the draft of the open request, or which requests have saved text. */
  #told(told) {
    if (Array.isArray(told?.drafts)) this.drafted = new Set(told.drafts.map(({project_id, request_id: id}) => requestKey({project_id, id})));
    this.pane.takeDraft(told);
    this.draw();
  }

  draw() {
    redraw(ui.toolbar, toolbarNodes(this), this.#how);
    settleFields(ui.toolbar);
    redraw(this.rows, listNodes(this), this.#how);
    this.#near?.disconnect();
    const more = this.rows.querySelector("[data-key='list:more']");
    if (more) this.#near?.observe(more);
    this.drawRequest();
    this.place.tell();
  }

  drawRequest() {
    const {pane} = this;
    if (!pane.row) {
      ui.detailHeading.textContent = "Request";
      releaseMedia(ui.detailBody);
      ui.detailBody.replaceChildren();
    } else {
      ui.detailHeading.textContent = pane.summary.title || "Request";
      redraw(ui.detailBody, requestNodes(pane), this.#how);
      settleFields(ui.detailBody);
      pane.commands.bindMenu(ui.detailBody);
    }
    ui.shell.dataset.request = pane.row ? "open" : this.segment === "tickets" ? "never" : "none";
    this.#nameOnce();
  }

  /** Draws one question, or with null none, and the buttons again, and nothing else of the form. */
  drawQuestion(id) {
    const {pane} = this, parts = [...ui.detailBody.querySelectorAll("[data-item]")], node = parts.find(one => one.dataset.item === `question:${id}`), bar = parts.find(one => one.dataset.item === "bar"), nodes = node && questionParts(pane, id);
    if (nodes) {
      redraw(node, nodes, this.#how);
      settleFields(node);
    }
    if (!bar) return;
    redraw(bar, [...pane.commands.answerBar().childNodes], this.#how);
    pane.commands.bindMenu(ui.detailBody);
  }

  /** The title stands on the strip of the app and in its row. The request has it too only when the row had to cut it, or in the narrow layout. */
  #nameOnce() {
    const title = this.rows.querySelector("[aria-current] .ask-title"), isCut = !title || title.scrollHeight > title.clientHeight + 1;
    if (this.host.hasStrip && !isCut) ui.detailHeading.dataset.isQuiet = "";
    else delete ui.detailHeading.dataset.isQuiet;
  }
}
