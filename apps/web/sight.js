/* Which take the owner is looking at (CL-1023). The strip of a desktop app stands beside the page and decides the current item, so the current item
 * has to be the one on the screen. Two things keep it so, and neither needs the other:
 * 1. When a scroll of the owner rests, the take that they look at becomes the current one. That never scrolls the page.
 * 2. The page tells the app whether the current take is on the screen. Without that the strip decides nothing.
 * The take that shows the most of its pictures now counts, whatever was chosen before. Among several whole ones an own choice stays. */
import {ui} from "./layout.js";
import {desktop} from "./media-host.js";
import {itemOf, partOf, parts, versionOf, viewOf} from "./place-keeper.js";
import {least, lineOf, lookedAt, shareOf} from "./sight-rule.js";

/** A scroll rests after so many milliseconds without a step. */
const restTime = 150;
/** A scroll while the page changes its height is the owner's only so soon after their own input, in milliseconds. */
const inputTime = 1_000;

export class Sight {
  /** Where the page itself stopped last. Any other place is a scroll of the owner. */
  #own = null;
  #item = null;
  #isStirred = false;
  /** A scroll rested, and nothing could be chosen because of a "menu", a dialog too, or because the "app" kept its take for a note. Only the end of that one
   * brings another look. A menu that closes is no word about a note. */
  #owed = null;
  #isPressed = false;
  #input = -Infinity;
  #timer = null;
  #told = null;
  /** The take that the app heard of last. */
  #named = null;
  /** The app counts what the owner does in the page. A word of the page says up to which number it knows. */
  #heard = "0";
  /** The last question to the app. A scroll after it makes the answer old. */
  #question = null;
  /** Details of another take opens in the same step in which that one becomes the current one. */
  isOpening = false;
  #hasDetails = false;
  /** Checks whether a missing current take actually left the round (vs hidden by a filter or on another page). */
  #goneCheck = null;
  #checkedGone = null;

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
    window.addEventListener("checklistSight", ({detail}) => this.#asked(detail));
    // The end of a menu, and that of a dialog.
    for (const type of ["toggle", "close"]) document.addEventListener(type, () => { this.#again("menu"); if (!this.page.rounds.current) this.settled(); }, {capture: true});
    // Details was read, or that failed. Until then it shows nothing, or the version before.
    new MutationObserver(() => this.look()).observe(ui.detailBody, {childList: true});
    if (typeof ResizeObserver === "function") for (const node of [ui.list, ui.main]) new ResizeObserver(() => this.resized()).observe(node);
  }

  get #isOn() {
    const {isShown, rounds} = this.page;
    return desktop().can("sight") && isShown && !rounds.isSearching && Boolean(rounds.header);
  }

  /** The app asks what is on the screen, wants its take back, or lets go of a take that it had kept. */
  #asked({ask, number}) {
    this.#heard = String(number);
    if (ask === "show") return this.page.show();
    if (ask === "again") this.#again("app");
    this.look(true);
  }

  /** Looks at the last scroll again that nothing could be chosen for. */
  #again(from) {
    if (this.#owed !== from || !this.#isOn) return;
    this.#owed = null;
    this.#isStirred = true;
    this.#wait();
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
    this.#cancelGone();
    this.page.place.leave();
    this.look();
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
    this.#owed = null;
    this.#question = null;
    this.#cancelGone();
    this.#checkedGone = null;
  }

  /** The page stopped here by itself: it was drawn, or its height changed. */
  settled() {
    if (!this.#isOn) return;
    const {currentId, current} = this.page.rounds;
    if (currentId !== this.#item) this.arrived();
    this.#item = currentId;
    if (!this.#isStirred) this.#stay();
    this.look();
    if (current || !currentId) {
      this.#cancelGone();
      this.#checkedGone = null;
    } else if (!this.#isStirred && !this.#isPressed && !this.#isBusy()) {
      void this.#chooseIfGone(currentId);
    }
  }

  #cancelGone() {
    this.#goneCheck?.abort();
    this.#goneCheck = null;
  }

  #sameGone(record, item, roundId, list) {
    return record?.list === list && record.item === item && record.roundId === roundId;
  }

  #canChooseGone(item, roundId) {
    const {rounds} = this.page;
    return this.#isOn && !this.#isStirred && !this.#isPressed && !this.#isBusy()
      && rounds.roundId === roundId && rounds.currentId === item && !rounds.current;
  }

