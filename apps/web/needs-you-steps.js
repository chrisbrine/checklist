/* The ways from one request to another: the next one, and where an alert, the sidebar, `move` or `select` of a desktop app leads. */
import {ui} from "./layout.js";
import {requestKey} from "./needs-you-reads.js";
import {utf8Bytes} from "./web-helpers.js";
import {isGone} from "./workspace-agents-reads.js";

const typing = "input:not([type=radio], [type=checkbox]), textarea, select, [contenteditable]";

/** Which list has a request in this state: the one that is shown when it can, else the open ones, else all. A canceled request and one that is gone stand in none. */
function listFor(state, shown) {
  if (state === null || state === "canceled") return null;
  if (shown === "all" || shown === state) return shown;
  return state === "open" ? "open" : "all";
}

export class PageSteps {
  /** Counts the places that the app led to, so that a slow way there does not end in the middle of a newer one. */
  #turn = 0;
  /** The request that was open when the tickets took its place. */
  parked = null;

  constructor(page) { this.page = page; }

  /** The page was left, or begins again. No way that is still under way goes on. */
  reset() {
    this.#turn += 1;
    this.parked = null;
  }

  get #rows() { return this.page.list.rows; }
  #place(key) { return this.#rows.findIndex(row => requestKey(row) === key); }

  /** The request below this one, or at the end of the list the one above it. */
  after(key) { return this.#rows[this.#place(key) + 1] ?? this.#rows.filter(row => requestKey(row) !== key).at(-1) ?? null; }

  get hasNext() { return this.after(this.page.pane.key) !== null; }
  next() { return this.page.open(requestKey(this.after(this.page.pane.key))); }

  /** Whether the owner is typing in a field that remains visible beside the open request. */
  keepsFocus() {
    const active = document.activeElement;
    if (!active?.closest?.(typing)) return false;
    const detail = document.getElementById("detail");
    return !detail?.contains(active) && detail?.checkVisibility?.() !== false;
  }

  /** The next or the previous request of the list. */
  move(step) {
    const at = this.#place(this.page.pane.key), row = this.#rows[at < 0 ? 0 : at + step];
    return row ? this.page.open(requestKey(row), !this.keepsFocus()) : null;
  }

  /**
   * {segment: "tickets"} leads to the tickets, {project_id, request_id} opens a request, and with `opens: false` the page moves to its row and opens nothing. For the open
   * request it brings the newest form. On the way to a request the search and the project are set aside, and so is a state that could hide it.
   */
  select({segment = "requests", project_id: project, request_id: id, opens = true, query = ""}) {
    const {page} = this, row = {project_id: project, id, title: "", status: null}, key = requestKey(row), known = this.#rows[this.#place(key)] ?? row;
    this.reset();
    if (segment === "tickets") return this.#show(segment);
    if (segment === "requests" && opens === false && id === undefined) return this.#list(project, query);
    return opens ? this.#open(known, key) : this.#lead(known, key);
  }

  #list(project, query) {
    if (project !== undefined && !this.page.maySee(project)) return;
    if (typeof query !== "string" || query.includes("\0") || utf8Bytes(query) > 4000) return;
    this.#show("requests");
    return this.page.showList(project ?? "", query);
  }

  /** The focus goes to the request before the list changes. Somebody who is in that request already stays where they are. */
  #open(row, key) {
    const {page} = this, isOpen = page.pane.key === key;
    page.leaveRows();
    page.segment = "requests";
    const read = isOpen ? null : page.openRow(row, true);
    if (isOpen && !document.getElementById("detail").contains(document.activeElement)) page.reveal(true);
    void page.setAside();
    if (!isOpen) return read;
    return page.pane.newer ? page.pane.showNewer() : page.quiet(page.load("passive"));
  }

  /** Shows one of the two views, without a request. The heading gets the focus first, because a row or the search field under it can go away. */
  #show(segment) {
    const {page} = this;
    if (page.pane.row) page.close();
    ui.mainHeading.focus();
    page.show(segment);
  }

  #node(key) { return [...this.page.rows.querySelectorAll(".ask-row")].find(node => node.dataset.key === key); }

  /** The state of a request that is not among the rows, or null when the reader has no such request. */
  async #stateOf(row) {
    if (!this.page.maySee(row.project_id)) return null;
    try { return (await this.page.pane.reader.read({project: row.project_id, id: row.id})).summary.status; } catch (error) { return isGone(error) ? null : "unknown"; }
  }

  /** Goes to the row of a request, wherever it is in the list, and opens nothing. A request that changes meanwhile can stand in another list, so its state is asked for once
   * more. The focus stays with the owner when they went on. */
  async #lead(row, key) {
    const {page} = this, turn = this.#turn;
    this.#show("requests");
    const here = document.activeElement, isMine = () => turn === this.#turn && page.segment === "requests" && document.activeElement === here, first = page.setAside(page.filter.status);
    if (await this.#reach(key, row.status ?? await this.#stateOf(row), first, isMine)) return;
    await this.#reach(key, await this.#stateOf(row), null, isMine);
  }

  /** Shows the list that has a request in this state, and goes to its row there. `read` is what reads that list already. False when the whole list is without the row. */
  #reach(key, state, read, isMine) {
    if (!isMine()) return true;
    const {page} = this, status = listFor(state, page.filter.status), begun = page.setAside(status ?? undefined) ?? read;
    return status === null || this.#find(key, begun, isMine);
  }

  /** Reads the list as far as the row, and moves there. */
  async #find(key, begun, isMine) {
    const {page} = this, {list} = page, isStill = () => isMine() && page.list === list;
    if (!this.#node(key)) await (begun ?? page.quiet(page.load("passive")));
    while (isStill() && !this.#node(key) && list.next && !list.error) await page.more();
    const row = this.#node(key);
    if (!row || !isStill()) return !isStill() || Boolean(list.error);
    row.focus({preventScroll: true});
    row.scrollIntoView({block: "nearest"});
    return true;
  }
}
