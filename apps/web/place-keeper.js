/* What the owner looks at on the Media review page stays where it is: when the list is drawn again, and also when a desktop app has to build the whole
 * page again because its connection dropped. For that the page tells the app its place, and the next page gets the note back (place-note.js). */
import {ui} from "./layout.js";
import {desktop} from "./media-host.js";
import {anchorCount, noteOf} from "./place-note.js";
import {mainOverflowY, onListScroll} from "./web-helpers.js";

/** The page tells its place when a scroll has rested for so many milliseconds. */
const restTime = 120;
const ownMoves = ["wheel", "touchmove", "pointerdown", "keydown"];
/** The parts with a place of their own: the items of the cards and of the table, and the eight directions, whatever take one shows. */
export const parts = () => [...ui.list.querySelectorAll(":is(.card, tr)[data-item], .cell[data-place]")];
export const itemOf = node => node.dataset.item ?? node.querySelector(".cell-press")?.dataset.item ?? null;
/** The version of the take that stands in this part, or in Details: the one that is drawn there, also when a newer one is known already. */
export const versionOf = node => node.dataset.version ?? node.querySelector("[data-version]")?.dataset.version ?? null;
/** The part that shows an item, or with `version` only one that shows this version of it. */
export const partOf = (item, version = null) => parts().find(node => itemOf(node) === item && (version === null || versionOf(node) === version)) ?? null;
/** The part of the window that shows items. In the narrow layout the head leaves the window too. */
export const viewOf = () => ({top: Math.max(0, ui.toolbar.parentNode.getBoundingClientRect().bottom), bottom: Math.min(window.innerHeight, ui.main.getBoundingClientRect().bottom)});
const nameOf = ({dataset: {item, place}}) => (place ? {place} : {item});
const find = ({item, place}) => ui.list.querySelector(place ? `.cell[data-place="${place}"]` : `:is(.card, tr)[data-item="${CSS.escape(item)}"]`);

export class PlaceKeeper {
  /** The part that scrolls since the last drawing. */
  scroller = null;
  #before = [];
  #held = null;
  /** Where the owner rested last, for an app that asks what is on the screen. */
  #kept = null;
  #pinned = null;
  #seen = [];
  #told = null;
  #rest = null;
  #observed = false;
  #sizes = typeof ResizeObserver === "function" ? new ResizeObserver(() => { if (this.#held) this.#pin(this.#held); }) : null;

  constructor(rounds) { this.rounds = rounds; }

  /** Only a desktop app builds the page again behind the owner's back. A browser needs no note. */
  observe() {
    if (this.#observed || !desktop().can("place")) return;
    this.#observed = true;
    for (const type of ownMoves) window.addEventListener(type, () => this.release(), {capture: true, passive: true});
    onListScroll(() => this.#scrolled());
  }

  /** The part that scrolls: the pane, or in the narrow layout the window. */
  scrollPart() { return mainOverflowY(ui.main) === "visible" ? document.scrollingElement : ui.main; }

  /** Another layout scrolls another part. While a place is held, it counts there too. */
  get isLost() { return !this.#held && this.scrollPart() !== this.scroller; }

  /** The parts on the screen with their places. That of the current item counts first. */
  #onScreen() {
    const {currentId} = this.rounds, {top} = viewOf();
    const shown = parts().map(node => ({node, box: node.getBoundingClientRect()})).filter(({box}) => box.bottom > top && box.top < window.innerHeight);
    const isCurrent = ({node}) => Number(itemOf(node) === currentId);
    return shown.sort((a, b) => isCurrent(b) - isCurrent(a)).map(({node, box}) => ({...nameOf(node), top: box.top}));
  }

  /** Before a new drawing. */
  look() { this.#before = this.#isKept ? this.#kept.anchors : this.#onScreen(); }

  /** After a new drawing. */
  drawn() { this.scroller = this.scrollPart(); }

  /** The owner rests here. While they do not scroll, a page that changes its height does not move what they look at. */
  keep() { this.#kept = this.#held ? null : {anchors: this.#onScreen(), scrollTop: this.scrollPart().scrollTop}; }
  leave() { this.#kept = null; }
  /** False after a scroll, also one of a browser that already moved the page along. */
  get #isKept() { return Boolean(this.#kept) && this.scroller === this.scrollPart() && Math.abs(this.scroller.scrollTop - this.#kept.scrollTop) <= 1; }
  regain() { if (!this.#held && this.#isKept) this.#pin(this.#kept.anchors); }

  /** What the owner looks at stays where it is, also when items above it come or go. When it left the list itself, the next one on the screen counts. */
  stay() { this.#pin(this.#held ?? this.#before); }

  #pin(anchors) {
    if (!ui.list.getClientRects().length) return; // The details cover the list.
    for (const anchor of anchors) {
      const node = find(anchor);
      if (!node) continue;
      const target = this.scroller.scrollTop + node.getBoundingClientRect().top - anchor.top;
      // A shorter heading can put the first card above its saved position even at scroll zero.
      if (this.#held && target < -1 && anchor.top < window.innerHeight && node.matches(".cards > .card:first-child")) {
        const margin = parseFloat(getComputedStyle(node).marginTop);
        node.style.marginTop = (margin - target) + "px";
      }
      this.scroller.scrollTop = Math.max(0, target);
      break;
    }
    this.#pinned = this.#measures();
  }

  #measures() {
    const {scrollTop, scrollHeight, clientHeight} = this.scroller;
    return {scrollTop, size: `${scrollHeight}:${clientHeight}`};
  }

  /** The place of the page before this one. Pictures get their height when they are there, and the strip of the app comes a moment later. So the place is
   * held through each change of the sizes, until the owner moves. */
  hold(anchors) {
    const here = anchors.filter(find);
    this.#held = here.length ? here : null;
    for (const node of [ui.list, ui.toolbar.parentNode]) this.#sizes?.observe(node);
  }

  release() {
    this.#held = null;
    this.#sizes?.disconnect();
  }

  /** A scroll that is neither the page's own nor the end of a shorter list is the owner's, whatever caused it. */
  #scrolled() {
    if (this.#held && this.scroller) {
      const {scrollTop, size} = this.#measures();
      if (size === this.#pinned?.size && Math.abs(scrollTop - this.#pinned.scrollTop) > 1) this.release();
    }
    clearTimeout(this.#rest);
    this.#rest = setTimeout(() => this.tell(), restTime);
  }

  /** Tells the app where the owner is. While a round still opens, or when none could be read, the note before stays. */
  tell() {
    const {rounds} = this, {roundId, header, visit} = rounds;
    if (!desktop().can("place") || visit || header?.summary.id !== roundId) return;
    if (ui.list.getClientRects().length) this.#seen = (this.#held ?? this.#onScreen()).slice(0, anchorCount);
    const place = noteOf(rounds, this.#seen);
    if (place === this.#told) return;
    this.#told = place;
    desktop().request("place", {project_id: rounds.project, place}).catch(() => { this.#told = null; });
  }

  clear() {
    clearTimeout(this.#rest);
    this.release();
    this.leave();
    Object.assign(this, {scroller: null});
    this.#before = this.#seen = [];
    this.#told = null;
  }
}
