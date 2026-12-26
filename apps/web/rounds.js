/* What the owner does on the Media review page: choose a round, a filter, a view and an item. Nothing here decides anything. */
import {compassPlaces, directionCode, factsOf} from "./direction-groups.js";
import {failureText, fetchAllRows, fetchLoadedPages, interrupted} from "./loader.js";
import {desktop} from "./media-host.js";
import {defaultOptions, filteredLike, hasFilter, listView} from "./media-options.js";
import {RoundReads, searchPages} from "./round-reads.js";
import {scopedKey} from "./routes.js";

export const views = ["cards", "directions", "list"];

export class Rounds extends RoundReads {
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

  /** Reads the whole round once, so that the choice of direction groups names all of them, unless `known` ones are enough. A filter or a group hides others. */
  async learnAllGroups(known = Infinity) {
    const isAll = !this.list?.next && !hasFilter(this.options) && !this.group;
    if (isAll || this.catalog.isWhole || this.catalog.size >= known || !this.hasDirections) return;
    const {build, decoder, scope} = this.pageOf(this.roundId, listView(defaultOptions)), {catalog} = this;
    catalog.isWhole = true;
    try {
      const rows = await this.app.run(this.sideLane, signal => fetchAllRows(this.app.reader, build, decoder, scope, signal, searchPages));
      if (this.catalog === catalog) this.#orderGroups(rows);
      this.app.main.render("passive");
    } catch { catalog.isWhole = false; }
  }

  /** The groups in the order of the round. Those that were known before stay as they are. */
  #orderGroups(rows) {
    const known = this.catalog;
    this.catalog = new Map();
    this.learnGroups(rows);
    for (const [key, group] of known) this.catalog.set(key, group);
    this.catalog.isWhole = true;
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
    this.catalog = new Map();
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
    if (!item || (item === this.currentId && !land)) return;
    this.settle();
    this.app.state.item = item;
    this.landing = land ? item : null;
    this.app.persistNav();
    this.app.main.render("passive");
    this.propose();
  }

  /** Tells the app which item its own strip can show. It is a proposal: the app reads and checks the item itself. */
  propose() {
    const row = this.current;
    if (!desktop().can("strip")) return;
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
