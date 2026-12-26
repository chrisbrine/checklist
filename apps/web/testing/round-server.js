/* Test-only: the seven Media review reads of the gateway, from rounds that a test writes down. The rules are those of
 * docs/server/shared-ui-design.md, "Read contract": 50 rows a page, cursors that end with a change, counts over the whole round. */
import {createHash} from "node:crypto";
import {projectSelector} from "../routes.js";

const pageRows = 50, listPart = 50, examplePlaces = 4, marksLimit = 200;
export const project = "project-one";
const root = `/v1/projects/${projectSelector(project)}/media`;
const time = (minutes = 0) => new Date(Date.UTC(2026, 11, 24, 18, minutes)).toISOString();

const names = {kind: "Kind", character: "Character", animation_label: "Action", direction: "Direction", take: "Take", frame_rate: "Rate", mood: "Mood"};
const field = id => ({id, label: names[id] ?? id, kind: "short_text", choices: []});
const slot = (id, label, kind) => ({id, label, kind});

/** The two review types of the owner's project: looping takes with directions, and still pictures. */
export const takeType = {
  id: "takes", title: "Animation takes", layout: {kind: "video_compare", loops: true, review_in_draft: false, frame_rate: null, frame_rate_field_id: "frame_rate", primary_slot_id: "take",
    reference_slot_ids: ["model_sheet", "reference"]},
  fields: ["character", "animation_label", "direction", "take", "frame_rate"].map(field),
  slots: [slot("take", "Take", "video"), slot("model_sheet", "Model sheet", "image"), slot("reference", "Earlier take", "video")],
};
export const stillType = {
  id: "looks", title: "Character and scene looks", layout: {kind: "image_compare", loops: false, review_in_draft: false, frame_rate: null, frame_rate_field_id: null, primary_slot_id: "image",
    reference_slot_ids: ["approved"]},
  fields: ["kind", "mood"].map(field), slots: [slot("image", "Picture", "image"), slot("approved", "Approved picture", "image")],
};
export const typeOf = (kind, layout, more = {}) => ({id: kind, title: kind, layout: {kind, loops: false, review_in_draft: false, frame_rate: null, frame_rate_field_id: null, primary_slot_id: null, reference_slot_ids: [], ...layout}, fields: [], slots: [], ...more});

/** A file of an item. The server sends its bytes, whatever its name is, and the list never contains them. */
export function file(name, bytes, more = {}) {
  const record = {reference_id: more.id ?? name, version: "1", sha256: createHash("sha256").update(bytes ?? "").digest("hex"), size: String(bytes?.length ?? 0), filename: name, candidate: null, reference: null, take: true, ...more.file};
  return Object.defineProperty(record, "bytes", {value: bytes, enumerable: false});
}
export const reference = (name, bytes, place, label, id = name) => file(name, bytes, {id, file: {reference: {place, label}, take: false}});

export const suggest = (id, disposition, note = "", more = {}) => ({id, disposition, note, source: "agent", candidate: null, author: null, ...more});

/** One item as the item read gives it. `facts` are its metadata, `advice` its suggestions with the newest first. */
export function item(id, {title = id, facts = {}, files = [], advice = [], disposition = "pending", candidates = 1, decision = null, ...more} = {}) {
  return {id, title, facts, files, advice: advice.map((one, at) => (one.suggestion ? one : {id: one.id, suggestion: one, created_at: time(50 - at), state: "current"})), disposition, candidates, decision, ...more};
}

export function round(id, {title = id, type = takeType, state = "open", items = [], ...more} = {}) {
  return {id, title, type, state, items, rubric: "", directions: [], result: {sent_at: null, tickets: [], unsent: "0", without_ticket: "0"}, task: null, ...more};
}

const waits = one => ["pending", "stale"].includes(one.disposition);
const live = one => ["draft", "open"].includes(one.state);

function summary(one) {
  return {id: one.id, project_id: project, revision: String(one.revision ?? 1), type_id: one.type.id, type_title: one.type.title, type_retired: Boolean(one.type.retired), title: one.title, state: one.state,
    item_count: String(one.items.length), waiting_count: String(live(one) ? one.items.filter(waits).length : 0), task: one.task, created_at: one.created_at ?? time()};
}

