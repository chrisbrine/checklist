/* The program that says which answers of a new server an app in use cannot read (CL-1028). The decoders here are small stand-ins. A deploy uses those of the apps. */
import assert from "node:assert/strict";
import {execFileSync, spawnSync} from "node:child_process";
import {mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {dirname, join} from "node:path";
import {after, test} from "node:test";
import {fileURLToPath} from "node:url";
import {namesOf} from "./testing/answers/lists.js";
import {asks, unreached} from "./testing/answers/read.js";

const program = join(dirname(fileURLToPath(import.meta.url)), "testing/answers/read.js"), root = mkdtempSync(join(tmpdir(), "answers-"));
after(() => rmSync(root, {recursive: true, force: true}));
const write = (path, text) => { mkdirSync(dirname(path), {recursive: true}); writeFileSync(path, text); };

/** Rows with a title and a state. The page knows two states and no other field, and a row in a Triage needs its key. */
const decoder = `export const initSync = () => {};
export function decodeRichTickets(text, scope) {
  for (const row of JSON.parse(text).data.rows) {
    if (typeof row.title !== "string" || !["open", "done"].includes(row.state) || row.triage && !row.triage.key) throw new Error("no");
    if (Object.keys(row).some(name => !["title", "state", "triage", "project_id"].includes(name)) || JSON.parse(scope).project_id !== "p") throw new Error("no");
  }
}
export function decodeBroken() { throw new Error("no"); }`;
const read = {path: "projects/{project}/tickets", query: ["cursor", "facets", "limit"], example: "projects/{project}/tickets?facets=none&limit=50", suite: "tickets"};
const names = (fields, reads = [read]) => JSON.stringify({pages: {tickets: {fields, unused: {}, reads}}});
const all = ["rows", "project_id", "title", "state", "triage", "triage.key"];
const row = {project_id: "p", title: "One", state: "open"};

/** What the program says about one answer, for a Mac app with these lists and for a browser. */
function said(rows, how = {}) {
  const {suite, others, address, name, web, mac, ends} = {suite: "tickets", others: [], address: "projects/p/tickets?facets=none&limit=2", name: "decode_rich_tickets", web: decoder, mac: decoder, ends: true, ...how};
  const app = how.app ?? {"lists/one.json": names(how.fields ?? all)};
  const folder = mkdtempSync(join(root, "in-"));
  write(join(folder, `answers/${suite}.jsonl`), [rows, ...others].map(rows => `${JSON.stringify({address, decoder: name, scope: {project_id: "p"}, answer: {data: {rows}}})}\n`).join(""));
  write(join(folder, "page-names.json"), names(all));
  for (const [one, page] of [["mac", mac], ["web", web]]) { write(join(folder, `apps/${one}/page/checklist_web_core.js`), page); write(join(folder, `apps/${one}/page/checklist_web_core_bg.wasm`), ""); }
  for (const [file, text] of Object.entries(app)) write(join(folder, "apps/mac/app", file), text);
  write(join(folder, "package.json"), '{"type": "module"}');
  if (!ends) return spawnSync(process.execPath, [program, folder], {encoding: "utf8"});
  const {answers, apps} = JSON.parse(execFileSync(process.execPath, [program, folder], {encoding: "utf8"}).trim().split("\n").at(-1));
  assert.equal(answers, 1 + others.length);
  return apps;
}
const faults = app => app.refused.map(({page, read, address: _, times: _times, ...fault}) => [page, read, fault]);

test("an answer that both can read is no fault", () => {
  assert.deepEqual(said([row]), {mac: {read: 1, refused: [], unjudged: []}, web: {read: 1, refused: [], unjudged: []}});
});

test("a field that the app leaves out and its page needs is named", () => {
  const {mac, web} = said([row, {...row, triage: {key: "T-1"}}], {fields: all.filter(name => name !== "triage.key")});
  assert.deepEqual(faults(mac), [["tickets", read.path, {missing: ["rows.triage.key"]}]]);
  assert.deepEqual(faults(web), []);
});

test("a new field stops only the page that gets it", () => {
  const {mac, web} = said([{...row, colour: "red"}]);
  assert.deepEqual(faults(mac), []);
  assert.deepEqual(faults(web), [["the web page", "projects/p/tickets", {unreadable: ["rows.colour"]}]]);
});

test("a new word in a known field stops both, and an answer that nothing cures is named as a whole", () => {
  const {mac, web} = said([{...row, state: "paused"}], {others: [[row]]});
  assert.deepEqual([faults(mac)[0][2], faults(web)[0][2]], [{unreadable: ["rows.state"]}, {unreadable: ["rows.state"]}]);
  assert.deepEqual(faults(said([row], {name: "decode_broken"}).mac)[0][2], {unreadable: []});
});

test("a decoder that the app does not have, and a page that cannot be loaded, never count as read", () => {
  const {mac: {read: count, refused, unjudged}} = said([row], {name: "decode_new_read"});
  assert.deepEqual({count, refused, unjudged}, {count: 0, refused: [], unjudged: [{page: "tickets", read: read.path, why: "the page has no decode_new_read"}]});
  const {mac, web} = said([row], {web: "this is no script"});
  assert.deepEqual(mac, {read: 1, refused: [], unjudged: []});
  assert.match(web.error, /SyntaxError/);
});

test("a suite without recorded answers is no pass", () => {
  assert.throws(() => said([row], {suite: "other"}), /no answers of tickets: server\/Dockerfile has to run each suite/);
});

test("a read of the app that no answer reached is no pass", () => {
  const cases = {
    "the address moved": "projects/p/work-tickets?facets=none", "a new name in the query": "projects/p/tickets?facets=none&kind=all", "another word in the query": "projects/p/tickets?facets=few", "another read alone": "agents",
  };
  for (const [what, address] of Object.entries(cases)) {
    const {mac} = said([row], {address});
    assert.deepEqual(mac, {read: 0, refused: [], unjudged: [{page: "tickets", read: read.example, why: "no recorded answer reached it"}]}, what);
  }
});

test("a refusal is told at once, so it counts also when the program ends early", () => {
  const mac = decoder.replace("function decodeRichTickets(text, scope) {", "function decodeRichTickets(text, scope) {\n  if (text.includes('the end')) process.exit(3);");
  const {status, stdout} = said([{...row, state: "paused"}], {mac, others: [[{...row, title: "the end"}]], ends: false});
  assert.equal(status, 3);
  assert.deepEqual(stdout.trim().split("\n").map(line => JSON.parse(line)), [{app: "mac", page: "tickets", read: read.path, address: "projects/p/tickets?facets=none&limit=2", early: true}]);
});

test("with two lists of the same app, only what both refuse is a refusal", () => {
  const without = name => names(all.filter(one => one !== name)), rows = [{...row, triage: {key: "T-1"}}];
  const both = said(rows, {app: {"lists/a.json": without("triage.key"), "lists/b.json": without("triage.key")}}).mac;
  assert.deepEqual([both.refused.length, both.unjudged], [1, []]);
  const one = said(rows, {app: {"lists/a.json": without("triage.key"), "lists/b.json": names(all)}}).mac;
  assert.deepEqual([one.refused, one.unjudged], [[], [{page: "tickets", read: read.path, why: "two commits have this app and different lists, and only one of them can read it"}]]);
});

test("each read of the pages has a stored answer, also those of the apps without a list", () => {
  const shared = name => JSON.parse(readFileSync(new URL(`../macos/Tests/Shared/${name}`, import.meta.url), "utf8"));
  const addresses = Object.keys(shared("page-answers.json").answers).map(key => key.slice(key.indexOf(" ") + 1));
  const older = JSON.parse(readFileSync(new URL("testing/answers/older-reads.json", import.meta.url), "utf8")).reads;
  assert.deepEqual(unreached(shared("page-names.json").pages, addresses), []);
  assert.deepEqual(unreached(Object.fromEntries(Object.entries(older).map(([page, reads]) => [page, {reads}])), addresses), [],
    "An app of before 29 December asks this. A deploy stops while it is in use. When it cannot come back, remove older-reads.json and the older part of testing/answers/lists.js");
});

test("an answer counts for a page only when the page asks so", () => {
  const cases = {"projects/p/tickets?facets=none": true, "projects/p/tickets?facets=none&cursor=c&limit=9": true, "projects/p/tickets": false, "projects/p/tickets?facets=none&since=x": false, "projects/p/tickets/t?facets=none": false};
  assert.deepEqual(Object.fromEntries(Object.keys(cases).map(address => [address, asks(read, address)])), cases);
  assert.equal(asks({...read, surface: ["overview"], query: ["surface", "facets"]}, "projects/p/tickets?facets=none&surface=other"), false);
});

const swift = `enum Reads {
    static let rowFields: Set<String> = [
        // Rows, such as "a note"
        "title", "state",
    ]
    static let few: Set<String> = ["key", "id"]
    static let agentsFields = rowFields.union(few.subtracting(["key"])).union(["work.key"])
        .union(few.subtracting(["id"]))
}`;
test("the lists of an app release without page-names.json come from its source", () => {
  assert.deepEqual([...namesOf(swift, "agentsFields")].sort(), ["id", "key", "state", "title", "work.key"]);
  assert.throws(() => namesOf(swift, "gone"), /the list gone of this older app cannot be read/);
  const older = closes => ({
    ...Object.fromEntries(["ChecklistSharedWeb/MediaSurface", "ChecklistSharedNeedsYou/NeedsYouReads", "ChecklistWorkspaceSummary/SummaryReads", "ChecklistWorkspacePeople/PeopleReads"].map(name =>
      [`Sources/${name}.swift`, ["fields", "overviewFields", "projectInfoFields", "agentsFields", "activityFields"].map(one => `static let ${one}: Set<String> = ["rows"]\n`).join("")])),
    "Sources/ChecklistSharedTickets/TicketsReads.swift": `static let fields: Set<String> = ["rows", "project_id", "title", "state"]\n`,
    "Sources/ChecklistSharedWeb/DesktopProjection.swift": closes ? "throw WatchIssue.denied" : "leftOut(name)",
  });
  const how = {address: "projects/p/tickets?limit=2"};
  assert.deepEqual(faults(said([{...row, triage: {key: "T-1"}}], {app: older(true), ...how}).mac), [["tickets", read.path, {unlisted: ["rows.triage"]}]]);
  assert.deepEqual(faults(said([{...row, triage: {key: "T-1"}}], {app: older(false), ...how}).mac), []);
  assert.match(said([row], {app: {"Sources/x.swift": ""}}).mac.error, /ENOENT/);
});