  /** When the current take actually left the round (not hidden by a filter or on an unloaded page),
   * choose the visible take by the same rule as after a scroll. */
  async #chooseIfGone(item) {
    const {rounds} = this.page, {roundId, list} = rounds;
    if (!list || !this.#next()) return;
    if (this.#sameGone(this.#checkedGone, item, roundId, list) || this.#sameGone(this.#goneCheck, item, roundId, list)) return;
    this.#cancelGone();
    const check = Object.assign(new AbortController(), {item, roundId, list});
    this.#goneCheck = check;
    const shown = await this.#lookupGone(item, check);
    if (check.signal.aborted || shown === undefined) return;
    if (shown !== null) return void (this.#checkedGone = {list, item, roundId});
    const next = this.#canChooseGone(item, roundId) ? this.#next() : null;
    if (next) return void this.#follow(next);
  }

  async #lookupGone(item, check) {
    try { return await this.page.rounds.shows(item, check.signal); }
    catch { return undefined; }
    finally { if (this.#goneCheck === check) this.#goneCheck = null; }
  }

  /** After a drawing. The strip decides the current take, and the owner reads about one in Details, so both are always the same one. When another take becomes the
   * current one, by a key, a decision, a press or a live change, Details of the one before goes away, and the focus goes to the heading of the new one. The closing
   * draws the page again, and only that drawing tells the app of the new take. */
  closesDetails() {
    const {app: {detail}, rounds: {currentId}} = this.page;
    if (this.isOpening || !desktop().can("strip") || detail.view?.kind !== "item" || detail.view.id === currentId) return false;
    detail.trigger = `card:${currentId}`;
    detail.close();
    return true;
  }

  /** After a drawing. Details has just closed. The takes stand where they were, and there another one than that of the strip shows more of itself. Closing it is
   * no scroll, so a take that is still whole stays, also when another whole one stands nearer to the middle. */
  isLeftBehind() {
    const hadDetails = this.#hasDetails;
    this.#hasDetails = Boolean(this.page.app.detail.view);
    return hadDetails && !this.#hasDetails && this.#isOn && Boolean(this.page.rounds.currentId) && this.#next(true) !== this.page.rounds.currentId;
  }

  #stay() {
    this.#own = this.#place();
    this.page.place.keep();
  }

  /** Tells the app how it is now. The app asks for that after each input that it sees. */
  look(isAsked = false) {
    if (isAsked) this.#told = null;
    if (this.#isOn && this.page.rounds.current) this.#tell(this.#state());
    else this.#takeBack();
  }

  /** Details of the current take is loading its version. Lock the strip without falsely saying the take is off-screen. */
  get #isLoadingDetails() {
    const {app: {detail: {view, lane}}, rounds: {current, currentId}} = this.page;
    return view?.kind === "item" && view.id === currentId && lane.busy && versionOf(ui.detailBody) !== current?.target_id;
  }

  /** The current take rests on the screen or away from it, or Details is loading it, or the page moves. */
  #state() {
    if (this.#isStirred) return this.#isInView ? "moving" : "leaving";
    return this.#isInView ? "shown" : this.#isLoadingDetails ? "loading" : "away";
  }

  /** In the list with a third of its pictures or more, or alone in Details. Beside Details of another take nobody could tell which one is meant. In both places it has
   * to be the version that the strip decides: a newer one can be known before it is drawn. */
  get #isInView() {
    const {app: {detail: {view}}, isCovered, rounds: {current, currentId}} = this.page, version = current?.target_id;
    if (view?.kind === "item" && (view.id !== currentId || versionOf(ui.detailBody) !== version)) return false;
    if (isCovered) return view?.kind === "item";
    const node = partOf(currentId, version);
    return Boolean(node) && shareOf(boxOf(node), viewOf()) >= least;
  }

  /** The rest of a scroll. While the owner holds a button down, or has a menu, a dialog or Details open, nothing is chosen for them. */
  #rested() {
    if (!this.#isOn) return;
    if (this.#isPressed) return this.#wait();
    const {keys, rounds: {currentId}} = this.page, isFree = this.#isStirred && !this.#isBusy(), next = isFree ? this.#next() : currentId;
    if (this.#isStirred) this.#owed = !isFree && keys.hasMenu ? "menu" : null;
    this.#isStirred = false;
    if (next !== currentId) this.#passQuick(currentId, next);
    this.#stay();
    if (next && next !== currentId) return void this.#follow(next);
    this.look();
  }

  /** Closes Quick details of a take that the owner has passed. The platform gives the focus back to the title of that take, where Space or Return would bring it
   * back. So the focus goes along to the heading of the next take, or to nothing. One that stands elsewhere stays, and the page never moves. */
  #passQuick(passed, next) {
    const {quick} = this.page;
    if (!quick.isOpen) return;
    quick.close();
    const {activeElement} = document;
    if (!partOf(passed)?.contains(activeElement)) return;
    activeElement.blur();
    partOf(next)?.querySelector('[data-key^="card:"]')?.focus({preventScroll: true});
  }

  #isBusy() {
    const {app: {detail}, isCovered, keys, rounds} = this.page;
    return isCovered || Boolean(detail.view) || keys.hasMenu || Boolean(rounds.visit) || rounds.header.summary.id !== rounds.roundId;
  }

  /** The take that the owner looks at now. How it became the current one matters only among whole takes. */
  #next(isKept = false) {
    const {rounds: {currentId, lookedAt: last}, place} = this.page, view = viewOf();
    const takes = parts().map(node => ({item: itemOf(node), ...boxOf(node)})).filter(({item}) => item);
    return lookedAt(takes, view, lineOf(place.scrollPart(), view), currentId, isKept || last !== currentId);
  }

