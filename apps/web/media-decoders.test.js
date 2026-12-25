import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {listView, defaultOptions} from "./media-options.js";
import {mediaReads} from "./media-routes.js";
import * as R from "./testing/round-server.js";
import {loadWebCore} from "./testing/web-core.js";

/* CL-860: the replies of the test server pass the real decoders, so the browser tests cannot drift away from the contract. */
const {core, skip} = await loadWebCore();
const bytes = Buffer.from("a file"), scope = {project_id: R.project};
const many = Array.from({length: 60}, (_, at) => R.item(`i-${at}`, {title: `Item ${String(at).padStart(2, "0")}`, candidates: 2, facts: {character: "Bram", animation_label: "Walk", direction: "N", take: at},
  advice: [R.suggest(`a-${at}`, "accepted", "Best", {candidate: 2}), R.suggest(`b-${at}`, "accepted", "Also good", {candidate: 1}), R.suggest(`c-${at}`, "excluded", "Not in this set")],
  files: [R.file("take.mp4", bytes, {id: `f-${at}`, file: {candidate: 1}})], examples: Array.from({length: 40}, (_, place) => (place === 33 ? R.example("late", [R.file("a.png", bytes)]) : null))}));
const closed = R.round("closed", {state: "closed", items: many.slice(0, 1).map(one => ({...one, disposition: "accepted"})), directions: Array.from({length: 51}, (_, at) => R.direction(at)),
  result: {sent_at: R.time(), tickets: Array.from({length: 51}, (_, at) => R.ticket(at)), unsent: "0", without_ticket: "0"}});
const state = {rounds: [R.round("open", {title: "Bram walks", items: many, task: R.ticket(7)}), closed], version: 1, reads: [], views: []}, server = new R.RoundReads(state);
const read = (path, decoder, more = {}) => {
  const {status, body} = server.answer(new URL(path, "http://localhost"));
  assert.equal(status, 200, path);
  return JSON.parse(core[decoder](JSON.stringify(body), JSON.stringify({...scope, ...more})));
};
const inOpen = {parent_id: "open"}, view = listView({...defaultOptions, group: "character", columns: ["take"]});

test("every media read of the test server passes its decoder", {skip}, () => {
  assert.equal(read(mediaReads.types(R.project, null), "decodeMediaTypes").rows.length, 1);
  assert.deepEqual(read(mediaReads.rounds(R.project, {}, null), "decodeMediaRounds").rows.map(row => [row.id, row.waiting_count]), [["open", "60"]]);
  assert.equal(read(mediaReads.rounds(R.project, {state: "earlier"}, null), "decodeMediaRounds").rows[0].id, "closed");
  assert.equal(read(mediaReads.round(R.project, "open"), "decodeMediaRound", inOpen).item.summary.title, "Bram walks");
  const first = read(mediaReads.items(R.project, "open", view, null), "decodeMediaItems", inOpen), second = read(mediaReads.items(R.project, "open", view, first.next_cursor), "decodeMediaItems", inOpen);
  assert.deepEqual([first.rows.length, first.marks.length, second.rows.length, second.marks.length, first.counts.total], [50, 60, 10, 0, "60"]);
  assert.deepEqual([first.rows[0].group_path[0].value, first.rows[0].advice_count, first.rows[0].advised_candidates], ["Bram", 3, [2, 1]]);
  assert.ok(!JSON.stringify(first).includes("never shown"), "a private field of the server does not reach the page");
  const {counts, item} = read(mediaReads.counts(R.project, "open", listView({...defaultOptions, disposition: "accepted"}), "i-3"), "decodeMediaCounts", {...inOpen, object_id: "i-3"}).item;
  assert.deepEqual([counts.total, counts.shown, item], ["60", "0", {id: "i-3", shown: false}]);
  assert.deepEqual(read(mediaReads.item(R.project, "open", "i-3"), "decodeMediaItem", {...inOpen, object_id: "i-3"}).item.advice.map(advice => advice.suggestion.disposition), ["accepted", "accepted", "excluded"]);
});

test("a header brings 51 destinations and 51 directions in two parts each", {skip}, () => {
  const parent = {parent_id: "closed"}, {item: header} = read(mediaReads.round(R.project, "closed"), "decodeMediaRound", parent);
  assert.deepEqual([header.result.ticket_count, header.result.tickets.length, header.direction_count, header.directions.length], ["51", 50, "51", 50]);
  const rest = name => read(mediaReads.round(R.project, "closed", {name, cursor: name === "tickets" ? header.result.more_tickets : header.more_directions}), "decodeMediaRound", {...parent, part: name}).item;
  assert.deepEqual([rest("tickets").result.tickets.map(task => task.key), rest("directions").directions.map(row => row.id)], [["LAN-50"], ["direction-50"]]);
});

test("a page of examples without a valid one still leads on", {skip}, () => {
  let cursor = null, reads = 0;
  const found = [];
  do {
    const page = read(mediaReads.examples(R.project, "open", "i-0", [], cursor), "decodeMediaExamples", {...inOpen, object_id: "i-0"});
    found.push(...page.rows.map(row => row.id));
    cursor = page.next_cursor;
    reads += 1;
  } while (cursor);
  assert.deepEqual([found, reads], [["late"], 10]);
});

/* The shared cases of the native page and this one. The Rust rule is the only copy that the new page has. */
const shared = JSON.parse(readFileSync(new URL("../macos/Tests/Shared/take-pieces.json", import.meta.url), "utf8"));

function arranged({files, own = shared.own}, faulty = pieces => pieces) {
  const names = [...new Set(files.map(file => file.name))], originals = names.map(name => {
    const uses = files.filter(file => file.name === name), place = shared.slots.findIndex(slot => slot.id === uses.at(-1).slot);
    return {filename: name, candidate: uses[0].candidate ?? null, reference: place < 0 ? null : {place: place + 1, label: shared.slots[place].label}, take: own ? uses.some(use => use.slot === own) : null};
  });
  const {main, others, rest} = JSON.parse(core.mediaDisplay(JSON.stringify({originals, review: {candidates: null, frame_rate: null}, title: "Take"})));
  return {main: faulty(main).map(piece => (piece.index === null ? [piece.label, null, "no file"] : [piece.label, names[piece.index], ...(piece.reason ? ["no picture"] : [])])),
    others: others.map(piece => [piece.label, names[piece.index]]), rest: rest.map(at => names[at])};
}

for (const {name, main, others, rest, ...files} of shared.cases) {
  test(`the shared rule arranges the pieces as the Mac app does: ${name}`, {skip}, () => { assert.deepEqual(arranged(files), {main, others, rest}); });
}

test("the shared cases notice a wrong order of the pieces", {skip}, () => {
  const wrong = shared.cases.filter(({main, others, rest, name: _name, ...files}) => {
    try { assert.deepEqual(arranged(files, pieces => [...pieces].reverse()), {main, others, rest}); return false; } catch { return true; }
  });
  assert.ok(wrong.length > 10, `${wrong.length} cases fail with a deliberate fault`);
});
