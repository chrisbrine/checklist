/* The ways from one request to another: the next one, and where an alert, the sidebar, `move` or `select` of a desktop app leads. */
import {ui} from "./layout.js";
import {requestKey} from "./needs-you-reads.js";

export class PageSteps {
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
   * request it brings the newest form.
   */
  select({segment = "requests", project_id: project, request_id: id, opens = true}) {
    const {page} = this, row = {project_id: project, id, title: "", status: null}, key = requestKey(row);
    this.parked = null;
    if (segment === "tickets" || !opens) return this.#lead(segment, key);
    page.segment = "requests";
    if (page.pane.key === key) return page.pane.newer ? page.pane.showNewer() : page.quiet(page.load("passive"));
    return page.openRow(this.#rows[this.#place(key)] ?? row, true);
  }

  #lead(segment, key) {
    const {page} = this;
    if (page.pane.row) page.close();
    page.show(segment);
    const row = [...page.rows.querySelectorAll(".ask-row")].find(node => node.dataset.key === key);
    (row ?? ui.mainHeading).focus();
  }
}
