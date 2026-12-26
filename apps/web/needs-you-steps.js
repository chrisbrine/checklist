/* The ways from one request to another: the next one, and where an alert, the sidebar, `move` or `select` of a desktop app leads. */
import {ui} from "./layout.js";
import {requestKey} from "./needs-you-reads.js";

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
   * request it brings the newest form. On the way to a request the search and the filters are set aside, because they could hide it.
   */
  select({segment = "requests", project_id: project, request_id: id, opens = true}) {
    const {page} = this, row = {project_id: project, id, title: "", status: null}, key = requestKey(row), known = this.#rows[this.#place(key)] ?? row;
    this.#turn += 1;
    this.parked = null;
    if (segment === "tickets") return this.#show(segment);
    const read = page.setAside();
    if (!opens) return this.#lead(key, read);
    page.segment = "requests";
    if (page.pane.key !== key) return page.openRow(known, true);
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

  /** Goes to the row of a request, wherever it is in the list. The focus stays with the owner when they went on meanwhile. */
  async #lead(key, read) {
    const {page} = this, turn = this.#turn;
    this.#show("requests");
    const {list} = page, here = document.activeElement, isStill = () => turn === this.#turn && page.list === list && page.segment === "requests" && document.activeElement === here;
    if (!this.#node(key)) await (read ?? page.quiet(page.load("passive")));
    while (isStill() && !this.#node(key) && list.next && !list.error) await page.more();
    const row = this.#node(key);
    if (!row || !isStill()) return;
    row.focus({preventScroll: true});
    row.scrollIntoView({block: "nearest"});
  }
}