function layoutRate({type, items}, one) {
  const rate = Number(one.facts.frame_rate ?? type.layout.frame_rate);
  return items && rate >= 1 && rate <= 240 ? rate : null;
}

/** Like the server: an accepted choice always names the place of its candidate, also of an only one. */
const placed = (one, choice) => (choice?.disposition === "accepted" && one.candidates === 1 ? {...choice, candidate: 1} : choice);
/** Like the server: with several candidates a comparison file or text also names the candidate that brings it. It is still no candidate. */
const brought = (one, parts) => parts.map(part => (one.candidates > 1 && part.reference && !part.candidate ? {...part, candidate: 1} : part));
const adviceOf = one => one.advice.map(advice => ({...advice, suggestion: placed(one, advice.suggestion)}));

function row(one, owner, view) {
  const current = adviceOf(one).filter(({state}) => state === "current"), wanted = new Set([...(view?.columns ?? []), "character", "animation_label", "direction", "take"]);
  const path = (view?.group_by ?? []).map((id, depth, all) => ({field_id: id, value: one.facts[id] ?? null,
    item_count: String(owner.items.filter(other => all.slice(0, depth + 1).every(key => other.facts[key] === one.facts[key])).length)}));
  return {id: one.id, project_id: project, round_id: owner.id, revision: String(one.revision ?? 1), target_id: one.target ?? `target-${one.id}`, title: one.title, order: String(owner.items.indexOf(one)), disposition: one.disposition,
    published: owner.state !== "draft", ready: true, metadata: Object.entries(one.facts).filter(([id]) => !view || wanted.has(id)).map(([id, value]) => ({field_id: id, value})), group_path: path, hint: one.hint ?? null, task: one.task ?? null,
    review: {round_title: owner.title, candidates: one.candidates, frame_rate: layoutRate(owner, one), suggestion: current[0]?.suggestion ?? null}, advice_count: current.length,
    advised_candidates: [...new Set(current.filter(({suggestion}) => suggestion.disposition === "accepted" && suggestion.candidate).map(({suggestion}) => suggestion.candidate))],
    originals: brought(one, one.files), missing: one.missing ?? [], texts: brought(one, one.texts ?? []), decision: placed(one, one.decision), private_note: "never shown"};
}

const states = ["pending", "accepted", "changes_requested", "needs_look", "stale", "excluded"];
const passes = {has: count => count > 0, none: count => count === 0};

function matches(view, owner, {isCount = false} = {}) {
  const same = view.same_as && owner.items.find(one => one.id === view.same_as.item_id);
  if (view.same_as && !same) return null;
  return owner.items.filter(one => {
    const current = one.advice.filter(({state}) => state === "current");
    return (isCount || !view.dispositions?.length || view.dispositions.includes(one.disposition)) && (!same || view.same_as.field_ids.every(id => one.facts[id] === same.facts[id]))
      && (passes[view.suggestions]?.(current.length) ?? (view.suggestions !== "no_changes_requested" || !current.some(({suggestion}) => suggestion.disposition === "changes_requested")))
      && (!view.has_note || Boolean(one.decision?.note || current.some(({suggestion}) => suggestion.note)));
  });
}

/** Groups come first, as in the statement of the server, and the order counts inside them. */
function sorted(rows, {sort = [], group_by: groups = []}) {
  const inOrder = ordered(rows, sort), compare = (a, b) => groups.map(id => Buffer.compare(Buffer.from(String(a.facts[id] ?? "")), Buffer.from(String(b.facts[id] ?? "")))).find(Boolean) ?? 0;
  return [...inOrder].sort(compare);
}

function ordered(rows, sort) {
  const [by = {key: "order"}] = sort, turn = by.order === "descending" ? -1 : 1, value = one => (by.field_id ? String(one.facts[by.field_id] ?? "") : one.title);
  return by.key === "order" ? rows : [...rows].sort((a, b) => turn * (Buffer.compare(Buffer.from(value(a)), Buffer.from(value(b))) || Buffer.compare(Buffer.from(a.id), Buffer.from(b.id))));
}

