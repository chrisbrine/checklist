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

  constructor(page) { this.page = page; }

  /** `told` is {row, action, title, missing}. */
  say(told) {
    this.clear();
    this.#told = told;
    this.#timer = setTimeout(() => { this.clear(); this.page.draw(); }, restTime);
  }

  clear() {
    clearTimeout(this.#timer);
    this.#told = null;
  }

  /** Forgets a receipt of a project that the reader lost. */
  keep(isKept) { if (this.#told && !isKept(this.#told.row.project_id)) this.clear(); }

  get text() { return this.#told && receiptText(this.#told, this.page.pane.key === requestKey(this.#told.row)); }

  node() {
    const {text} = this;
    return text && el("p", {className: "ask-receipt", data: {item: "receipt"}}, glyph("accept"), el("span", {text}));
  }
}
