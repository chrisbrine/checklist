/* What the owner does on the Media review page: choose a round, a filter, a view and an item. Nothing here decides anything. */
import {compassPlaces, directionCode, factsOf} from "./direction-groups.js";
import {Backoff} from "./events.js";
import {Lane, SearchPart, failureText, fetchLoadedPages, interrupted} from "./loader.js";
import {desktop} from "./media-host.js";
import {filteredLike, hasFilter} from "./media-options.js";
import {CursorReset, TemporaryReadFailure} from "./read.js";
import {RoundReads} from "./round-reads.js";
import {scopedKey} from "./routes.js";

export const views = ["cards", "directions", "list"];

export class Rounds extends RoundReads {
  #learnLane = new Lane();
  #learning = null;
  /** The item that a scroll made the current one. Any other current item is a choice, which stays while it and others are whole on the screen (sight-rule.js). */
  lookedAt = null;

  abort() {
    this.#learning = null;
    this.#learnLane.abort();
    super.abort();
  }

  /** The next page of the list. A change in between starts it again from the top, and the current item stays. */
  async more() {
    if (!this.list?.next || this.isLoadingMore || this.app.main.lane.busy) return;
    const before = this.list;
    Object.assign(this, {isLoadingMore: true, moreError: null});
    try {
      const list = await this.app.run(this.moreLane, signal => fetchLoadedPages(this.app.reader, this.listing(), before, signal, true));
      if (this.list === before) this.list = list;
      this.learnGroups(this.rows);
    } catch (error) {
      if (!interrupted(error)) this.moreError = error;
    }
    this.isLoadingMore = false;
    if (this.list) this.app.main.render("passive");
  }

