/* The ways from one request to another: the next one, and where an alert, the sidebar, `move` or `select` of a desktop app leads. */
import {ui} from "./layout.js";
import {requestKey} from "./needs-you-reads.js";
import {isGone} from "./workspace-agents-reads.js";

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

  get #rows() { return this.page.list.rows; }
  #place(key) { return this.#rows.findIndex(row => requestKey(row) === key); }

  /** The request below this one, or at the end of the list the one above it. */
  after(key) { return this.#rows[this.#place(key) + 1] ?? this.#rows.filter(row => requestKey(row) !== key).at(-1) ?? null; }

  get hasNext() { return this.after(this.page.pane.key) !== null; }
  next() { return this.page.open(requestKey(this.after(this.page.pane.key))); }

  /** The next or the previous request of the list. */
  move(step) {
    const at = this.#place(this.page.pane.key), row = this.#rows[at < 0 ? 0 : at + step];
    return row ? this.page.open(requestKey(row)) : null;
  }

  /**
   * {segment: "tickets"} leads to the tickets, {project_id, request_id} opens a request, and with `opens: false` the page moves to its row and opens nothing. For the open
   * request it brings the newest form. On the way to a request the search and the project are set aside, and so is a state that could hide it.
   */
  select({segment = "requests", project_id: project, request_id: id, opens = true}) {
    const {page} = this, row = {project_id: project, id, title: "", status: null}, key = requestKey(row), known = this.#rows[this.#place(key)] ?? row;
    this.#turn += 1;
    this.parked = null;
    if (segment === "tickets") return this.#show(segment);
    if (!opens) return this.#lead(known, key);
    page.segment = "requests";
    const isOpen = page.pane.key === key, read = isOpen ? null : page.openRow(known, true);
    void page.setAside(); // After the focus has moved, so that nobody hears that a row went away.
    if (!isOpen) return read;
    return page.pane.newer ? page.pane.showNewer() : page.quiet(page.load("passive"));
  }

  /** Shows one of the two views, without a request. */
  #show(segment) {
    const {page} = this;
    if (page.pane.row) page.close();
    page.show(segment);
    ui.mainHeading.focus();
  }

  #node(key) { return [...this.page.rows.querySelectorAll(".ask-row")].find(node => node.dataset.key === key); }

  /** The state of a request that is not among the rows, or null when the reader has no such request. */
  async #stateOf(row) {
    if (!this.page.maySee(row.project_id)) return null;
    try { return (await this.page.pane.reader.read({project: row.project_id, id: row.id})).summary.status; } catch (error) { return isGone(error) ? null : "unknown"; }
  }

  /** Goes to the row of a request, wherever it is in the list, and opens nothing. The focus stays with the owner when they went on meanwhile. */
  async #lead(row, key) {
    const {page} = this, turn = this.#turn;
    this.#show("requests");
    const here = document.activeElement, isMine = () => turn === this.#turn && page.segment === "requests" && document.activeElement === here, first = page.setAside(page.filter.status);
    const status = listFor(row.status ?? await this.#stateOf(row), page.filter.status);
    if (!isMine()) return;
    const read = page.setAside(status ?? undefined) ?? first;
    if (status) await this.#reach(key, read, isMine);
  }

  /** Reads the list as far as the row, and moves there. */
  async #reach(key, read, isMine) {
    const {page} = this, {list} = page, isStill = () => isMine() && page.list === list;
    if (!this.#node(key)) await (read ?? page.quiet(page.load("passive")));
    while (isStill() && !this.#node(key) && list.next && !list.error) await page.more();
    const row = this.#node(key);
    if (!row || !isStill()) return;
    row.focus({preventScroll: true});
    row.scrollIntoView({block: "nearest"});
  }
}
