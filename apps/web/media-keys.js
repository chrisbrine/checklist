/* Single keys of the Media review page. None of them decides: those belong to the desktop app's own strip. */
import {el} from "./dom.js";
import {views} from "./rounds.js";

const named = [["↓ ↑", "Next or previous item"], ["← → ↑ ↓", "Move by position in Directions"], ["Space", "Play or pause the current take"], ["P", "Play or pause all takes"],
  ["E", "Past approved examples"], ["D", "Quick details and ticket controls in Cards"], ["I", "Full details"], ["Return", "Closer look at the focused picture"], ["V", "Next view"], ["R", "Choose a round"], ["O", "Options"], ["?", "This list"]];

export const keyList = () => el("dl", {className: "keys"}, ...named.flatMap(([key, text]) => [el("dt", {}, el("kbd", {text: key})), el("dd", {text})]));

const typing = "input, textarea, select, [contenteditable]";
const pressing = "button, a, summary, audio, video, [role=toolbar], [popover]";
const compassSteps = {ArrowRight: [0, 1], ArrowLeft: [0, -1], ArrowDown: [1, 0], ArrowUp: [-1, 0]};

export class MediaKeys {
  constructor(page) {
    this.page = page;
    this.keys = {
      d: row => row && page.showQuick(row),
      p: () => page.playAll(), e: row => row && void page.rounds.details.toggleExamples(row), i: row => row && page.openDetails(row, null), v: () => this.#nextView(),
      r: () => page.menus.rounds.open(), o: () => page.menus.options.open(), "?": () => page.showKeys(), " ": row => row && page.app.deck.toggle(row.id),
    };
  }

  /** The keys of the page rest while somebody types, while a menu or a dialog is open, and when the reader turned them off. */
  #rests({target, defaultPrevented, repeat, metaKey, ctrlKey, altKey}) {
    const {rounds, isShown} = this.page;
    return !isShown || !rounds.header || !rounds.settings.hasKeys || defaultPrevented || repeat || metaKey || ctrlKey || altKey
      || Boolean(target.closest?.(typing)) || this.hasOverlay;
  }

  /** Whether a menu, Quick details or a dialog stands over the page. */
  get hasOverlay() { return this.page.quick.isOpen || this.hasMenu; }

  /** A menu or a dialog belongs to the whole page and stays until the owner closes it. Quick details belong to one take and go away with it (sight.js). */
  get hasMenu() {
    const {menus} = this.page;
    return menus.rounds.isOpen || menus.options.isOpen || Boolean(document.querySelector("dialog[open]"));
  }

  press(event) {
    if (this.#rests(event)) return;
    const {rounds} = this.page, isArrow = event.key in compassSteps, isBusy = Boolean(event.target.closest?.(pressing));
    if (event.key === " " && isBusy) return;
    if (isArrow && event.target.closest?.("[role=toolbar], audio, video")) return;
    const act = isArrow ? this.#arrow(event.key) : this.keys[event.key.toLowerCase()];
    if (!act) return;
    event.preventDefault();
    act(rounds.current);
  }

  #arrow(key) {
    const {rounds} = this.page;
    if (rounds.view === "directions") return () => rounds.moveOnCompass(...compassSteps[key]);
    return key === "ArrowDown" ? () => rounds.move(1) : key === "ArrowUp" ? () => rounds.move(-1) : null;
  }

  #nextView() {
    const {rounds} = this.page, all = views.filter(name => name !== "directions" || rounds.hasDirections);
    void rounds.show(all[(all.indexOf(rounds.view) + 1) % all.length]);
  }
}
