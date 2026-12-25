import assert from "node:assert/strict";
import {test} from "node:test";
import {writeMethods, createHost} from "./host.js";
import {desktop, generalSheets, roundSheets} from "./media-host.js";
import {defaultOptions, filteredLike, hasFilter, listView, savedLists, toggledColumn, validated} from "./media-options.js";
import {TooManySettings, encodeView, filterBytes, mediaReads} from "./media-routes.js";
import {applySavedNav, cacheable, describe, extractNav, navToHash, parseNavHash, projectSelector} from "./routes.js";
import {passesEdge} from "./testing/edge.js";

/* CL-860: the addresses of the seven reads, the saved options of a list, and what a browser may ask for. */
const id = "project.dotted/v1", round = "round one", item = "é", cursor = "A".repeat(59), root = `/v1/projects/${projectSelector(id)}/media`;
const view = listView({...defaultOptions, disposition: "accepted", columns: ["a", "b"], group: "a", subgroup: "b", sort: "-title"}, {sameAs: {item_id: item, field_ids: ["character"]}});
const reads = {
  types: [mediaReads.types(id, null), mediaReads.types(id, cursor)],
  rounds: [mediaReads.rounds(id, {}, null), mediaReads.rounds(id, {type: "a type & more", state: "earlier"}, cursor)],
  round: [mediaReads.round(id, round), mediaReads.round(id, round, {name: "tickets", cursor}), mediaReads.round(id, round, {name: "directions", cursor})],
  items: [mediaReads.items(id, round, {}, null), mediaReads.items(id, round, view, cursor)],
  counts: [mediaReads.counts(id, round, view, item)],
  item: [mediaReads.item(id, round, item)],
  examples: [mediaReads.examples(id, round, item, [], null), mediaReads.examples(id, round, item, ["a,b"], cursor)],
};

test("the web edge lets every media read through, and refuses what the page never asks", () => {
  assert.deepEqual(Object.keys(reads).sort(), Object.keys(mediaReads).sort());
  for (const path of Object.values(reads).flat()) assert.ok(passesEdge(path), path);
  for (const path of [`${root}/types?state=live`, `${root}/rounds?state=deleting`, `${root}/rounds/r?limit=5`, `${root}/rounds/r/decide`, `${root}/rounds/r/items/i?filter=a`, `${root}/rounds/a/b/c/d/e`]) {
    assert.equal(passesEdge(path), false, path);
  }
});

test("media reads belong to one class of changes and one right, and an unchanged reply costs nothing", () => {
  for (const path of Object.values(reads).flat()) {
    assert.deepEqual(describe(path), {project: projectSelector(id), classes: ["media"], capability: "media_read"}, path);
    assert.ok(cacheable(path), path);
  }
  for (const path of [`${root}`, `${root}/rounds/r/other`, `${root}/rounds/r/items/i/other`]) assert.equal(describe(path), null, path);
});

test("the longest legal addresses fit with the prefix of the desktop app, for the next page too", () => {
  const longProject = "p".repeat(512), longId = "é".repeat(256), prefix = "/v1/owner/web".length;
  const fill = size => ({columns: ["x".repeat(size)]}), room = filterBytes - JSON.stringify(fill(0)).length;
  assert.doesNotThrow(() => encodeView(fill(room)));
  assert.throws(() => encodeView(fill(room + 1)), TooManySettings, "one byte more");
  const longest = [mediaReads.items(longProject, longId, fill(room), cursor), mediaReads.counts(longProject, longId, fill(room), longId), mediaReads.examples(longProject, longId, longId, ["y".repeat(2_040)], cursor),
    mediaReads.rounds(longProject, {type: longId, state: "earlier"}, cursor), mediaReads.round(longProject, longId, {name: "directions", cursor})];
  for (const path of longest) assert.ok(path.length + prefix <= 16_384, `${path.length}`);
  assert.equal(longest[0].length + prefix, 13_616, "the sum of the specification");
});

test("a filter names only what it needs, and in the words of the server", () => {
  const decoded = options => JSON.parse(Buffer.from(encodeView(listView(options)), "base64url"));
  assert.deepEqual(decoded(defaultOptions), {sort: [{key: "order", order: "ascending"}]});
  assert.deepEqual(decoded({...defaultOptions, disposition: "stale", suggestions: "no_changes_requested", hasNote: true, group: "a", subgroup: "a", sort: "-field:mood"}),
    {dispositions: ["stale"], suggestions: "no_changes_requested", has_note: true, group_by: ["a"], sort: [{field_id: "mood", order: "descending"}]});
  assert.equal(encodeView({}), null);
});

