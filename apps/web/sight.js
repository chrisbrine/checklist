/* Which take the owner is looking at (CL-1023). The strip of a desktop app stands beside the page and decides the current item, so the current item
 * has to be the one on the screen. Two things keep it so, and neither needs the other:
 * 1. When a scroll of the owner rests, the take that they look at becomes the current one. That never scrolls the page.
 * 2. The page tells the app whether the current take is on the screen. Without that the strip decides nothing.
 * The take that shows the most of its pictures counts. Of several whole ones it is the one nearest to the middle of the window. */
import {ui} from "./layout.js";
import {desktop} from "./media-host.js";
import {itemOf, partOf, parts, viewOf} from "./place-keeper.js";
import {least, lineOf, lookedAt, shareOf} from "./sight-rule.js";

/** A scroll rests after so many milliseconds without a step. */
const restTime = 150;
/** A scroll while the page changes its height is the owner's only so soon after their own input, in milliseconds. */
const inputTime = 1_000;

export class Sight {
  /** Where the page itself stopped last. Any other place is a scroll of the owner. */
  #own = null;
  /** How much of the current take was in view when it was chosen. */
  #share = 0;
  #item = null;
  #isStirred = false;
  #isPressed = false;
  #input = -Infinity;
  #timer = null;
  #told = null;
  /** The last question to the app. A scroll after it makes the answer old. */
  #question = null;

  constructor(page) { this.page = page; }

