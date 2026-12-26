/* The way back to the place that the owner had before a dropped connection (place-note.js). It follows the rules of a live change: neither the owner's item nor
 * the filter moves, also when one hides the other. What is far down in a long round is looked for in parts. Until it is found, or the round ended, the visit
 * waits: the page says that it looks, proposes nothing, and the app keeps its note. All reads of one part share its room: those for the group, the item, the
 * screen and the compass. */
import {compassOf, groupOf} from "./direction-groups.js";
import {minimumDelay} from "./events.js";
import {SearchPart} from "./loader.js";
import {markOf} from "./place-note.js";
import {CursorReset} from "./read.js";

export class RoundReturn {
  #ended = -Infinity;

  constructor(rounds) { this.rounds = rounds; }

  /**
   * One part of the way back. False when the next part has to go on. When the owner chose something else meanwhile, the next read of the page is a usual one.
   * A live change can ask for the page during the pause between two parts. The next part looks for changes itself, so nothing is read before.
   */
  async read(existing, signal, mode) {
    const {rounds} = this, {visit} = rounds, part = new SearchPart();
    if (mode === "passive" && rounds.isSearching && performance.now() - this.#ended < minimumDelay) return false;
    let isDone = false;
    try { isDone = await this.#go(visit, existing, signal, mode, part); }
    catch (error) { if (!(error instanceof CursorReset)) throw error; }
    finally { this.#ended = performance.now(); }
    if (rounds.visit === visit) {
      rounds.isSearching = !isDone;
      if (isDone) Object.assign(rounds, {visit: null, returned: {...visit.place, part}});
    }
    return !rounds.isSearching;
  }

  async #go(visit, existing, signal, mode, part) {
    const {rounds} = this, {place} = visit;
    if (!await this.findGroup(place, signal, part) || !await rounds.readList(existing, signal, mode, part)) return false;
    const isThere = await this.goBack(place, signal, part);
    rounds.learnListed();
    if (!isThere || rounds.visit !== visit || rounds.view !== "directions") return isThere;
    visit.compass = rounds.compassRead(visit.compass);
    return rounds.goOnCompass(signal, visit.compass, part);
  }

  /**
   * The direction group of the place, by what the server says now: it can have another name, and takes of it can be gone or belong to another group. A group
   * stays while the round has any take of it. Without a choice of the owner the compass follows the current item, also when a filter hides it. When that
   * item is gone, another take of the compass takes its place. False when the next part has to go on.
   */
  async findGroup({group}, signal, part) {
    const {rounds} = this, {visit, currentId, view} = rounds;
    if (!group || !rounds.hasDirections || (!group.isChosen && view !== "directions")) return true;
    const found = await rounds.rowsOf([currentId, ...group.items], signal), own = found.find(({id}) => id === currentId);
    const row = !group.isChosen && groupOf(own) ? own : await this.#takeOf(group.mark, found, signal, part);
    if (rounds.visit !== visit) return true;
    if (row === undefined) return false;
    if (row) this.#show(row, group.isChosen, currentId && !own);
    else if (group.isChosen) rounds.loseGroup();
    return true;
  }

  /** The compass follows a chosen group, else the current item, else the first group that is known. */
  #show(row, isChosen, isLost) {
    const {rounds} = this;
    if (isChosen) rounds.group = groupOf(row);
    else if (rounds.currentId) rounds.compass = {group: groupOf(row), key: null, rows: [row], dim: new Set(), ...compassOf([row])};
    else rounds.learnGroups([row]);
    if (isLost && rounds.view === "directions") rounds.app.state.item = row.id;
  }

  /**
   * A take of a noted group: a noted one, else any of the round. Only when the whole round has nothing of its name, it has the name that a noted take has now,
   * or it is gone, which is null. Undefined says that the round is not at its end yet.
   */
  async #takeOf(mark, found, signal, part) {
    const {rounds} = this, {scan} = rounds, isWanted = group => markOf(group?.key) === mark, isSame = row => isWanted(groupOf(row)), noted = found.find(isSame);
    if (noted) return noted;
    const known = [...scan.groups.values()].find(isWanted);
    if (known) {
      const [row] = await rounds.rowsOf([known.item], signal);
      if (row && isSame(row)) return row;
      rounds.forgetScan(); // The round changed after that part. The next one looks from the top.
      return undefined;
    }
    const row = await scan.read(signal, part, isWanted);
    rounds.mergeGroups();
    return row ?? (scan.isWhole ? found.find(one => groupOf(one)) ?? null : undefined);
  }

  /** Reads the list on to the pages that the owner had reached. False when the next part has to go on. */
  async goBack({anchors}, signal, part) {
    const {rounds} = this, {visit, currentId} = rounds, own = currentId ? await this.#reach(currentId, signal, part) : "here", asked = anchors.map(({item}) => item).filter(Boolean);
    let at = own, first = null;
    while (at !== "later" && !first && asked.length) {
      const item = asked.shift();
      at = await this.#reach(item, signal, part);
      if (at === "here") first = item;
    }
    if (at === "later" || rounds.visit !== visit) return false;
    // Only an item that the round does not have any more gives way, to the first one of the screen.
    if (own === "gone") rounds.app.state.item = first;
    rounds.app.state.item ??= rounds.first();
    return true;
  }

  /** Reads on until the list has an item: "here", "later", "hidden" by a filter or a group, or "gone" from the round. */
  async #reach(item, signal, part) {
    const {rounds} = this, isItem = row => row.id === item;
    if (rounds.rows.some(isItem)) return "here";
    const isShown = await rounds.shows(item, signal);
    if (!isShown) return isShown === null ? "gone" : "hidden";
    await rounds.loadUntil(isItem, signal, part);
    if (rounds.rows.some(isItem)) return "here";
    return rounds.list.next ? "later" : "hidden";
  }
}
