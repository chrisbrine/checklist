/* The two menus of Media review: which round, and how to see it. On the desktop the second one also leads to the native sheets of the round. */
import {button, el, note} from "./dom.js";
import {glyph} from "./glyphs.js";
import {Lane, failureText, interrupted, nextCursor} from "./loader.js";
import {day} from "./media-cards.js";
import {ticketCount} from "./media-details.js";
import {desktop, generalSheets, roundSheets} from "./media-host.js";
import {maxColumns, suggestionFilters, toggledColumn} from "./media-options.js";
import {mediaReads} from "./media-routes.js";
import {Popover, menuHead, menuRow} from "./popover.js";

/** With more rounds than this a search field helps. */
const manyRounds = 12;

function option(value, text, current) {
  return el("option", {text, attrs: {value, selected: value === current}});
}

function setting(label, key, current, choices, onChange) {
  return el("label", {className: "setting"}, el("span", {text: label}),
    el("select", {className: "pick", data: {key: `option:${key}`}, on: {change: event => onChange(event.currentTarget.value)}}, ...choices.map(([value, text]) => option(value, text, current))));
}

function flip(label, key, isOn, onChange) {
  return el("button", {className: "setting", attrs: {type: "button", role: "switch", "aria-checked": isOn ? "true" : "false"}, data: {key: `option:${key}`}, on: {click: () => onChange(!isOn)}},
    el("span", {text: label}), el("span", {className: "switch", attrs: {"aria-hidden": "true"}}));
}

/** The list of rounds: what waits first, then the rest, and history folded away. */
class RoundList {
  #type = "";
  #text = "";
  #open = new Map();

  constructor(rounds) { this.rounds = rounds; }