test("saved options lose fields that the review type no longer has, and never more than eight columns", () => {
  const fields = Array.from({length: 12}, (_, at) => ({id: `f${at}`})), all = fields.map(field => field.id);
  const saved = {disposition: "accepted", sort: "-field:gone", group: "f1", subgroup: "gone", columns: [...all, "gone"], suggestions: "odd", hasNote: "yes"};
  assert.deepEqual(validated(saved, fields, ["accepted"]), {disposition: "accepted", sort: "", group: "f1", subgroup: "", columns: all.slice(0, 8), suggestions: "", hasNote: false});
  assert.deepEqual(validated(null, fields, []), {...defaultOptions, columns: []});
  const full = {...defaultOptions, columns: all.slice(0, 8)};
  assert.deepEqual(toggledColumn(full, "f9").columns, full.columns);
  assert.deepEqual(toggledColumn(full, "f0").columns, all.slice(1, 8));
  assert.ok(hasFilter({...defaultOptions, hasNote: true}) && !hasFilter({...defaultOptions, sort: "title", columns: ["a"]}));
  assert.deepEqual(filteredLike({...full, disposition: "accepted"}, defaultOptions), full, "only the filters go");
});

test("two windows save the options of their own review types and never lose those of the other", t => {
  const kept = new Map(), storage = {getItem: key => kept.get(key) ?? null, setItem: (key, value) => kept.set(key, value)}, before = globalThis.window;
  globalThis.window = {localStorage: storage};
  t.after(() => { globalThis.window = before; });
  savedLists.write("p", "takes", {disposition: "accepted"});
  savedLists.write("p", "looks", {disposition: "pending"});
  savedLists.write("q", "takes", {disposition: "stale"});
  assert.deepEqual([savedLists.read("p", "takes"), savedLists.read("p", "looks"), savedLists.read("q", "takes"), savedLists.read("p", "other")], [{disposition: "accepted"}, {disposition: "pending"}, {disposition: "stale"}, null]);
  kept.set("checklist.media.lists.v1", "broken");
  assert.equal(savedLists.read("p", "takes"), null);
  globalThis.window = {get localStorage() { throw new Error("blocked"); }};
  savedLists.write("p", "takes", {});
  assert.equal(savedLists.read("p", "takes"), null, "a browser without storage still shows the page");
});

test("a link names the round, the item and the view, and other places never have them", () => {
  const state = {surface: "project", project: "p", tab: "media", round: "r/1", item: "i&2", view: "directions", filters: {}}, back = {};
  assert.equal(applySavedNav(back, parseNavHash(navToHash(extractNav(state))), [{id: "p"}]), true);
  assert.deepEqual([back.tab, back.round, back.item, back.view], ["media", "r/1", "i&2", "directions"]);
  assert.equal(navToHash(extractNav({...state, tab: "epics"})), "#project=p&tab=epics");
  applySavedNav(back, parseNavHash("#project=p&tab=media&item=alone&view=odd"), [{id: "p"}]);
  assert.deepEqual([back.round, back.item, back.view], [null, null, "cards"], "an item without its round is no place");
});

/* What a browser can send at all. The list is written down here and not taken from the page, so a fifth command fails this test. */
test("a browser has four commands, and every decision about media is refused before it is sent", async t => {
  assert.deepEqual([...writeMethods].sort(), ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"]);
  const sent = t.mock.method(globalThis, "fetch", async () => new Response("{}")), host = createHost({}), csrf = `${"A".repeat(42)}A`;
  const decisions = ["media_decide", "media_adopt_suggestion", "media_suggestion_dismiss", "media_decision_withdraw", "media_bulk_decide", "media_round_publish", "media_round_finish", "media_round_archive", "media_round_delete",
    "media_context_approve", "media_rework_create", "media_round_successor"];
  for (const method of decisions) assert.throws(() => host.write({method, projectId: "p", args: {}, commandId: "c", csrf, signal: null}), /Unsupported/, method);
  assert.equal(sent.mock.callCount(), 0);
});

test("without a desktop app nothing can be asked, and another version of it counts as none", async () => {
  await assert.rejects(desktop({}).request("round_sheet", {}));
  const port = {version: 2, capabilities: ["strip"], request: async () => 1};
  assert.equal(desktop({__checklistHost: port}).can("strip"), false);
  const asked = [], host = desktop({__checklistHost: {version: 1, capabilities: ["strip"], modifier: "Ctrl", request: async (...what) => { asked.push(what); }}});
  assert.deepEqual([host.can("strip"), host.can("frames"), host.modifier], [true, false, "Ctrl "]);
  await assert.rejects(host.request("media_decide", {}), /Unknown request/);
  await host.request("closer_look", {item_id: "i"});
  assert.deepEqual(asked, [["closer_look", {item_id: "i"}]]);
});

test("each state of a round offers only sheets that the service accepts, and a closed one never offers Send", () => {
  const names = state => roundSheets[state].map(([sheet]) => sheet);
  assert.deepEqual(names("closed"), ["successor", "archive", "delete"]);
  assert.deepEqual([names("canceled"), names("archived")], [["archive", "delete"], ["delete"]]);
  assert.deepEqual(Object.keys(roundSheets).filter(state => names(state).includes("send_result")), ["open"]);
  assert.deepEqual(names("draft"), ["new_item", "intake", "publish", "link_ticket", "cancel"]);
  assert.equal(new Set([...Object.keys(roundSheets).flatMap(names), ...generalSheets.map(([sheet]) => sheet)]).size, 15);
});