function countsOf(view, owner) {
  const all = matches(view, owner, {isCount: true}), number = name => String(all.filter(one => one.disposition === name).length);
  return {total: String(all.length), shown: String(matches(view, owner).length), ...Object.fromEntries(states.map(name => [name, number(name)]))};
}

const refused = (code, status = 404) => ({status, body: {error: {code}}});
const page = (parent, rows, cursor) => ({status: 200, body: {data: {schema_version: 1, project_id: project, parent_id: parent, rows, has_more: cursor !== null, next_cursor: cursor}}});
const detail = data => ({status: 200, body: {data: {schema_version: 1, item: data}}});

/** Serves the reads of `state.rounds`. `state.version` changes with each change, and ends the cursors of the version before. */
export class RoundReads {
  constructor(state) { this.state = state; }

  #start(url, name = "cursor") {
    const cursor = url.searchParams.get(name);
    if (!cursor) return 0;
    const [version, at] = cursor.split("-").map(Number);
    return version === this.state.version ? at : null;
  }

  #part(parent, rows, url, size = pageRows) {
    const start = this.#start(url);
    if (start === null) return refused("CURSOR_RESET", 409);
    const end = start + Math.min(size, this.state.pageRows ?? size);
    return page(parent, rows.slice(start, end), end < rows.length ? `${this.state.version}-${end}` : null);
  }

  #types(url) {
    const all = [...new Map([...this.state.rounds.map(one => one.type), ...(this.state.moreTypes ?? [])].map(type => [type.id, type])).values()];
    return this.#part(null, all.map(({id, title, retired}) => ({id, project_id: project, revision: "1", title, state: retired ? "retired" : "adopted", enabled: !retired})), url);
  }

  #rounds(url) {
    const state = url.searchParams.get("state") ?? "live", type = url.searchParams.get("type_id"), isWanted = {live, earlier: one => !live(one)}[state] ?? (one => one.state === state);
    return this.#part(null, this.state.rounds.filter(one => isWanted(one) && (!type || one.type.id === type)).map(summary), url);
  }

  #header(owner, url) {
    const part = name => {
      const start = this.#start(url, name), all = name === "tickets" ? owner.result.tickets : owner.directions, end = (start ?? 0) + listPart;
      return start === null ? null : {rows: all.slice(start, end), count: String(all.length), more: end < all.length ? `${this.state.version}-${end}` : null};
    };
    const [directions, tickets] = ["directions", "tickets"].map(part);
    if (!directions || !tickets) return refused("CURSOR_RESET", 409);
    return detail({summary: summary(owner), layout: owner.type.layout, fields: owner.type.fields, slots: owner.type.slots, rubric: owner.rubric, direction_count: directions.count, directions: directions.rows,
      more_directions: directions.more, context_changed: Boolean(owner.context_changed), cancel_reason: owner.cancel_reason ?? null, predecessor_round_id: owner.predecessor ?? null,
      result: {...owner.result, ticket_count: tickets.count, tickets: tickets.rows, more_tickets: tickets.more}});
  }

  #items(owner, url) {
    const view = JSON.parse(Buffer.from(url.searchParams.get("filter") ?? "", "base64url").toString() || "{}"), found = matches(view, owner);
    if (!found) return refused("NOT_FOUND");
    this.state.views.push(view);
    const reply = this.#part(owner.id, sorted(found, view).map(one => row(one, owner, view)), url);
    if (reply.status !== 200) return reply;
    const isFirst = !url.searchParams.has("cursor"), all = owner.items.length <= marksLimit && isFirst && !view.same_as ? sorted(matches(view, owner, {isCount: true}), view) : [], counts = countsOf(view, owner);
    Object.assign(reply.body.data, {counts, marks: String(all.length) === counts.total ? all.map(({id, title, disposition}) => ({id, title, disposition})) : []});
    return reply;
  }

  #counts(owner, url) {
    const view = JSON.parse(Buffer.from(url.searchParams.get("filter") ?? "", "base64url").toString() || "{}"), id = url.searchParams.get("item_id");
    if (id && !owner.items.some(one => one.id === id)) return refused("NOT_FOUND");
    return detail({project_id: project, round_id: owner.id, counts: countsOf(view, owner), item: id ? {id, shown: matches(view, owner).some(one => one.id === id)} : null});
  }

  /** The places of the window are checked in order. A place whose proof fails gives no row, and the cursor still goes on. */
  #examples(owner, one, url) {
    const start = this.#start(url), places = (one.examples ?? []).slice(0, 64), size = this.state.examplePlaces ?? examplePlaces;
    if (start === null) return refused("CURSOR_RESET", 409);
    const end = start + size;
    return page(owner.id, places.slice(start, end).filter(Boolean), end < places.length ? `${this.state.version}-${end}` : null);
  }

  #one(owner, id) {
    const one = owner.items.find(other => other.id === id);
    if (!one) return refused("NOT_FOUND");
    return detail({summary: row(one, owner, null), advice: adviceOf(one), follow_up: one.follow_up ?? null});
  }

  /** What stands below one round: its counts, its items, and one item with its examples. */
  #inside(owner, [part, itemId, last], url) {
    const one = owner.items.find(other => other.id === itemId);
    if (!part) return this.#header(owner, url);
    if (part === "counts") return this.#counts(owner, url);
    if (part !== "items") return refused("NOT_FOUND");
    if (!itemId) return this.#items(owner, url);
    if (!last) return this.#one(owner, itemId);
    return one && last === "examples" ? this.#examples(owner, one, url) : refused("NOT_FOUND");
  }

  /** The answer to one path under /media, or null when it is none. */
  answer(url) {
    if (!url.pathname.startsWith(`${root}/`)) return null;
    const [kind, id, ...inside] = url.pathname.slice(root.length + 1).split("/").map(decodeURIComponent);
    this.state.reads.push(url.pathname.slice(root.length + 1) + url.search);
    if (this.state.failsReads) return {status: this.state.failsReads, body: {}};
    if (this.state.failsOnce && url.pathname.endsWith(this.state.failsOnce)) {
      this.state.failsOnce = null;
      return {status: 503, body: {}};
    }
    if (kind === "types" && !id) return this.#types(url);
    if (kind === "rounds" && !id) return this.#rounds(url);
    const owner = this.state.rounds.find(one => one.id === id);
    return kind === "rounds" && owner && inside.length < 4 ? this.#inside(owner, inside, url) : refused("NOT_FOUND");
  }

  /** The waiting list behind the count of the tab. */
  waiting() {
    const open = this.state.rounds.filter(one => live(one) && one.items.some(waits));
    return {review_count: String(open.length), review_type_count: String(new Set(this.state.rounds.filter(one => !one.type.retired).map(one => one.type.id)).size)};
  }
}