  reset() {
    for (const {lane} of this.#open.values()) lane.abort();
    [this.#type, this.#text] = ["", ""];
    this.#open.clear();
  }

  #row(round) {
    const waiting = Number(round.waiting_count), total = Number(round.item_count), {rounds} = this;
    const sign = waiting ? "wait" : {draft: "draft", canceled: "out"}[round.state] ?? "accept";
    const end = waiting ? `${waiting} waiting` : round.state === "draft" ? "No files yet" : round.state === "open" ? `${total} of ${total}` : {closed: "Closed", canceled: "Canceled", archived: "Archived"}[round.state];
    return menuRow({key: `round:${round.id}`, sign: el("span", {className: sign}, glyph(sign)), title: round.title, detail: round.type_title, end, isOn: round.id === rounds.roundId}, () => {
      this.menu.close();
      void rounds.open(round.id);
    });
  }

  #matches(round) {
    return !round.type_retired && (!this.#type || round.type_id === this.#type) && round.title.toLowerCase().includes(this.#text.toLowerCase());
  }

  #filters(live) {
    const kinds = this.rounds.types.filter(type => type.enabled || live.some(round => round.type_id === type.id)).map(type => [type.id, type.title]);
    const search = el("input", {className: "menu-search", attrs: {type: "search", placeholder: "Find a round", "aria-label": "Find a round", value: this.#text}, data: {key: "rounds:search"},
      on: {input: event => { this.#text = event.currentTarget.value; this.menu.refresh(); }}});
    return [kinds.length > 1 ? setting("Review type", "type", this.#type, [["", "All types"], ...kinds], value => { this.#type = value; this.menu.refresh(); }) : null, live.length > manyRounds ? search : null];
  }

  /** Reads one more page of a folded part. Rounds of a retired type can have any state, so both lists are read. */
  async #read(key, query) {
    const {rounds, menu} = this, part = this.#open.get(key), {app, project} = rounds;
    Object.assign(part, {isReading: true, error: null});
    menu.refresh();
    try {
      const {data} = await app.run(part.lane, signal => app.reader.page(cursor => mediaReads.rounds(project, query, cursor), part.next, "decodeMediaRounds", {project_id: project}, signal));
      const live = query.type && !part.rows.length ? await app.run(part.lane, signal => rounds.listRounds({...query, state: "live"}, signal)) : [];
      const known = new Set(part.rows.map(row => row.id));
      Object.assign(part, {rows: [...part.rows, ...live, ...data.rows].filter(row => !known.has(row.id) || part.rows.includes(row)), next: nextCursor("rounds", data)});
    } catch (error) { if (!interrupted(error)) part.error = failureText(error); }
    part.isReading = false;
    menu.refresh();
  }

  #fold(key, title, query) {
    const part = this.#open.get(key), toggle = () => {
      if (part) this.#open.delete(key);
      else {
        this.#open.set(key, {rows: [], next: null, error: null, isReading: false, lane: new Lane()});
        return void this.#read(key, query);
      }
      return this.menu.refresh();
    };
    const line = menuRow({key: `fold:${key}`, title, end: glyph("down")}, toggle);
    line.setAttribute("aria-expanded", part ? "true" : "false");
    if (!part) return [line];
    const isEmpty = !part.rows.length && !part.isReading && !part.error;
    return [line, el("div", {className: "menu-part"}, ...part.rows.filter(round => query.type || this.#matches(round)).map(round => this.#row(round)), isEmpty ? note("No rounds.", "quiet small") : null,
      part.isReading ? note("Loading…", "quiet small") : null, part.error ? note(part.error, "warning") : null,
      part.next && !part.isReading ? button("More rounds", () => void this.#read(key, query), {className: "link", data: {key: `more:${key}`}}) : null)];
  }

  #retired() {
    const kinds = this.rounds.types.filter(type => type.state === "retired"), isOpen = this.#open.has("retired");
    if (!kinds.length) return [];
    const line = menuRow({key: "fold:retired", title: "Retired types", end: [String(kinds.length), glyph("down")]}, () => {
      if (!this.#open.delete("retired")) this.#open.set("retired", {lane: new Lane()});
      this.menu.refresh();
    });
    line.setAttribute("aria-expanded", isOpen ? "true" : "false");
    return [line, isOpen ? el("div", {className: "menu-part"}, ...kinds.flatMap(type => this.#fold(`type:${type.id}`, type.title, {type: type.id, state: "earlier"}))) : null];
  }

  build() {
    const {live} = this.rounds, shown = live.filter(round => this.#matches(round)), waits = round => Number(round.waiting_count) > 0;
    const groups = [["Waiting for you", shown.filter(waits)], ["Open, nothing waiting", shown.filter(round => round.state === "open" && !waits(round))], ["Draft", shown.filter(round => round.state === "draft" && !waits(round))]];
    return [...this.#filters(live), ...groups.filter(([, rows]) => rows.length).flatMap(([title, rows]) => [menuHead(title), ...rows.map(round => this.#row(round))]),
      shown.length ? null : note(live.length ? "No round matches." : "No open round.", "quiet small"), el("hr"),
      ...this.#fold("earlier", "Earlier rounds", {state: "earlier"}), ...this.#retired()];
  }
}

function listOptions(rounds) {
  const {options, header} = rounds, fields = header.fields.map(field => [field.id, field.label]), set = name => value => void rounds.setOptions({[name]: value});
  const sorts = [["", "Usual order"], ["order", "Round order"], ["title", "Title"], ["-title", "Title, descending"], ...fields.flatMap(([id, label]) => [[`field:${id}`, label], [`-field:${id}`, `${label}, descending`]])];
  const columns = el("details", {className: "columns", attrs: {open: rounds.showsColumns}, on: {toggle: event => { rounds.showsColumns = event.currentTarget.open; }}},
    el("summary", {className: "setting", data: {key: "option:columns"}}, el("span", {text: "Columns"}), el("span", {className: "quiet", text: options.columns.length ? `${options.columns.length} shown` : "None"})),
    ...fields.map(([id, label]) => el("label", {className: "column"}, el("input", {attrs: {type: "checkbox", checked: options.columns.includes(id), disabled: !options.columns.includes(id) && options.columns.length >= maxColumns},
      data: {key: `column:${id}`}, on: {change: () => void rounds.setOptions(toggledColumn(options, id))}}), el("span", {text: label}))));
  return [menuHead("This list"), setting("Sort", "sort", options.sort, sorts, set("sort")), setting("Group by", "group", options.group, [["", "None"], ...fields], set("group")),
    setting("Then by", "subgroup", options.subgroup, [["", "None"], ...fields], set("subgroup")), setting("Suggestions", "suggestions", options.suggestions, suggestionFilters, set("suggestions")),
    fields.length ? columns : null, flip("With notes only", "notes", options.hasNote, set("hasNote"))];
}

function pageOptions(page) {
  const {settings} = page.rounds, set = name => value => page.setSetting({[name]: value});
  return [menuHead("This page"), setting("Backdrop", "backdrop", settings.backdrop, [["neutral", "Neutral gray"], ["light", "Light"], ["dark", "Dark"]], set("backdrop")),
    flip("Single-key shortcuts", "keys", settings.hasKeys, set("hasKeys")),
    menuRow({key: "option:help", title: "List of keys", end: "?"}, () => page.showKeys())];
}

const otherStates = {
  draft: "Group decisions and Close appear in an open round.", open: "Intake and Publish appear in a draft round. Archive and Delete appear in a closed one.",
  closed: "A closed round takes no decisions and sends no result.", canceled: "A canceled round takes no decisions.", archived: "An archived round is history.",
};

/** The receipt of a closed round, also for a reader in a browser. */
function receiptRow(page) {
  const {result, summary} = page.rounds.header;
  if (["draft", "open"].includes(summary.state)) return null;
  const end = result.sent_at ? [day(result.sent_at), Number(result.ticket_count) ? ` · ${ticketCount(result)}` : ""].join("") : null;
  return menuRow({key: "option:receipt", title: result.sent_at ? "Result sent" : "The result was not sent before this round closed", end}, () => { page.menus.options.close(); page.openRound(null); });
}

function roundOptions(page) {
  const {rounds} = page, {state} = rounds.header.summary, receipt = receiptRow(page), hasSheets = desktop().can("round_sheets");
  const rows = sheets => sheets.map(([sheet, title, tone]) => menuRow({key: `sheet:${sheet}`, title, isDanger: tone === "danger"}, () => page.openSheet(sheet)));
  if (!hasSheets) return receipt ? [menuHead("This round"), receipt] : [];
  return [menuHead("This round"), receipt, ...(rounds.isHistory ? [] : rows(roundSheets[state])), menuHead("Media review"), ...rows(generalSheets),
    el("p", {className: "micro quiet", text: rounds.isHistory ? "A retired review type takes no changes." : otherStates[state]})];
}

export function roundMenus(page) {
  const announce = text => page.app.notify(text), list = new RoundList(page.rounds);
  const rounds = new Popover({name: "rounds", label: "Choose a round", announce}, () => list.build());
  const options = new Popover({name: "options", label: "Options", edge: "right", announce}, () => {
    const mine = roundOptions(page);
    return [el("div", {className: "menu-column"}, ...listOptions(page.rounds), ...pageOptions(page)), mine.length ? el("div", {className: "menu-column"}, ...mine) : null];
  });
  list.menu = rounds;
  return {rounds, options, refresh() { rounds.refresh(); if (page.rounds.header) options.refresh(); }, clear() { list.reset(); rounds.clear(); options.clear(); }};
}
