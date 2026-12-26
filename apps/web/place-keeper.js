/* What the owner looks at on the Media review page stays where it is: when the list is drawn again, and also when a desktop app has to build the whole
 * page again because its connection dropped. For that the page tells the app its place, and the next page gets the note back (media-host.js). */
import {ui} from "./layout.js";
import {desktop, noteBytes} from "./media-host.js";

/** The note names so many items of the screen. When the first one left the list, the next one counts. */
const anchorCount = 4;
/** The page tells its place when a scroll has rested for so many milliseconds. */
const restTime = 120;
const ownMoves = ["wheel", "touchmove", "pointerdown", "keydown"];
const encoder = new TextEncoder();
const part = item => ui.list.querySelector(`:is(.card, tr)[data-item="${CSS.escape(item)}"]`);

export class PlaceKeeper {
  /** The part that scrolls since the last drawing. */
  scroller = null;
  #before = [];
  #held = null;
  #pinned = null;
  #seen = [];
  #told = null;
  #rest = null;
  #sizes = typeof ResizeObserver === "function" ? new ResizeObserver(() => { if (this.#held) this.#pin(this.#held); }) : null;

  constructor(rounds) { this.rounds = rounds; }

  /** Only a desktop app builds the page again behind the owner's back. A browser needs no note. */
  observe() {
    if (!desktop().can("place")) return;
    for (const type of ownMoves) window.addEventListener(type, () => this.release(), {capture: true, passive: true});
    document.addEventListener("scroll", ({target}) => { if (target === document || target === ui.main) this.#scrolled(); }, {capture: true, passive: true});
  }

  /** The part that scrolls: the pane, or in the narrow layout the window. */
  #scrollPart() { return getComputedStyle(ui.main).overflowY === "visible" ? document.scrollingElement : ui.main; }

  /** Another layout scrolls another part. While a place is held, it counts there too. */
  get isLost() { return !this.#held && this.#scrollPart() !== this.scroller; }

  /** The items on the screen with their places. The current one counts first. */
  #onScreen() {
    const head = ui.toolbar.parentNode.getBoundingClientRect().bottom, parts = [...ui.list.querySelectorAll(":is(.card, tr)[data-item]")];
    const shown = parts.map(node => ({item: node.dataset.item, box: node.getBoundingClientRect()})).filter(({box}) => box.bottom > head && box.top < window.innerHeight).map(({item, box}) => ({item, top: box.top}));
    return shown.sort((a, b) => Number(b.item === this.rounds.currentId) - Number(a.item === this.rounds.currentId));
  }

  /** Before a new drawing. */
  look() { this.#before = this.#onScreen(); }

  /** After a new drawing. */
  drawn() { this.scroller = this.#scrollPart(); }

  /** What the owner looks at stays where it is, also when items above it come or go. When it left the list itself, the next one on the screen counts. */
  stay() { this.#pin(this.#held ?? this.#before); }

  #pin(anchors) {
    if (!ui.list.getClientRects().length) return; // The details cover the list.
    for (const {item, top} of anchors) {
      const now = part(item)?.getBoundingClientRect().top;
      if (now === undefined) continue;
      this.scroller.scrollTop += now - top;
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
    this.#held = anchors.length ? anchors : null;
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
    const {rounds} = this, {roundId: round, currentId: item, view, options, setAside, group, header, visit} = rounds;
    if (!desktop().can("place") || visit || header?.summary.id !== round) return;
    if (ui.list.getClientRects().length) this.#seen = (this.#held ?? this.#onScreen()).slice(0, anchorCount);
    const place = JSON.stringify({round, item, view, options, setAside, group, anchors: this.#seen});
    if (place === this.#told || encoder.encode(place).byteLength > noteBytes) return;
    this.#told = place;
    desktop().request("place", {project_id: rounds.project, place}).catch(() => { this.#told = null; });
  }

  clear() {
    clearTimeout(this.#rest);
    this.release();
    Object.assign(this, {scroller: null});
    this.#before = this.#seen = [];
    this.#told = null;
  }
}