/** A past approved example from another round. */
export const example = (id, files, more = {}) => ({id, project_id: project, round_id: `older-${id}`, item_id: `item-${id}`, target_id: `target-${id}`, title: `Example ${id}`, round_title: `Round of ${id}`, source_name: "agent",
  decided_at: time(1), originals: files, texts: [], ...more});
export const ticket = (n, title = `Ticket ${n}`) => ({id: `task-${n}`, key: `LAN-${n}`, title, status_name: "Ready"});
export const direction = n => ({id: `direction-${n}`, kind: "direction", text: `Direction ${n}`, truncated: false, created_at: time()});
export {time};

/** The files of a take in the test server's clips, and a take of Bram who walks north. `pairOf` has the earlier take beside it. */
export const clipOf = (bytes, name, id, more) => file(name, bytes(name), {id, ...more});
export const takeOf = (at, files, more = {}) => item(`t${at}`, {title: `Take ${at}`, facts: {character: "Bram", animation_label: "Walk", direction: "N", take: at, frame_rate: more.rate ?? 8}, files, ...more});
export const pairOf = (bytes, at, rate) => takeOf(at, [clipOf(bytes, "take.mp4", `n${at}`), reference("earlier.mp4", bytes("earlier.mp4"), 2, "Earlier take", `o${at}`)], {rate});
