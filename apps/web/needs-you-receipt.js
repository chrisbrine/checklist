/* What was recorded last, for some seconds. It names the request, because the page can already show the next one. While the request itself still stands there, its title is
 * not said again. */
import {el} from "./dom.js";
import {glyph} from "./glyphs.js";
import {receiptText} from "./needs-you-model.js";
import {requestKey} from "./needs-you-reads.js";

const restTime = 8_000;

export class Receipt {
  #told = null;
  #timer = null;
  /** What will be told about the commands that are still on their way. */
  #expected = new Set();

  constructor(page) { this.page = page; }

  /** A command is on its way. What its receipt will say about the request can be taken away until the outcome is there. `told` is {row, action, title, missing}. */
  expect(told) {
    this.#expected.add(told);
    return told;
  }

  /** The command has an outcome. */
  settle(told) { this.#expected.delete(told); }

  say(told) {
    this.clear();
    this.#told = told;
    this.#timer = setTimeout(() => { this.clear(); this.page.draw(); }, restTime);
  }

  clear() {
    clearTimeout(this.#timer);
    this.#told = null;
  }

  /** The reader may not see the requests of a project any more. A receipt that names one goes, and one that is still to come names nothing. */
  keep(isKept) {
    for (const told of this.#expected) if (!isKept(told.row.project_id)) Object.assign(told, {title: "", missing: []});
    if (this.#told?.title && !isKept(this.#told.row.project_id)) this.clear();
  }

  get text() { return this.#told && receiptText(this.#told, this.page.pane.key === requestKey(this.#told.row)); }

  node() {
    const {text} = this;
    return text && el("p", {className: "ask-receipt", data: {item: "receipt"}}, glyph("accept"), el("span", {text}));
  }
}
