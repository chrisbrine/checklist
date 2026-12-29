import {el} from "./dom.js";
import {CanvasStage, ClipBytes, clearTakeCanvasSurface, isClip} from "./take-canvas.js";
import {TakeStage} from "./take-stage.js";

/** A card is in view with a fifth of its height, or when it covers two fifths of the window: a fifth of a very high card can be higher than the window.
 * Of the first card any part is enough, so that a low window does not wait for a scroll. */
const seenPart = 0.2, seenWindow = 0.4;
const idleStages = 12;
export const maxDecodedDeckBytes = 96 * 1024 * 1024;

/** The pictures of the Media review page. Those in view play, one file loads at a time, and a new rendering of the list keeps them. */
export class TakeDeck {
  bytes = new ClipBytes();
  paused = Boolean(globalThis.window?.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches);
  #stages = new Map();
  #slots = new Map();
  #waiting = [];
  #active = null;
  #pause = null;
  #retryTimers = new Map();
  #watch = null;

  /** `onError()` runs after any refused or failed load, so the page can recheck its session. */
  constructor(onError = () => {}) {
    this.onError = onError;
    if (typeof IntersectionObserver === "function") this.#watch = new IntersectionObserver(seen => this.#look(seen), {threshold: Array.from({length: 11}, (_, step) => step * seenPart / 10)});
  }

  slot(key, pieces, about) {
    const slot = el("div", {className: "take-slot"}), known = this.#stages.get(key);
    if (known) {
      slot.style.minHeight = `${known.element.offsetHeight}px`;
      known.dress(about);
    } else {
      const stage = (about.isSharp ? new CanvasStage(this, key, pieces.map(piece => ({...piece, isClip: piece.video && Boolean(piece.src) && isClip(piece)})), about)
        : new TakeStage(this, key, pieces, about)).prepare();
      this.#stages.set(key, stage);
      this.#watch?.observe(stage.element);
    }
    this.#slots.set(key, slot);
    return slot;
  }

  /** Moves every picture into its place and lets go of those that are not on the page any more. */
  place() {
    for (const [key, stage] of this.#stages) {
      const slot = this.#slots.get(key);
      if (!slot) this.#drop(key, stage);
      else if (stage.element.parentNode !== slot) {
        slot.append(stage.element);
        slot.style.minHeight = "";
      }
    }
    this.#slots.clear();
  }

