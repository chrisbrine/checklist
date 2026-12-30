/* Owner shortcuts open the exact inspection form. No key submits a decision. */
import {quickChoice} from "./owner-media-card.js";
import {el} from "./dom.js";
import {views} from "./rounds.js";

const named = [["↓ ↑", "Next or previous item"], ["← → ↑ ↓", "Move by position in Directions"], ["Space", "Play or pause the current take"], ["P", "Play or pause all takes"],
  ["E", "Past approved examples"], ["D", "Quick details and ticket controls in Cards"], ["I", "Full details"], ["Return", "Closer look at the focused picture"], ["V", "Next view"], ["R", "Choose a round"], ["O", "Options"], ["?", "This list"]];

const ownerKeys = [["K / Ctrl or ⌘ Shift K", "Keep suggestion or accept"], ["F / Ctrl or ⌘ Shift F", "Flag for review"], ["1–9", "Pick a candidate"],
  ["A / C / L", "Accept, request changes or mark for a closer look"], ["S / N", "Next suggestion or write a note"],
  ["Ctrl or ⌘ Return", "Focus the review confirmation"]];
export const keyList = owner => el("dl", {className: "keys"}, ...named.concat(owner ? ownerKeys : []).flatMap(([key, text]) => [el("dt", {}, el("kbd", {text: key})), el("dd", {text})]));

const choices = {k: "keep", f: "flag", a: "accept", c: "changes", l: "flag", n: "note", s: "suggestions"};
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
  #rests({target, defaultPrevented, repeat, altKey, isComposing}) {
    const {rounds, isShown} = this.page;
    return !isShown || !rounds.header || !rounds.settings.hasKeys || defaultPrevented || repeat || isComposing || altKey
      || Boolean(target.closest?.(typing)) || this.hasOverlay;
  }

  /** Whether a menu, Quick details or a dialog stands over the page. */
  get hasOverlay() { return this.page.quick.isOpen || this.hasMenu; }

  /** A menu or a dialog belongs to the whole page and stays until the owner closes it. Quick details belong to one take and go away with it (sight.js). */
  get hasMenu() {
    const {menus} = this.page;
    return menus.rounds.isOpen || menus.options.isOpen || Boolean(document.querySelector("dialog[open]"));
  }

  #reserved(event, key) {
    return (event.metaKey || event.ctrlKey) && !(event.shiftKey && ["k", "f"].includes(key));
  }

  press(event) {
    if (this.#rests(event)) return;
    const key = event.key.toLowerCase();
    if (this.#reserved(event, key)) return;
    if (Object.hasOwn(choices, key) || /^[1-9]$/.test(key)) return this.#choice(event, key);
    const {rounds} = this.page, isArrow = event.key in compassSteps, isBusy = Boolean(event.target.closest?.(pressing));
    if (event.key === " " && isBusy) return;
    if (isArrow && event.target.closest?.("[role=toolbar], audio, video")) return;
    const act = isArrow ? this.#arrow(event.key) : this.keys[event.key.toLowerCase()];
    if (!act) return;
    event.preventDefault();
    act(rounds.current);
  }

  #choice(event, key) {
    const {rounds, isCovered} = this.page;
    if (isCovered || rounds.view !== "cards" || !rounds.current) return;
    const kind = choices[key] ?? Number(key);
    const card = event.target.closest?.(".card");
    if (card && card.dataset.item !== rounds.currentId) return;
    if (quickChoice(this.page.context(), rounds.current, kind)) event.preventDefault();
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
