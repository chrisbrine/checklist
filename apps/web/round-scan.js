/* A look through a whole round, whatever its list shows, in parts. A round has no greatest size, so no part may claim more than it read: only the end of the
 * last page says that something is not there. Between two parts it keeps the cursor and the direction groups, and no rows. */
import {groupOf} from "./direction-groups.js";
import {backgroundPages, deadlineMilliseconds, nextCursor} from "./loader.js";

export class RoundScan {
  /** The direction groups so far, in the order of the round. */
  groups = new Map();
  isWhole = false;
  /** How many pages all parts have read. */
  pages = 0;
  #next = null;

  /** `current` is the unfiltered list of the round. */
  constructor(reader, current) { Object.assign(this, {reader, current}); }

  /** Reads one part: at most 30 pages, and no longer than half of the deadline. It ends early at the first take of a new group that `isWanted` accepts. */
  async part(signal, isWanted = () => false) {
    const {build, decoder, scope} = this.current, start = performance.now();
    for (let asked = 0; !this.isWhole && asked < backgroundPages && performance.now() - start < deadlineMilliseconds / 2; asked += 1) {
      const {data, reset} = await this.reader.page(build, this.#next, decoder, scope, signal), following = nextCursor("rows", data);
      if (following !== null && following === this.#next) throw new Error("The cursor of the round does not move");
      // After a change the look starts again from the top. Names from before can be old.
      if (reset) this.groups.clear();
      const found = this.#learn(data.rows, isWanted);
      this.pages += 1;
      this.#next = following;
      this.isWhole = following === null;
      if (found) return found;
    }
    return null;
  }

  #learn(rows, isWanted) {
    let wanted = null;
    for (const row of rows) {
      const group = groupOf(row);
      if (!group || this.groups.has(group.key)) continue;
      this.groups.set(group.key, group);
      if (isWanted(group)) wanted ??= row;
    }
    return wanted;
  }
}
