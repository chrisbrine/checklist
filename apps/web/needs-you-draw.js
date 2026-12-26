/* Draws the Needs You page. What the page writes into the window goes through here, and nothing of it does once another page has the window: a read, a picture, a clock or an
 * answer of the app can end at any time. */
import {releaseMedia} from "./dom.js";
import {ui} from "./layout.js";
import {settleFields} from "./needs-you-fields.js";
import {questionParts} from "./needs-you-form.js";
import {listNodes, toolbarNodes} from "./needs-you-list.js";
import {requestNodes} from "./needs-you-request.js";
import {redraw} from "./workspace-agents-place.js";

export class PageDrawing {
  /** Whether the page has the window. */
  isOn = false;
  #near = null;
  #how;

  constructor(page) {
    this.page = page;
    this.#how = {isPassive: true, announce: text => page.app.notify(text)};
  }

  /** From now on the page has the window. The next rows come before the owner reaches the end of the list. */
  start() {
    const {page} = this;
    this.isOn = true;
    this.#near ??= new IntersectionObserver(seen => {
      const list = page.segment === "tickets" ? page.tickets : page.list;
      if (seen.some(one => one.isIntersecting) && list.next && !list.isLoading && !list.error) void page.more();
    }, {rootMargin: "300px"});
  }

  stop() {
    this.isOn = false;
    this.#near?.disconnect();
    this.#near = null;
  }

  /** What the app may ask of the page, as long as the page is there. */
  guarded(acts) { return Object.fromEntries(Object.entries(acts).map(([name, act]) => [name, (...given) => (this.isOn ? act(...given) : null)])); }

  all() {
    if (!this.isOn) return;
    this.list();
    this.request();
    this.page.place.tell();
  }

  list() {
    if (!this.isOn) return;
    const {page} = this;
    redraw(ui.toolbar, toolbarNodes(page), this.#how);
    settleFields(ui.toolbar);
    redraw(page.rows, listNodes(page), this.#how);
    this.#near.disconnect();
    const more = page.rows.querySelector("[data-key='list:more']");
    if (more) this.#near.observe(more);
  }

  request() {
    if (!this.isOn) return;
    const {pane, segment} = this.page;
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
    ui.shell.dataset.request = pane.row ? "open" : segment === "tickets" ? "never" : "none";
    this.#nameOnce();
  }

  /** Draws one question, or with null none, and the buttons again, and nothing else of the form. */
  question(id) {
    if (!this.isOn) return;
    const {pane} = this.page, parts = [...ui.detailBody.querySelectorAll("[data-item]")], node = parts.find(one => one.dataset.item === `question:${id}`), bar = parts.find(one => one.dataset.item === "bar"), nodes = node && questionParts(pane, id);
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
    const {rows, host} = this.page, title = rows.querySelector("[aria-current] .ask-title"), isCut = !title || title.scrollHeight > title.clientHeight + 1;
    if (host.hasStrip && !isCut) ui.detailHeading.dataset.isQuiet = "";
    else delete ui.detailHeading.dataset.isQuiet;
  }
}