  observe() {
    if (!desktop().can("sight")) return;
    const listen = (type, work) => window.addEventListener(type, work, {capture: true, passive: true});
    document.addEventListener("scroll", ({target}) => { if (target === document || target === ui.main) this.#scrolled(); }, {capture: true, passive: true});
    for (const type of ["wheel", "touchmove", "keydown"]) listen(type, () => this.#moved());
    listen("pointerdown", event => this.#pressed(event));
    for (const type of ["pointerup", "pointercancel"]) listen(type, () => { this.#isPressed = false; });
    // Some engines never report the end of a press on a scroll bar.
    listen("pointermove", ({buttons}) => { if (!buttons) this.#isPressed = false; });
    window.addEventListener("checklistSight", ({detail}) => (detail === "show" ? this.page.show() : this.look(true)));
    if (typeof ResizeObserver === "function") for (const node of [ui.list, ui.main]) new ResizeObserver(() => this.resized()).observe(node);
  }

  get #isOn() {
    const {isShown, rounds} = this.page;
    return desktop().can("sight") && isShown && !rounds.isSearching && Boolean(rounds.header);
  }

  #pressed({target, clientX}) {
    this.#input = performance.now();
    this.#isPressed = (target !== ui.main && target !== document.documentElement) || clientX < target.clientWidth;
  }

  #moved() {
    this.#input = performance.now();
    this.#wait();
  }

  #wait() {
    clearTimeout(this.#timer);
    this.#timer = setTimeout(() => this.#rested(), restTime);
  }

  #place() {
    const {scrollTop, scrollHeight, clientHeight} = this.page.place.scrollPart();
    return {top: scrollTop, size: `${scrollHeight}:${clientHeight}`};
  }

  /** A step of a scroll. A page that gets another height can be moved by the browser itself. */
  #scrolled() {
    if (!this.#isOn) return;
    const {top, size} = this.#place(), isSame = size === this.#own?.size;
    this.#wait();
    if (this.#own && Math.abs(top - this.#own.top) <= 1) return;
    if (!isSame && performance.now() - this.#input > inputTime) return;
    this.#isStirred = true;
    this.#question = null;
    this.page.place.leave();
    this.#tell("moving");
  }

  /** Pictures got their height, or the strip of the app changed its own. What the owner looks at stays where it is. */
  resized() {
    if (!this.#isOn) return;
    this.page.place.regain();
    this.settled();
  }

  /** The page brought a take into view. A scroll before that has nothing to say any more. */
  arrived() {
    this.#isStirred = false;
    this.#question = null;
  }

  /** The page stopped here by itself: it was drawn, or its height changed. */
  settled() {
    if (!this.#isOn) return;
    const {currentId} = this.page.rounds;
    if (currentId !== this.#item) this.arrived();
    this.#item = currentId;
    if (!this.#isStirred) {
      this.#share = this.#shareNow();
      this.#stay();
    }
    this.look();
  }

  #stay() {
    this.#own = this.#place();
    this.page.place.keep();
  }

  /** Tells the app how it is now. The app asks for that after each input that it sees. */
  look(isAsked = false) {
    if (isAsked) this.#told = null;
    if (!this.#isOn) return;
    this.#tell(this.#isStirred ? "moving" : this.#state());
  }

  /** The current take is on the screen: in the list with a third of its pictures or more, or alone in Details. */
  #state() {
    const {app: {detail: {view}}, isCovered, rounds} = this.page;
    if (isCovered) return view?.kind === "item" && view.id === rounds.currentId ? "shown" : "away";
    return this.#shareNow() >= least ? "shown" : "away";
  }

  #shareNow() {
    const {rounds, isCovered} = this.page, node = isCovered ? null : partOf(rounds.currentId);
    return node ? shareOf(boxOf(node), viewOf()) : 0;
  }

  /** The rest of a scroll. While the owner holds a button down, or has a menu, a dialog or Details open, nothing is chosen for them. */
  #rested() {
    if (!this.#isOn) return;
    if (this.#isPressed) return this.#wait();
    const {rounds} = this.page, next = this.#isStirred && !this.#isBusy() ? this.#next() : null;
    this.#isStirred = false;
    this.#stay();
    if (rounds.lookedAt === rounds.currentId) this.#share = this.#shareNow();
    if (next && next !== rounds.currentId) return void this.#follow(next);
    this.look();
  }

  #isBusy() {
    const {isCovered, keys, rounds} = this.page;
    return isCovered || keys.hasOverlay || Boolean(rounds.visit) || rounds.header.summary.id !== rounds.roundId;
  }

  /** What the owner chose stays while a scroll hides no more of it than there was to see. */
  #next() {
    const {rounds, place} = this.page, {currentId} = rounds, share = this.#shareNow();
    if (rounds.lookedAt !== currentId && share > 0 && share >= this.#share - .02) return currentId;
    rounds.lookedAt = currentId;
    const view = viewOf(), takes = parts().map(node => ({item: itemOf(node), ...boxOf(node)})).filter(({item}) => item);
    return lookedAt(takes, view, lineOf(place.scrollPart(), view), currentId);
  }

  /** The app can say no while the owner writes a note there, and later while it sends a decision. */
  async #follow(item) {
    const {rounds} = this.page, question = this.#question = {}, answer = await this.#send(this.#state(), item);
    if (this.#question !== question || !this.#isOn) return;
    this.#question = null;
    if (answer?.follow === "yes") return rounds.follow(item);
    this.look(true);
    if (answer?.follow !== "later") return;
    this.#isStirred = true;
    this.#wait();
  }

  #tell(state) {
    const {current} = this.page.rounds, words = current && [current.round_id, current.id, current.target_id, state].join("\n");
    if (words === this.#told) return;
    this.#told = words;
    if (current) void this.#send(state);
  }

  async #send(state, next = null) {
    const {current} = this.page.rounds;
    if (!current) return next ? {follow: "yes"} : null;
    const {project_id, round_id, id: item_id, target_id} = current;
    try { return await desktop().request("sight", {project_id, round_id, item_id, target_id, state, next}); }
    catch {
      this.#told = null;
      return null;
    }
  }

  clear() {
    clearTimeout(this.#timer);
    this.#own = this.#told = this.#question = this.#item = null;
    this.#isStirred = this.#isPressed = false;
  }
}

/** What there is to judge of an item: its pictures, sounds and texts. The words beside them do not count. */
function boxOf(node) {
  const {top, bottom, left} = (node.querySelector(".body > .main") ?? node).getBoundingClientRect();
  return {top, bottom, left};
}
