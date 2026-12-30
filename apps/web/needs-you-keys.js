/* The keys of the Needs You page. None of them sends by itself, except Ctrl or Command with Return in a browser, which is a press on the button below the form. */
import {button, el} from "./dom.js";
import {ui} from "./layout.js";
import {PageSettings} from "./media-options.js";
import {toggle} from "./workspace-agents-pieces.js";

const typing = "input:not([type=radio], [type=checkbox]), textarea, select, [contenteditable]";
const named = [["↓ ↑", "Next or previous request in the list"], ["Return", "Open the request"], ["Space", "Look at the focused file"], ["Esc", "Back to the list"]];
const single = {browser: [["/", "Search"], ["?", "This list"]], app: [["?", "This list"]]};

export class PageKeys {
  #settings = new PageSettings();
  #dialog = null;

  constructor(page) { this.page = page; }

  start() { document.addEventListener("keydown", this.#press); }

  stop() {
    document.removeEventListener("keydown", this.#press);
    this.#dialog?.close();
  }

  #press = event => {
    if (event.defaultPrevented || event.isComposing || document.querySelector("dialog[open], :popover-open")) return;
    const act = this.#actionOf(event);
    if (!act) return;
    event.preventDefault();
    act();
  };

  #actionOf(event) {
    const {key, target, metaKey, ctrlKey, altKey} = event, isTyping = Boolean(target.closest?.(typing));
    if (metaKey || ctrlKey || altKey) return key === "Enter" && !altKey ? this.#send(target) : null;
    if (key === "Escape") return this.#back(isTyping);
    return isTyping ? null : this.#plain(key, target);
  }

  /** The keys that rest while somebody types. */
  #plain(key, target) {
    if (key === " " && target.matches?.(".ask-look, [data-key^='look:']")) return () => target.click();
    if (key === "ArrowDown" || key === "ArrowUp") return this.#step(target, key === "ArrowDown" ? 1 : -1);
    return this.#settings.hasKeys ? this.#single(key) : null;
  }

  #single(key) {
    if (key === "?") return () => this.show();
    return key === "/" && !this.page.host.hasStrip ? () => this.find() : null;
  }

  #send(target) {
    const {pane, host} = this.page;
    return !host.hasStrip && ui.detailBody.contains(target) && pane.detail ? () => void pane.commands.send(pane.mode ?? "answer") : null;
  }

  /** First out of a question or a cancellation, then back to the row. In the narrow layout that closes the request. */
  #back(isTyping) {
    const {pane, page} = {pane: this.page.pane, page: this.page};
    if (pane.mode) return () => pane.setMode(null);
    if (isTyping || !pane.row) return null;
    const row = [...page.rows.querySelectorAll("[data-key]")].find(node => node.dataset.key === pane.key);
    return row?.checkVisibility() ? () => row.focus() : () => page.close();
  }

  #step(target, step) {
    const rows = [...this.page.rows.querySelectorAll(".ask-row")], at = rows.indexOf(target.closest?.(".ask-row"));
    return at < 0 || !rows[at + step] ? null : () => rows[at + step].focus();
  }

  /** Goes to the search field, also when the app asks for it. */
  find() {
    if (this.page.segment !== "requests") this.page.show("requests");
    if (!ui.main.checkVisibility()) this.page.close();
    ui.toolbar.querySelector(".ask-search")?.select();
  }

  /** The list of keys, with the one switch that turns the single ones off. */
  show() {
    const rows = [...named, ...single[this.page.host.hasStrip ? "app" : "browser"], ...(this.page.host.hasStrip ? [] : [["Ctrl Return", "Send the answer"]])];
    const flip = () => {
      this.#settings.set({hasKeys: !this.#settings.hasKeys});
      dialog.querySelector("[role=switch]").setAttribute("aria-checked", String(this.#settings.hasKeys));
    };
    const dialog = el("dialog", {className: "keys-help", attrs: {"aria-labelledby": "ask-keys"}, on: {close: () => dialog.remove()}}, el("h2", {text: "Keys", attrs: {id: "ask-keys"}}),
      el("dl", {className: "keys"}, ...rows.flatMap(([key, text]) => [el("dt", {}, el("kbd", {text: key})), el("dd", {text})])),
      el("div", {className: "ask-buttons"}, button("Close", () => dialog.close(), {data: {key: "keys:close"}}), toggle("keys:single", "Single-key shortcuts", this.#settings.hasKeys, flip)));
    this.#dialog = dialog;
    document.body.append(dialog);
    dialog.showModal();
  }
}
