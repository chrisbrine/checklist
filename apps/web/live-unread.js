/* What the page shows and could not read (CL-1026). It costs only its own part: the others go on, and so does the event stream.
 *
 * Such a part is owed one whole new read, never the update of single rows. That takes the place of the event cursor that was held back for it before. The server answers a read
 * with its newest state, so every change from before the read is in the answer, and every later one comes with the stream and marks the part again. The cursor can go on for
 * the others then. Held back, it would bring all changes since the failure again with each new stream, and in the end a reset of the whole page. */
import {Backoff} from "./events.js";
import {settledFailure} from "./loader.js";
import {CapabilityRefused, ReadRefused, TemporaryReadFailure} from "./read.js";

/** So often a part is read soon after a failure. Then it is read once in a pause, and at once when its answer can have become another one. */
const quickTries = 4;
const longPause = 60000;
/** A part whose read breaks or takes too long is asked no more often than this, also when changes come all the time. */
const breakPause = 10000;

/** The read broke or took too long, so the next one can work. */
export const isTransient = error => error instanceof TemporaryReadFailure || error instanceof TypeError;
/** The server says no, and no retry can mend that. */
const isRefusal = error => error instanceof CapabilityRefused || settledFailure(error) || (error instanceof ReadRefused && (error.status === 400 || error.status === 422));

const pathname = path => new URL(path, "https://checklist.invalid").pathname;

/** What failed in one read, or null when its part of the page is current. */
export async function failureOf(read) {
  try {
    const result = await read;
    return result === false ? new TemporaryReadFailure() : result instanceof Error ? result : null;
  } catch (error) { return error; }
}

export class Unread {
  #parts = new Map();

  /** `onDue` runs when the pause of a part is over. */
  constructor(onDue) { this.onDue = onDue; }

  get size() { return this.#parts.size; }
  get isDue() { return [...this.#parts.values()].some(part => part.isDue); }
  has(name) { return this.#parts.has(name); }
  /** Whether one of these addresses belongs to another list than the one that failed, in the same part. */
  isBeside(name, paths) {
    const {path: failed} = this.#parts.get(name)?.error ?? {};
    return paths.some(path => !failed || pathname(path) !== pathname(failed));
  }

  /** The first of these parts that failed, `main` before all others, and what failed: {name, error}, or null. */
  failure(isWanted) { return ["main", ...this.#parts.keys()].filter(isWanted).map(name => ({name, error: this.#parts.get(name)?.error})).find(({error}) => error) ?? null; }

  /**
   * A read of this part failed. `isDown`: nothing at all could be read, so this says nothing about the part itself, and it stays with the quick tries. `isFirst`: the owner's
   * own read failed, and the quick tries begin now.
   */
  owe(name, error, {isDown = false, isFirst = false} = {}) {
    const part = this.#part(name, isFirst), isRefused = isRefusal(error);
    Object.assign(part, {error, isRefused, isBroken: isTransient(error), isDue: false, last: Date.now()});
    if (!isDown && !isFirst) part.tries += 1;
    if (!isRefused) this.#wait(part, part.tries < quickTries ? part.pause.next() : longPause);
  }

  /** The part is read once more as soon as possible, because another read took the place of this one. */
  again(name) { this.#hurry(this.#part(name)); }

  #part(name, isNew = false) {
    const known = this.#parts.get(name), part = known && !isNew ? known : {tries: 0, pause: new Backoff()};
    clearTimeout(known?.timer);
    this.#parts.set(name, part);
    return part;
  }

  #wait(part, delay) {
    clearTimeout(part.timer);
    part.timer = setTimeout(() => { part.isDue = true; this.onDue(); }, delay);
  }

  #hurry(part) {
    clearTimeout(part.timer);
    part.isDue = true;
  }

  /** The part is current, or it left the page. */
  pay(name) {
    clearTimeout(this.#parts.get(name)?.timer);
    this.#parts.delete(name);
  }

  clear() { for (const name of [...this.#parts.keys()]) this.pay(name); }

  /**
   * Whether a round reads this part. `isTouched`: a live change is about it. `isOther`: also about a list in it that has not failed, and that one has to follow. For the
   * failed one the quick tries come soon by themselves, and a refused one waits for more than a change.
   */
  wants(name, isTouched, isOther = false) {
    const part = this.#parts.get(name);
    if (!part || part.isDue || !isTouched) return part ? Boolean(part.isDue) : isTouched;
    if (isOther) return true;
    if (part.isRefused || part.tries < quickTries) return false;
    const early = part.isBroken ? breakPause - (Date.now() - part.last) : 0;
    if (early > 0) this.#wait(part, early);
    return early <= 0;
  }

  /** The answers can have become others: the event stream began anew, or the reader went on. `withRefused` also asks again for what was refused. */
  wake(withRefused) {
    for (const part of this.#parts.values()) {
      if (part.isRefused && !withRefused) continue;
      if (withRefused) Object.assign(part, {tries: 0, pause: new Backoff()});
      if (withRefused || part.tries >= quickTries) this.#hurry(part);
    }
  }
}
