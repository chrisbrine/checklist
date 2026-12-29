/* The program that says which answers of a new server an app in use cannot read (CL-1028). The decoders here are small stand-ins. A deploy uses those of the apps. */
import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {mkdirSync, mkdtempSync, rmSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {dirname, join} from "node:path";
import {after, test} from "node:test";
import {fileURLToPath} from "node:url";
import {lists, namesOf} from "./testing/answers/lists.js";
import {asks} from "./testing/answers/read.js";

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
function said(rows, {suite = "tickets", others = [], fields = all, address = "projects/p/tickets?facets=none&limit=2", name = "decode_rich_tickets", app = {"Tests/Shared/page-names.json": names(fields)}, web = decoder} = {}) {
  const folder = mkdtempSync(join(root, "in-"));
  write(join(folder, `answers/${suite}.jsonl`), [rows, ...others].map(rows => `${JSON.stringify({address, decoder: name, scope: {project_id: "p"}, answer: {data: {rows}}})}\n`).join(""));
  write(join(folder, "page-names.json"), names(all));
  for (const [one, page] of [["mac", decoder], ["web", web]]) { write(join(folder, `apps/${one}/page/checklist_web_core.js`), page); write(join(folder, `apps/${one}/page/checklist_web_core_bg.wasm`), ""); }
  for (const [file, text] of Object.entries(app)) write(join(folder, "apps/mac/app", file), text);
  write(join(folder, "package.json"), '{"type": "module"}');
  const {answers, apps} = JSON.parse(execFileSync(process.execPath, [program, folder], {encoding: "utf8"}));
  assert.equal(answers, 1 + others.length);
  return apps;
}
const faults = app => app.refused.map(({page, read, address: _, times: _times, ...fault}) => [page, read, fault]);

test("an answer that both can read is no fault", () => {
  assert.deepEqual(said([row]), {mac: {read: 1, refused: []}, web: {read: 1, refused: []}});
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
  assert.deepEqual(faults(said([row], {name: "decode_new_read"}).mac)[0][2], {unknown: "decode_new_read"});
  const {mac, web} = said([row], {web: "this is no script"});
  assert.deepEqual(mac, {read: 1, refused: []});
  assert.match(web.error, /SyntaxError/);
});

test("a suite without recorded answers is no pass", () => {
  assert.throws(() => said([row], {suite: "other"}), /no answers of tickets: server\/Dockerfile has to run each suite/);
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
    "Sources/ChecklistSharedTickets/TicketsReads.swift": `static let fields: Set<String> = ["rows", "project_id", "title", "state"]\n`,
    "Sources/ChecklistSharedWeb/DesktopProjection.swift": closes ? "throw WatchIssue.denied" : "leftOut(name)",
  });
  assert.deepEqual(faults(said([{...row, triage: {key: "T-1"}}], {app: older(true)}).mac), [["tickets", read.path, {unlisted: ["rows.triage"]}]]);
  assert.deepEqual(faults(said([{...row, triage: {key: "T-1"}}], {app: older(false)}).mac), []);
  assert.match(said([row], {app: {"Sources/x.swift": ""}}).mac.error, /ENOENT/);
  assert.equal(typeof lists, "function");
});
