/* Two reads of a round that go on in parts: the look through all of it, and that of one direction group. */
import {groupOf} from "./direction-groups.js";
import {fetchLoadedPages, isFurther, loadSurfacePage, nextCursor} from "./loader.js";

/**
 * A look through a whole round, whatever its list shows. A round has no greatest size, so no part may claim more than it read: only the end of the last page
 * says that something is not there. Between two parts it keeps the cursor and the direction groups, and no rows.
 */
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
    while (!this.isWhole && part.hasRoom(this.#next)) {
      const {data, reset} = await part.page(this.reader, build, this.#next, decoder, scope, signal), following = nextCursor("rows", data);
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

/** The page reads at most so many pages of one group. */
const groupPages = 10;

/** One list of a group, read to its end. */
class GroupList {
  #list = null;
  #isOld = false;

  constructor(reader, current) { Object.assign(this, {reader, current}); }

  get rows() { return this.#list?.data.rows ?? []; }
  get pages() { return this.#list?.pagesLoaded ?? 0; }
  /** The cursor of the next page. Older rows after a change come first. */
  get #next() {
    const {olderFrom = null, pageCursors, next} = this.#list ?? {};
    return olderFrom !== null ? pageCursors[olderFrom] : this.pages < groupPages ? next ?? null : null;
  }
  get isDone() { return Boolean(this.#list) && !this.#next && !this.#isOld; }

  /** Since the part before the group can have changed. */
  rest() { this.#isOld = Boolean(this.#list); }

  /** Reads on as long as `part` has room. A cursor that is still good shows that nothing changed. Without one, the first page is compared at the end. */
  async read(signal, part) {
    while (!this.isDone && part.hasRoom(this.#next)) {
      const {reader, current} = this, before = this.#list, next = this.#next;
      this.#list = next ? await fetchLoadedPages(reader, current, before, signal, true, part) : await loadSurfacePage(reader, current, before, "passive", signal, part);
      if (next && !isFurther(this.#list, before)) return;
      this.#isOld = false;
    }
  }
}

/** All takes of one direction group. With a filter the server answers twice, and what the second answer leaves out stands dim. */
export class GroupRead {
  /** `all` and `shown` are the lists of the group without and with the filter. */
  constructor(reader, key, all, shown) {
    this.key = key;
    this.lists = [all, shown].filter(Boolean).map(current => new GroupList(reader, current));
  }

  get rows() { return this.lists[0].rows; }
  get dim() {
    const passing = new Set(this.lists.at(-1).rows.map(({id}) => id));
    return new Set(this.rows.map(({id}) => id).filter(id => !passing.has(id)));
  }
  /** How many pages all parts have read. */
  get pages() { return this.lists.reduce((sum, {pages}) => sum + pages, 0); }

  /** Reads one part. False when the next one has to go on. Both lists end before a failure of one counts, so that none reads on behind the next part. */
  async read(signal, part) {
    for (const list of this.lists) list.rest();
    const failed = (await Promise.allSettled(this.lists.map(list => list.read(signal, part)))).find(({status}) => status === "rejected");
    if (failed) throw failed.reason;
    return this.lists.every(({isDone}) => isDone);
  }
}
