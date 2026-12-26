/* What the Media review page reads: the rounds of a project, the open one with its list, and the takes of a direction group. It draws nothing. */
import {compassOf, directionFields, groupOf, hasDirections} from "./direction-groups.js";
import {isWaiting, states} from "./glyphs.js";
import {Lane, ReadPart, fetchAllRows, fetchLoadedPages, isFurther, loadSurfacePage} from "./loader.js";
import {desktop} from "./media-host.js";
import {PageSettings, defaultOptions, filteredLike, hasFilter, listView, savedLists, validated} from "./media-options.js";
import {mediaReads} from "./media-routes.js";
import {mediaPlace} from "./navigation.js";
import {ReadRefused, TemporaryReadFailure} from "./read.js";
import {RoundDetails} from "./round-details.js";
import {RoundReturn} from "./round-return.js";
import {GroupRead, RoundScan} from "./round-scan.js";

const isGone = error => error instanceof ReadRefused && error.status === 404;
/** An item that the page was asked for is looked for in at most this many pages of its round. */
export const searchPages = 30;
/** The round to open first: the newest one that waits, else an open one, else a draft. The server lists the newest first. */
const firstRound = rounds => rounds.find(round => Number(round.waiting_count) > 0) ?? rounds.find(round => round.state === "open") ?? rounds[0] ?? null;

/** Pictures of one subject share the start of their title, so rounds of pictures and videos stand by title. */
const usualSort = ({layout, slots}) => (!layout.loops && (["image_compare", "video_compare"].includes(layout.kind)
  || (layout.kind === "generic" && slots.some(slot => slot.kind === "image"))) ? "title" : "order");

export class RoundReads {
  settings = new PageSettings();
  /** Set when the server has no such reads. Then the page of waiting items stays as it was. */
  isOld = false;
  moreLane = new Lane();
  sideLane = new Lane();
  /** The page looks for the place before a dropped connection, and the next part has to go on. */
  isSearching = false;
  #return = new RoundReturn(this);
  #scan = null;

  constructor(app) {
    this.app = app;
    this.details = new RoundDetails(this);
    this.#reset(null);
  }

