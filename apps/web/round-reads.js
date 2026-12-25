/* What the Media review page reads: the rounds of a project, the open one with its list, and the takes of a direction group. It draws nothing. */
import {compassOf, directionFields, groupOf, hasDirections} from "./direction-groups.js";
import {isWaiting, states} from "./glyphs.js";
import {Lane, fetchAllRows, fetchLoadedPages, loadSurfacePage} from "./loader.js";
import {PageSettings, defaultOptions, filteredLike, hasFilter, listView, savedLists, validated} from "./media-options.js";
import {mediaReads} from "./media-routes.js";
import {ReadRefused} from "./read.js";
import {RoundDetails} from "./round-details.js";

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

  constructor(app) {
    this.app = app;
    this.details = new RoundDetails(this);
    this.#reset(null);
  }

  #reset(project) {
    this.project = project;
    Object.assign(this, {types: [], live: [], header: null, list: null, options: defaultOptions, setAside: null, group: null, compass: null,
      notice: null, isGone: false, isLoadingMore: false, moreError: null, landing: null, visit: null, type: null, isGroupPaused: null});
    /** The take that the owner picked for a direction with several. */
    this.pickedTakes = new Map();
    this.catalog = new Map();
    this.details.clear();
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
  listing(round = this.roundId, options = this.options) {
    return this.pageOf(round, listView(options, {sort: usualSort(this.header), sameAs: this.group && {item_id: this.group.item, field_ids: directionFields}}));
  }

  /**
   * Reads the page. Nothing changes before all of it is here, so a failed read leaves the last good page. False when the server
   * is too old for it.
   */
  async load(signal, mode) {
    const {state} = this.app;
    if (this.project !== state.project) this.#reset(state.project);
    if (mode === "enter" || mode === "initial") this.visit = {item: state.item, round: state.round};
    if (!await this.#readRounds(signal)) return false;
    const header = await this.#openRound(signal);
    if (!header) return true;
    const isSame = mode === "passive" && this.header?.summary.id === header.summary.id;
    this.header = header;
    if (!isSame && this.type !== header.summary.type_id) this.#restore(header);
    await this.#readList(isSame ? this.list : null, signal, mode);
    if (this.view === "directions") await this.readCompass(signal);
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
      Object.assign(state, {round: first, item: null});
      Object.assign(this, {visit: {item: null, round: null}, notice: {text: "The round of this link is no longer available. This is the next one."}});
      return this.readHeader(first, null, signal);
    }
  }

  #nothing(gone = false) {
    Object.assign(this, {header: null, list: null, compass: null, isGone: gone});
    return null;
  }

  /** The saved options of a review type come back once in a visit. */
  #restore({summary, fields}) {
    this.type = summary.type_id;
    this.setAside = null;
    this.options = validated(savedLists.read(this.project, this.type), fields, Object.keys(states));
  }

  async #readList(existing, signal, mode) {
    try { this.list = await loadSurfacePage(this.app.reader, this.listing(), existing, existing ? "passive" : mode, signal); }
    catch (error) {
      if (!isGone(error) || !this.group) throw error;
      // The item that stood for the direction group is gone.
      Object.assign(this, {group: null, notice: {text: "That group is no longer there. This is the current list."}});
      this.list = await loadSurfacePage(this.app.reader, this.listing(), null, "filter", signal);
    }
    this.learnGroups(this.rows);
    if (this.visit) await this.#arrive(signal);
    else if (!existing && !this.current && !(this.currentId && await this.#shows(this.currentId, signal))) this.app.state.item = this.#first();
  }

  /** The first item of the list that waits, else its first one. */
  #first() { return (this.rows.find(({disposition}) => isWaiting(disposition)) ?? this.rows[0])?.id ?? null; }

  /** The start of a visit: the item that somebody asked for, else the first one that waits. A later refresh never moves the owner's item. */
  async #arrive(signal) {
    const asked = this.visit.item;
    this.visit = null;
    if (asked && await this.#find(asked, signal)) return;
    if (asked && !this.notice) this.notice = {text: "The item of this link is no longer in this round."};
    const waiting = [...(hasFilter(this.options) ? [] : this.marks), ...this.rows].find(({disposition}) => isWaiting(disposition));
    if (waiting && await this.#find(waiting.id, signal)) return;
    this.app.state.item = this.#first();
  }

  /** Brings an item that somebody asked for into the list. A saved filter that hides it is set aside for this visit and stays saved. */
  async #find(item, signal) {
    if (!this.rows.some(row => row.id === item)) {
      const shown = await this.#shows(item, signal);
      if (shown === null) return false;
      if (!shown) {
        Object.assign(this, {setAside: this.options, options: filteredLike(this.options, defaultOptions), group: null});
        this.list = await loadSurfacePage(this.app.reader, this.listing(), null, "filter", signal);
      }
      for (let pages = 0; this.list.next && pages < searchPages && !this.rows.some(row => row.id === item); pages += 1) {
        this.list = await fetchLoadedPages(this.app.reader, this.listing(), this.list, signal, true);
      }
    }
    if (!this.rows.some(row => row.id === item)) return false;
    Object.assign(this.app.state, {item});
    this.landing = item === this.rows[0].id ? "top" : item;
    return true;
  }

  /** Whether the list shows an item. Null when the round does not have it. */
  async #shows(item, signal) {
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

  learnGroups(rows) {
    for (const row of rows) {
      const group = groupOf(row);
      if (group && !this.catalog.has(group.key)) this.catalog.set(group.key, group);
    }
  }

  /** The group of the compass: the chosen one, else that of the current item. */
  get compassGroup() { return this.group ?? groupOf(this.current ?? this.rows[0]) ?? [...this.catalog.values()][0] ?? null; }

  /** All takes of one group. No filter counts here, because a hole would look like a missing take. */
  async readCompass(signal) {
    const group = this.compassGroup;
    if (!group) return void (this.compass = null);
    const view = listView(defaultOptions, {sameAs: {item_id: group.item, field_ids: directionFields}});
    const {build, decoder, scope} = this.pageOf(this.roundId, view);
    const rows = await fetchAllRows(this.app.reader, build, decoder, scope, signal);
    this.compass = {group, rows, ...compassOf(rows)};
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