  pause(on) {
    this.paused = on;
    for (const stage of this.#stages.values()) stage.follow();
  }

  /** Enforce global decoded ImageBitmap memory ceiling across all active canvas stages (LRU eviction). */
  enforceBitmapBudget(current = null, cap = maxDecodedDeckBytes) {
    let total = 0;
    for (const stage of this.#stages.values()) total += stage.decodedBytes ?? 0;
    if (total <= cap) return;
    const victims = [...this.#stages.values()].filter(s => s !== current && (s.decodedBytes ?? 0) > 0);
    victims.sort((a, b) => Number(a.visible) - Number(b.visible));
    for (const stage of victims) {
      if (total <= cap) break;
      const freed = stage.decodedBytes ?? 0;
      stage.evictDecoded?.();
      total -= freed;
    }
  }

  /** One card at a time has the sound. */
  solo(stage) { for (const other of this.#stages.values()) if (other !== stage && other.about.onRequest) other.rest(); }

  /** Starts a card at its first picture. The cards of one group start in one go as soon as all of them in view are ready. */
  together(stage) {
    const {group} = stage.about, members = group ? [...this.#stages.values()].filter(other => other.about.group === group && other.visible) : [stage];
    if (members.some(member => !member.isReady && member.pieces.some(piece => piece.video && piece.state !== "failed"))) return stage.update();
    for (const member of members) member.update(true);
  }

  /** Play or Pause for the card of one item. */
  toggle(item) {
    const stages = [...this.#stages.entries()].filter(([key, stage]) => key.split("|")[1] === item && !stage.toggle.hidden).map(([, stage]) => stage);
    stages.find(stage => stage.visible)?.toggle.click();
  }

  /** Play or Pause for one group. Play begins all of them again. */
  playGroup(group, on) {
    const members = [...this.#stages.values()].filter(stage => stage.about.group === group);
    for (const member of members) member.play(on);
  }

  /** A hidden tab plays and loads nothing. */
  wake() { for (const stage of this.#stages.values()) stage.resume(); }

  #look(entries) {
    for (const {target, isIntersecting, intersectionRatio, intersectionRect} of entries) {
      const found = [...this.#stages].find(([, stage]) => stage.element === target);
      if (!found) continue;
      const [key, stage] = found;
      if (!target.isConnected) this.#drop(key, stage);
      else this.#see(key, stage, isIntersecting && (intersectionRatio >= seenPart || intersectionRect.height >= window.innerHeight * seenWindow || (intersectionRatio > 0 && target === document.querySelector(".take-stage"))));
    }
  }

  #see(key, stage, visible) {
    if (visible === stage.visible) return;
    stage.visible = visible;
    if (visible) {
      this.#stages.delete(key);
      this.#stages.set(key, stage);
      this.load(stage);
    } else if (this.#active?.stage === stage) stage.unload([this.#active.piece]);
    stage.resume();
    const idle = [...this.#stages.values()].filter(other => !other.visible && other.pieces.some(piece => piece.state === "ready"));
    idle.slice(0, Math.max(idle.length - (stage.keeps ?? idleStages), 0)).forEach(other => other.unload());
  }

  load(stage) {
    for (const piece of stage.pieces) if (piece.state === "new" && !this.#waiting.some(item => item.piece === piece)) this.#waiting.push({stage, piece});
    this.turn();
  }

  #cancelRetry(piece) {
    const timer = this.#retryTimers.get(piece);
    if (timer === undefined) return;
    clearTimeout(timer);
    this.#retryTimers.delete(piece);
  }

  /** Asks for a file again after a pause, behind the others that wait. Nothing else ends the pause but Retry. */
  later(stage, piece, pause) {
    this.done(piece);
    this.#cancelRetry(piece);
    this.#retryTimers.set(piece, setTimeout(() => {
      this.#retryTimers.delete(piece);
      if (piece.state === "resting") piece.state = "new";
      this.load(stage);
    }, pause));
  }

  turn() { queueMicrotask(() => this.#next()); }

  /** The gateway answers two media requests of a reader at a time. The thumbnails use one, and an open inspector both. */
  #next() {
    if (document.hidden) return;
    this.#waiting = this.#waiting.filter(({stage, piece}) => stage.visible && piece.state === "new");
    if (this.#active || !this.#waiting.length) return;
    clearTimeout(this.#pause); this.#pause = null;
    if (document.querySelector?.("dialog[open]")) return void (this.#pause = setTimeout(() => { this.#pause = null; this.#next(); }, 500));
    const open = [...this.#stages.values()].reduce((sum, stage) => sum + stage.open, 0);
    if (open > 1) return this.#waiting.forEach(({stage, piece}) => stage.say(piece, "Waits for longer takes that still load. Pause one to go on."));
    this.#active = this.#waiting.shift();
    this.#active.stage.start(this.#active.piece);
  }

  done(piece) {
    this.#cancelRetry(piece);
    if (this.#active?.piece === piece) this.#active = null;
    this.turn();
  }

  #drop(key, stage) {
    this.#watch?.unobserve?.(stage.element);
    this.#stages.delete(key);
    stage.end();
    stage.pieces.forEach(piece => this.done(piece));
  }

  clear() {
    clearTimeout(this.#pause); this.#pause = null;
    for (const timer of this.#retryTimers.values()) clearTimeout(timer);
    this.#retryTimers.clear();
    this.bytes.clear();
    this.#waiting = [];
    this.#slots.clear();
    for (const [key, stage] of this.#stages) this.#drop(key, stage);
    clearTakeCanvasSurface();
  }
}