  /** The app can say no while the owner writes a note there, and later while it sends a decision. */
  async #follow(item) {
    const {rounds} = this.page, question = this.#question = {}, answer = await this.#send(this.#state(), item);
    if (this.#question !== question || !this.#isOn) return;
    this.#question = null;
    if (answer?.follow === "yes" && !this.#isBusy()) return rounds.follow(item);
    this.look(true);
    this.#owed = answer?.follow === "no" ? "app" : null;
    if (answer?.follow !== "later") return;
    this.#isStirred = true;
    this.#wait();
  }

  #tell(state) {
    const {current} = this.page.rounds, words = current && [current.round_id, current.id, current.target_id, state, this.#heard].join("\n");
    if (words === this.#told) return;
    this.#told = words;
    if (current) void this.#send(state);
  }

  /** The page has let go of its take, and the next one is still to be read. The app does not wait for that. */
  #takeBack() {
    const named = this.#named;
    this.#named = this.#told = null;
    if (named) void desktop().request("sight", {...named, state: "away", next: null, heard: this.#heard}).catch(() => {});
  }

  async #send(state, next = null) {
    const {current} = this.page.rounds;
    if (!current) return next ? {follow: "yes"} : null;
    const {project_id, round_id, id: item_id, target_id} = current;
    this.#named = {project_id, round_id, item_id, target_id};
    try { return await desktop().request("sight", {project_id, round_id, item_id, target_id, state, next, heard: this.#heard}); }
    catch {
      this.#told = null;
      return null;
    }
  }

  clear() {
    clearTimeout(this.#timer);
    this.#cancelGone();
    this.#checkedGone = null;
    this.#own = this.#told = this.#question = this.#item = null;
    this.#isStirred = this.#isPressed = this.#hasDetails = false;
    this.#owed = null;
  }
}

/** What there is to judge of an item: its pictures, sounds and texts. The words beside them do not count. */
function boxOf(node) {
  const {top, bottom, left} = (node.querySelector(".body > .main") ?? node).getBoundingClientRect();
  return {top, bottom, left};
}