  #reset(project) {
    this.project = project;
    Object.assign(this, {types: [], live: [], header: null, list: null, options: defaultOptions, setAside: null, group: null, compass: null,
      notice: null, isGone: false, isLoadingMore: false, moreError: null, landing: null, returned: null, visit: null, isRestored: false, type: null, isGroupPaused: null});
    /** The take that the owner picked for a direction with several. */
    this.pickedTakes = new Map();
    this.forgetGroups();
    this.isSearching = false;
    this.details.clear();
  }

  /** The look through the whole open round. */
  get scan() { return this.#scan ??= new RoundScan(this.app.reader, this.pageOf(this.roundId, listView(defaultOptions))); }
  /** How far the search for the place is, or null without one. */
  get searched() { return this.isSearching ? this.scan.pages + (this.list?.pagesLoaded ?? 0) + (this.visit?.compass?.pages ?? 0) : null; }

  forgetScan() { this.#scan = null; }

  forgetGroups() {
    this.catalog = new Map();
    this.forgetScan();
  }

  clear() {
    this.abort();
    this.isOld = false;
    this.#reset(null);
  }

  abort() {
    this.moreLane.abort();
    this.sideLane.abort();
    this.details.abort();
  }

  get rows() { return this.list?.data.rows ?? []; }
  /** The counts and the marks cover the whole round. They come with the first page. */
  get counts() { return this.list?.pageBuckets[0].counts ?? null; }
  get marks() { return this.list?.pageBuckets[0].marks ?? []; }
  get roundId() { return this.app.state.round; }
  get currentId() { return this.app.state.item; }
  get view() { return this.app.state.view === "directions" && !this.hasDirections ? "cards" : this.app.state.view; }
  get hasDirections() { return Boolean(this.header) && hasDirections(this.header); }
  get isHistory() { return Boolean(this.header?.summary.type_retired); }
  get current() { return [...this.rows, ...(this.compass?.rows ?? [])].find(row => row.id === this.currentId) ?? null; }
  get selector() { return this.app.media(this.project).selector; }

  #json(path, decoder, more, signal) { return this.app.reader.json(path, decoder, {project_id: this.project, ...more}, signal); }

  readHeader(round, part, signal) {
    return this.#json(mediaReads.round(this.project, round, part), "decodeMediaRound", {parent_id: round, part: part?.name ?? null}, signal).then(({data}) => data.item);
  }

  listRounds(query, signal) {
    return fetchAllRows(this.app.reader, cursor => mediaReads.rounds(this.project, query, cursor), "decodeMediaRounds", {project_id: this.project}, signal);
  }

  pageOf(round, view) {
    return {kind: "items", decoder: "decodeMediaItems", scope: {project_id: this.project, parent_id: round}, build: cursor => mediaReads.items(this.project, round, view, cursor)};
  }

  /** What the list asks for: the options, and the columns that the name of a take needs come by themselves. */
  listing(round = this.roundId, options = this.options, group = this.group) {
    return this.pageOf(round, listView(options, {sort: usualSort(this.header), sameAs: group && {item_id: group.item, field_ids: directionFields}}));
  }

  /** A visit of a round starts at the item that somebody asked for, or else at the first one that waits. It reads the saved options once. */
  begin(visit = {item: null, round: null}) { Object.assign(this, {visit, isRestored: false}); }

  /** The first visit of a page. When a desktop app built the page again after a dropped connection, it goes on where the page before ended. */
  #start() {
    const {state} = this.app, {place} = desktop();
    if (place) Object.assign(state, mediaPlace(place));
    this.begin({item: state.item, round: state.round, place});
  }

  /** The owner chose something on the open round. What a link still looks for there gives way. While another round opens, its start stays. A list is there at
   * once then, and a compass comes with the next read. */
  settle() {
    if (this.header?.summary.id !== this.roundId) return;
    this.visit = null;
    if (this.list && this.view !== "directions") this.isSearching = false;
  }

  /**
   * Reads the page. Nothing changes before all of it is here, so a failed read leaves the last good page. False when the server
   * is too old for it.
   */
  async load(signal, mode) {
    const {state} = this.app;
    if (this.project !== state.project) this.#reset(state.project);
    if (mode === "initial") this.#start();
    else if (mode === "enter") this.begin({item: state.item, round: state.round});
    if (!await this.#readRounds(signal)) return false;
    const header = await this.#openRound(signal);
    if (!header) return true;
    const isSame = mode === "passive" && this.header?.summary.id === header.summary.id;
    this.header = header;
    if (!this.isRestored) this.#restore(header);
    if (!await this.#readRound(isSame ? this.list : null, signal, mode)) return true;
    if (this.view !== "directions" && this.compass) this.compass.key = null; // It is old now, and is read again when the owner comes back to it.
    await this.details.refresh(signal);
    return true;
  }

  async #readRounds(signal) {
    const scope = {project_id: this.project}, types = cursor => mediaReads.types(this.project, cursor);
    try {
      const [kinds, live] = await Promise.all([fetchAllRows(this.app.reader, types, "decodeMediaTypes", scope, signal), this.listRounds({state: "live"}, signal)]);
      // Rounds of a retired type are history. They stand only under Retired types.
      Object.assign(this, {types: kinds, live: live.filter(round => !round.type_retired)});
      return true;
    } catch (error) {
      if (!isGone(error)) throw error;
      this.isOld = true;
      return false;
    }
  }

  /** The header of the open round. A round of a link can be gone. Then the first one that waits opens, and the page says why. */
  async #openRound(signal) {
    const {state} = this.app, first = firstRound(this.live)?.id ?? null, wanted = state.round;
    state.round ??= first;
    this.isGone = false;
    if (!state.round) return this.#nothing();
    try { return await this.readHeader(state.round, null, signal); }
    catch (error) {
      if (!isGone(error)) throw error;
      const isLink = this.visit?.round === wanted && !this.header && first && first !== wanted;
      if (!isLink) return this.#nothing(true);
      const round = this.visit.place ? "round that you had open" : "round of this link";
      Object.assign(state, {round: first, item: null});
      Object.assign(this, {visit: {item: null, round: null}, notice: {text: `The ${round} is no longer available. This is the next one.`}});
      return this.readHeader(first, null, signal);
    }
  }

  #nothing(gone = false) {
    Object.assign(this, {header: null, list: null, compass: null, isGone: gone});
    return null;
  }

  /** The saved options of a review type come back once in a visit. What a link set aside in the visit before does not count any more. */
  #restore({summary, fields}) {
    const {place} = this.visit ?? {}, valid = options => validated(options, fields, Object.keys(states)), saved = savedLists.read(this.project, summary.type_id);
    Object.assign(this, {type: summary.type_id, setAside: null, isRestored: true, options: valid(place?.options ?? saved)});
    if (!place) return;
    Object.assign(this, {setAside: place.setAside && valid(place.setAside), pickedTakes: place.picks});
    // The storage of the page before can be gone with it.
    if (!saved) this.save();
  }

  /** Saves the options of the list. A filter that rests stays the saved one. */
  save() { savedLists.write(this.project, this.type, this.setAside ? filteredLike(this.options, this.setAside) : this.options); }

  /** The list, and in Directions the compass. False while the search for the place before a dropped connection has to go on. */
  async #readRound(existing, signal, mode) {
    if (this.visit?.place) return this.#return.read(existing, signal, mode);
    this.isSearching = false;
    await this.readList(existing, signal, mode);
    if (this.visit) await this.#arrive(signal);
    else if (!existing && !this.current && !(this.currentId && await this.shows(this.currentId, signal))) this.app.state.item = this.first();
    this.learnListed();
    if (this.view === "directions") await this.readCompass(signal);
    return true;
  }

  /** False without room for the first page, and for a second one when the group of the list is gone. */
  async readList(existing, signal, mode, part = new ReadPart()) {
    const read = (from, how) => loadSurfacePage(this.app.reader, this.listing(), from, how, signal, part);
    if (!part.hasRoom()) return false;
    try { this.list = await read(existing, existing ? "passive" : mode); }
    catch (error) {
      if (!isGone(error) || !this.group) throw error;
      // The item that stood for the direction group is gone.
      this.loseGroup();
      if (!part.hasRoom()) return false;
      this.list = await read(null, "filter");
    }
    return true;
  }

  /** The first item of the loaded rows that waits, else the first one of all. */
  first() { return (this.rows.find(({disposition}) => isWaiting(disposition)) ?? this.rows[0])?.id ?? null; }

  /**
   * The start of a visit: the item that somebody asked for, else the first one that waits. The visit has arrived only when the item is found,
   * so after a failed read the next one looks again. A later refresh never moves the owner's item.
   */
  async #arrive(signal) {
    const {visit} = this, isFound = Boolean(visit.item) && await this.#find(visit.item, signal);
    if (!isFound) await this.#loadWaiting(signal);
    if (this.visit !== visit) return;
    this.visit = null;
    if (visit.item && !isFound && !this.notice) this.notice = {text: "The item of this link is no longer in this round."};
    const item = isFound ? visit.item : this.first();
    this.app.state.item = item;
    this.landing = item === this.rows[0]?.id ? "top" : item;
  }

  /** Items of the open round as they are now, without those that are gone. */
  async rowsOf(items, signal) {
    const read = item => this.#json(mediaReads.item(this.project, this.roundId, item), "decodeMediaItem", {parent_id: this.roundId, object_id: item}, signal)
      .then(({data}) => data.item.summary, error => { if (!isGone(error)) throw error; });
    return (await Promise.all([...new Set(items.filter(Boolean))].map(read))).filter(Boolean);
  }

  loseGroup() { Object.assign(this, {group: null, notice: {text: "That group is no longer there. This is the current list."}}); }

  /** Loads further pages until one has an item that waits. The counts of the round tell whether the list has any. */
  async #loadWaiting(signal) {
    const {disposition} = this.options, names = Object.keys(states).filter(name => isWaiting(name) && (!disposition || disposition === name));
    if (names.some(name => this.counts[name] !== "0")) await this.loadUntil(row => isWaiting(row.disposition), signal);
  }

  /** Reads on until the list has a wanted row: at most 30 pages, or as long as the `part` of a search has room. */
  async loadUntil(isWanted, signal, part) {
    for (let pages = 0; this.list.next && (part ? part.hasRoom(this.list.next) : pages < searchPages) && !this.rows.some(isWanted); pages += 1) {
      const before = this.list;
      this.list = await fetchLoadedPages(this.app.reader, this.listing(), before, signal, true, part);
      if (part && !isFurther(this.list, before)) return;
    }
  }

  /** Brings an item that somebody asked for into the list. A saved filter that hides it is set aside for this visit and stays saved. */
  async #find(item, signal) {
    const isItem = row => row.id === item;
    if (this.rows.some(isItem)) return true;
    const shown = await this.shows(item, signal);
    if (shown === null) return false;
    if (!shown) await this.#showAll(signal);
    await this.loadUntil(isItem, signal);
    return this.rows.some(isItem);
  }

  /** The filter and the list change together, so a failed read leaves both as they were. A filter that rests already goes on to rest. */
  async #showAll(signal) {
    const options = filteredLike(this.options, defaultOptions), list = await loadSurfacePage(this.app.reader, this.listing(this.roundId, options, null), null, "filter", signal);
    Object.assign(this, {setAside: hasFilter(this.options) ? this.options : this.setAside, options, group: null, list});
  }

  /** Whether the list shows an item. Null when the round does not have it. */
  async shows(item, signal) {
    if (!this.list.next && !hasFilter(this.options) && !this.group) return null;
    const view = listView(this.options, {sameAs: this.group && {item_id: this.group.item, field_ids: directionFields}});
    try {
      const {data} = await this.#json(mediaReads.counts(this.project, this.roundId, view, item), "decodeMediaCounts", {parent_id: this.roundId, object_id: item}, signal);
      return data.item.item.shown;
    } catch (error) {
      if (isGone(error)) return null;
      throw error;
    }
  }

  /** The groups of the list. After a dropped connection a filter can hide the chosen one, which then comes by itself. */
  learnListed() {
    this.learnGroups(this.rows);
    if (this.group && !this.catalog.has(this.group.key)) this.catalog.set(this.group.key, this.group);
  }

  /** The groups in the order of the round, as far as it was looked through. Those that were known before stay as they are. */
  mergeGroups() {
    const known = this.catalog;
    this.catalog = new Map(this.scan.groups);
    for (const [key, group] of known) this.catalog.set(key, group);
  }

  learnGroups(rows) {
    for (const row of rows) {
      const group = groupOf(row);
      if (group && !this.catalog.has(group.key)) this.catalog.set(group.key, group);
    }
  }

  /** The group of the compass: the chosen one, else that of the current item. */
  get compassGroup() { return this.group ?? groupOf(this.current ?? this.rows[0]) ?? [...this.catalog.values()][0] ?? null; }

  /** What the compass shows now: its group, and the filter that dims a part of it. */
  get compassKey() { return JSON.stringify([this.compassGroup?.key, filteredLike({}, this.options)]); }

  /** A read of the group of the compass. `before` goes on when it is one of the same group and filter. */
  compassRead(before = null) {
    const {compassGroup: group, compassKey, options, roundId} = this, key = JSON.stringify([roundId, group?.item, compassKey]);
    if (!group || before?.key === key) return group && before;
    const list = wanted => this.pageOf(roundId, listView(wanted, {sameAs: {item_id: group.item, field_ids: directionFields}}));
    return new GroupRead(this.app.reader, key, list(defaultOptions), hasFilter(options) ? list(filteredLike(defaultOptions, options)) : null);
  }

  /** All takes of one group. A filter makes no hole, because that would look like a missing take. */
  async readCompass(signal) {
    if (!await this.goOnCompass(signal, this.compassRead(), new ReadPart(Infinity, Infinity))) throw new TemporaryReadFailure("A page of the group failed");
  }

  /** False when `part` ended before the group did. The compass stays as it was then. */
  async goOnCompass(signal, read, part) {
    const {compassGroup: group, compassKey: key} = this;
    if (read && !await read.read(signal, part)) return false;
    this.learnGroups(read?.rows ?? []);
    this.compass = read && {group, key, rows: read.rows, dim: read.dim, ...compassOf(read.rows)};
    return true;
  }

  /** Every read behind the page. A live change of one of them reads the page again. */
  paths() {
    const {project, roundId} = this, listed = [mediaReads.types(project, null), mediaReads.rounds(project, {state: "live"}, null)];
    if (!roundId || !this.header) return listed;
    return [...listed, mediaReads.round(project, roundId), ...(this.list?.loadedPaths ?? []), ...this.details.paths()];
  }

  /** Whether a change of tickets concerns a ticket that the page names. A change without IDs can concern any. */
  touches({all, changes, tickets, ticketScopeComplete}) {
    const classes = changes.get(this.selector);
    if (all || !this.header || !classes?.has("tickets")) return Boolean(all);
    if (ticketScopeComplete?.get(this.selector) !== true) return true;
    const shown = [this.header.summary, ...this.live, ...this.rows].map(record => record.task?.id), named = tickets?.get(this.selector);
    return [...shown, ...this.header.result.tickets.map(task => task.id)].some(id => id && named?.has(id));
  }
}