  /**
   * Reads the whole round once, in parts, so that the choice of direction groups names all of them, unless `known` ones are enough. A filter or a group hides
   * others. The first part takes the room that `part` has left. A read that fails goes on after a longer pause.
   */
  async learnAllGroups(known = Infinity, part = new SearchPart()) {
    const {roundId, app} = this, pause = new Backoff();
    if (this.#learning?.roundId === roundId) return void (this.#learning.known = Math.max(this.#learning.known, known));
    const turn = this.#learning = {roundId, known};
    for (let room = part; this.#lacksGroups(turn); room = new SearchPart()) {
      try {
        // The way back reads the same cursor on, so this waits for its end.
        if (!this.visit?.place) await app.run(this.#learnLane, signal => this.#learnPart(turn, room, signal));
        pause.reset();
      } catch (error) { if (!(error instanceof TemporaryReadFailure || error instanceof CursorReset)) break; }
      if (this.#lacksGroups(turn)) await new Promise(done => setTimeout(done, pause.next()));
    }
    if (this.#learning === turn) this.#learning = null;
  }

  /** Whether a choice of groups that is still wanted can lack some. A list of all items has all of them. */
  #lacksGroups(turn) {
    const {list, options, group} = this, isAll = Boolean(list) && !list.next && !hasFilter(options) && !group;
    return this.#learning === turn && this.roundId === turn.roundId && this.hasDirections && !isAll && !this.scan.isWhole && this.catalog.size < turn.known;
  }

  /** One part of that, or less when it finds all groups that are missing. */
  async #learnPart(turn, room, signal) {
    const {scan} = this;
    let missing = turn.known - this.catalog.size;
    await scan.read(signal, room, ({key}) => !this.catalog.has(key) && (missing -= 1) <= 0);
    if (this.#learning !== turn || this.scan !== scan) return;
    this.mergeGroups();
    this.app.main.render("passive");
  }

  #read() {
    this.app.persistNav();
    return this.app.reread("filter");
  }

  /** Opens another round at its first waiting item. */
  open(round) {
    Object.assign(this.app.state, {round, item: null});
    Object.assign(this, {group: null, compass: null, notice: null});
    this.begin();
    this.forgetGroups();
    this.details.clear();
    return this.#read();
  }

  /** The owner's own change. It is saved, and a filter that was set aside is only saved again when the owner chose a filter. */
  setOptions(change) {
    const options = {...this.options, ...change};
    if (hasFilter(options)) this.setAside = null;
    this.options = options;
    this.save();
    this.landing = "top";
    this.settle();
    return this.#read();
  }

  useSavedFilter() { return this.setOptions(filteredLike(this.options, this.setAside)); }

  chooseGroup(key) {
    this.group = this.catalog.get(key) ?? null;
    if (this.group && this.view === "directions") this.app.state.item = null;
    this.landing = "top";
    this.settle();
    return this.#read();
  }

  show(view) {
    Object.assign(this.app.state, {view});
    this.landing = this.currentId;
    if (view === "directions" && this.compass?.key !== this.compassKey) return this.#read();
    this.app.persistNav();
    return this.app.main.render("filter");
  }

  /** Makes an item the current one. `land` brings it into view. */
  select(item, {land = false} = {}) {
    if (!item) return;
    this.lookedAt = null;
    if (item === this.currentId && !land) return;
    this.settle();
    this.app.state.item = item;
    this.landing = land ? item : null;
    this.app.persistNav();
    this.app.main.render("passive");
    this.propose();
  }

  /** Makes the item that the owner scrolled to the current one. The page stays where it is. */
  follow(item) {
    this.select(item);
    this.lookedAt = item;
  }

  /** Tells the app which item its own strip can show. It is a proposal: the app reads and checks the item itself. While the page still looks for a place, nobody
   * sees an item, so there is none to propose. */
  propose() {
    const row = this.current;
    if (this.isSearching || !desktop().can("strip")) return;
    if (!row) {
      if (this.proposed) desktop().request("deselect", {project_id: this.proposedProject}).catch(() => {});
      this.proposed = null;
      return;
    }
    this.proposedProject = row.project_id;
    const key = scopedKey(row.id, `${row.target_id}:${row.revision}:${this.header?.summary.revision}`);
    if (key === this.proposed) return;
    this.proposed = key;
    desktop().request("selection", {project_id: row.project_id, round_id: row.round_id, item_id: row.id, target_id: row.target_id, revision: row.revision}).catch(() => {});
  }

  /** Goes to an item anywhere in the round, also when the filter hides it now or its page is not loaded. */
  jump(item) {
    if (this.rows.some(row => row.id === item)) return this.select(item, {land: true});
    this.visit = {item, round: this.roundId};
    return this.#read();
  }

  dismissNotice() {
    this.notice = null;
    this.app.main.render("passive");
  }

  pickTake(code, item) {
    this.pickedTakes.set(code, item);
    this.select(item);
  }

  /** Reads one direction group again. */
  async reloadCompass() {
    try { await this.app.run(this.sideLane, signal => this.readCompass(signal)); }
    catch (error) { if (!interrupted(error)) this.notice = {text: failureText(error)}; }
    this.app.main.render("passive");
  }

  /** The next direction that has a take, seen from the current one. */
  moveOnCompass(down, right) {
    const {places} = this.compass ?? {}, code = directionCode(factsOf(this.current).direction);
    let at = compassPlaces.indexOf(code), row = Math.floor(at / 3), column = at % 3;
    if (!places || at < 0) return;
    for (row += down, column += right; row >= 0 && row < 3 && column >= 0 && column < 3; row += down, column += right) {
      at = row * 3 + column;
      const [take] = places.get(compassPlaces[at]) ?? [];
      if (take) return this.select(take.id);
    }
  }

  move(delta) {
    const at = this.rows.findIndex(row => row.id === this.currentId), next = this.rows[at + delta];
    if (at < 0) return this.select(this.rows[0]?.id, {land: true});
    if (!next) return delta > 0 ? this.more() : undefined;
    this.select(next.id, {land: true});
    this.app.notify(`${next.title}, ${at + delta + 1} of ${this.counts.shown}`);
  }
}
