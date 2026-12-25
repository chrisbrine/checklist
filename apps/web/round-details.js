/* What a card or the details pane reads on a press: an item with all its suggestions, past approved examples, and the long lists of a round. */
import {Lane, failureText, interrupted, settledFailure} from "./loader.js";
import {itemDetails, roundDetails} from "./media-details.js";
import {mediaReads} from "./media-routes.js";
import {CursorReset} from "./read.js";

/** One press looks on until it has this many more examples to show, or until nothing is left. */
const examplesWanted = 4;

export class RoundDetails {
  constructor(rounds) {
    this.rounds = rounds;
    this.app = rounds.app;
    this.lane = new Lane();
    this.clear();
  }

  clear() {
    this.abort();
    /** Items with all their suggestions, and the open ones. */
    this.items = new Map();
    this.openAdvice = new Set();
    this.openHints = new Set();
    this.examples = new Map();
    this.lists = {directions: null, tickets: null};
  }

  abort() {
    this.lane.abort();
    for (const {lane} of this.examples?.values() ?? []) lane.abort();
  }

  #draw() { this.app.main.render("passive"); }

  async #readItem(row, signal) {
    const {rounds} = this, scope = {project_id: rounds.project, parent_id: row.round_id, object_id: row.id};
    const {data} = await this.app.reader.json(mediaReads.item(rounds.project, row.round_id, row.id), "decodeMediaItem", scope, signal);
    this.items.set(row.id, {data: data.item, error: null});
    return data.item;
  }

  toggleHint(row) {
    if (!this.openHints.delete(row.id)) this.openHints.add(row.id);
    this.#draw();
  }

  /** Opens or closes all current suggestions of an item. */
  async toggleAdvice(row) {
    if (this.openAdvice.delete(row.id)) return this.#draw();
    this.openAdvice.add(row.id);
    this.#draw();
    try { await this.app.run(this.lane, signal => this.#readItem(row, signal)); }
    catch (error) {
      if (interrupted(error)) return undefined;
      this.items.set(row.id, {data: null, error: failureText(error)});
    }
    return this.#draw();
  }

  /** A live change reads the open suggestions again. An item that left the round closes them. */
  async refresh(signal) {
    for (const id of [...this.openAdvice]) {
      const row = this.rounds.rows.find(one => one.id === id);
      if (row) await this.#readItem(row, signal);
      else this.openAdvice.delete(id);
    }
    this.lists = {directions: null, tickets: null};
  }

  paths() {
    const {project, roundId} = this.rounds;
    return [...this.openAdvice].map(id => mediaReads.item(project, roundId, id));
  }

  /** Past approved examples of a card. Closing them ends their reads. */
  toggleExamples(row) {
    const open = this.examples.get(row.id);
    if (open) {
      open.lane.abort();
      this.examples.delete(row.id);
      return this.#draw();
    }
    this.examples.set(row.id, {rows: [], next: null, isLooking: false, error: null, lane: new Lane()});
    return this.lookForExamples(row);
  }

  /**
   * Follows the cursors until some more examples are there or none is left. A page can be short or empty and still lead on,
   * because its cursor counts the places that the server checked. Each read ends at least one place, so the run ends by itself.
   */
  async lookForExamples(row) {
    const found = this.examples.get(row.id), wanted = found.rows.length + examplesWanted;
    Object.assign(found, {isLooking: true, error: null});
    this.#draw();
    try {
      do await this.#nextExamples(row, found);
      while (found.next && found.rows.length < wanted && this.examples.get(row.id) === found);
    } catch (error) {
      if (interrupted(error) && this.examples.get(row.id) !== found) return;
      found.error = error?.name === "AbortError" ? null : failureText(error);
    }
    found.isLooking = false;
    if (this.examples.get(row.id) === found) this.#draw();
  }

  async #nextExamples(row, found) {
    const {project, roundId} = this.rounds, cursor = found.next;
    const {data, reset} = await this.app.run(found.lane, signal => this.app.reader.page(next => mediaReads.examples(project, roundId, row.id, [], next), cursor,
      "decodeMediaExamples", {project_id: project, parent_id: roundId, object_id: row.id}, signal));
    if (!reset && data.has_more && data.next_cursor === cursor) throw new Error("The cursor of the examples does not move");
    const known = new Set(reset ? [] : found.rows.map(example => example.id));
    found.rows = [...(reset ? [] : found.rows), ...data.rows.filter(example => !known.has(example.id))];
    found.next = data.has_more ? data.next_cursor : null;
  }

  /** Makes the nodes of the details pane for one item, when the pane has the place for them. Its pictures load only there. */
  async itemPane(signal, {row}) {
    const item = await this.#readItem(row, signal);
    return () => itemDetails(item, this.rounds);
  }

  itemPath({row}) { return mediaReads.item(this.rounds.project, row.round_id, row.id); }

  /** One of the two long lists of a round: what the header has, and the parts that were read after it. */
  list(name) {
    const {header} = this.rounds, first = name === "tickets"
      ? {rows: header.result.tickets, next: header.result.more_tickets} : {rows: header.directions, next: header.more_directions};
    return this.lists[name] ?? {...first, error: null};
  }

  /** Reads the next part of one of the two lists. After a change the header comes again, and its lists start over. */
  async moreOf(name) {
    const {rounds, app} = this, {view} = app.detail, before = this.list(name);
    try {
      const item = await app.run(this.lane, signal => rounds.readHeader(rounds.roundId, {name, cursor: before.next}, signal));
      const part = name === "tickets" ? {rows: item.result.tickets, next: item.result.more_tickets} : {rows: item.directions, next: item.more_directions};
      const known = new Set(before.rows.map(row => row.id));
      this.lists[name] = {rows: [...before.rows, ...part.rows.filter(row => !known.has(row.id))], next: part.next, error: null};
    } catch (error) {
      if (interrupted(error)) return undefined;
      if (error instanceof CursorReset) return app.main.load("passive");
      this.lists[name] = {...before, error: failureText(error)};
      if (settledFailure(error)) this.lists[name].next = null;
    }
    return app.detail.view === view ? app.detail.load("passive") : undefined;
  }

  roundPane() { return this.rounds.header ? roundDetails(this.rounds) : []; }
}
