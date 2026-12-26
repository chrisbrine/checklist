/* A look through a whole round, whatever its list shows, in parts. A round has no greatest size, so no part may claim more than it read: only the end of the
 * last page says that something is not there. Between two parts it keeps the cursor and the direction groups, and no rows. */
import {groupOf} from "./direction-groups.js";
import {nextCursor} from "./loader.js";

export class RoundScan {
  /** The direction groups so far, in the order of the round. */
  groups = new Map();
  isWhole = false;
  /** How many pages all parts have read. */
  pages = 0;
  #next = null;

  /** `current` is the unfiltered list of the round. */
  constructor(reader, current) { Object.assign(this, {reader, current}); }

  /** Reads on as long as `part` has room. It ends early at the first take of a new group that `isWanted` accepts. Only one may read on at a time. */
  async read(signal, part, isWanted) {
    const {build, decoder, scope} = this.current;
    while (!this.isWhole && part.hasRoom(1)) {
      const {data, reset} = await this.reader.page(build, this.#next, decoder, scope, signal), following = nextCursor("rows", data);
      part.took(reset ? 2 : 1);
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
