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
  const {suite, others, address, name, web, mac, ends, extraAnswers} = {
    suite: "tickets", others: [], address: "projects/p/tickets?facets=none&limit=2", name: "decode_rich_tickets",
    web: decoder, mac: decoder, ends: true, extraAnswers: [], ...how,
  };
  const app = how.app ?? {"lists/one.json": names(how.fields ?? all)};
  const folder = mkdtempSync(join(root, "in-"));
  const lines = [
    ...[rows, ...others].map(dataRows => ({address, decoder: name, scope: {project_id: "p"}, answer: {data: {rows: dataRows}}})),
    ...extraAnswers,
  ];
  write(join(folder, `answers/${suite}.jsonl`), lines.map(item => `${JSON.stringify(item)}\n`).join(""));
  write(join(folder, "page-names.json"), names(all));
  for (const [one, page] of [["mac", mac], ["web", web]]) { write(join(folder, `apps/${one}/page/checklist_web_core.js`), page); write(join(folder, `apps/${one}/page/checklist_web_core_bg.wasm`), ""); }
  for (const [file, text] of Object.entries(app)) write(join(folder, "apps/mac/app", file), text);
  write(join(folder, "package.json"), '{"type": "module"}');
  if (!ends) return spawnSync(process.execPath, [program, folder], {encoding: "utf8"});
  const raw = execFileSync(process.execPath, [program, folder], {encoding: "utf8"}).trim().split("\n");
  const {answers, apps} = JSON.parse(raw.at(-1));
  assert.equal(answers, lines.length);
  return how.lines ? {apps, lines: raw.map(line => JSON.parse(line))} : apps;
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

test("a refusal is told at once, and survives both early exit and a later error", () => {
  const mac = decoder.replace("function decodeRichTickets(text, scope) {", "function decodeRichTickets(text, scope) {\n  if (text.includes('the end')) process.exit(3);");
  const {status, stdout} = said([{...row, state: "paused"}], {mac, others: [[{...row, title: "the end"}]], ends: false});
  assert.equal(status, 3);
  assert.deepEqual(stdout.trim().split("\n").map(line => JSON.parse(line)), [{app: "mac", page: "tickets", read: read.path, address: "projects/p/tickets?facets=none&limit=2", early: true}]);

  const damaged = JSON.stringify({
    pages: {
      broken_first: {fields: all, unused: {}, reads: [{path: "projects/{project}/tickets", query: ["facets", "limit"]}]},
      tickets: {fields: all.filter(name => name !== "triage.key"), unused: {}, reads: [read]},
      project_info: {fields: all, unused: {}, reads: [{path: "projects/{project}/policy", query: []}]},
    },
  });
  const {apps, lines} = said([{...row, triage: {key: "T-1"}}], {app: {"lists/one.json": damaged}, lines: true});
  assert.equal(lines[0].app, "mac");
  assert.equal(lines[0].page, "tickets");
  assert.match(apps.mac.error, /TypeError/);
  assert.deepEqual(faults(apps.mac), [["tickets", read.path, {early: true}]]);
});

test("with two lists of the same app, only what both refuse is a refusal, and unreached reads from either list count", () => {
  const without = name => names(all.filter(one => one !== name)), rows = [{...row, triage: {key: "T-1"}}];
  const both = said(rows, {app: {"lists/a.json": without("triage.key"), "lists/b.json": without("triage.key")}}).mac;
  assert.deepEqual([both.refused.length, both.unjudged], [1, []]);
  const one = said(rows, {app: {"lists/a.json": without("triage.key"), "lists/b.json": names(all)}}).mac;
  assert.deepEqual([one.refused, one.unjudged], [[], [{page: "tickets", read: read.path, why: "two commits have this app and different lists, and only one of them can read it"}]]);
  const extraRead = {path: "projects/{project}/policy", query: [], example: "projects/{project}/policy", suite: "tickets"};
  const secondListMissing = said([row], {app: {"lists/a.json": names(all, [read]), "lists/b.json": names(all, [read, extraRead])}}).mac;
  assert.deepEqual(secondListMissing.unjudged, [{page: "tickets", read: extraRead.example, why: "no recorded answer reached it"}]);
});

test("each read of the pages has a stored answer or a suite-recorded variant, also for apps without a list", () => {
  const shared = name => JSON.parse(readFileSync(new URL(`../macos/Tests/Shared/${name}`, import.meta.url), "utf8"));
  const addresses = Object.keys(shared("page-answers.json").answers).map(key => key.slice(key.indexOf(" ") + 1));
  const older = Object.fromEntries(Object.entries(JSON.parse(readFileSync(new URL("testing/answers/older-reads.json", import.meta.url), "utf8")).reads).map(([page, reads]) => [page, {reads}]));
  const suiteVariants = [
    {page: "media", read: "projects/{project}/media/rounds/r-1?directions=…"},
    {page: "media", read: "projects/{project}/media/rounds/r-1?tickets=…"},
    {page: "tickets", read: "projects/{project}/tickets?limit=50&facets=none"},
    {page: "tickets", read: "projects/{project}/batches/batch-1?members=…"},
    {page: "overview", read: "workspace/overview?surface=completed_since&limit=50"},
    {page: "overview", read: "workspace/overview?surface=needs_active&limit=50"},
    {page: "overview", read: "workspace/overview?surface=needs_quiet&limit=50"},
    {page: "overview", read: "workspace/overview?surface=needs_recovery&limit=50"},
    {page: "overview", read: "workspace/overview?surface=needs_review&limit=50"},
  ];
  assert.deepEqual(unreached(shared("page-names.json").pages, addresses), suiteVariants);
  assert.deepEqual(unreached(older, addresses), suiteVariants,
    "An app of before 29 December asks this. A deploy stops while it is in use. When it cannot come back, remove older-reads.json and the older part of testing/answers/lists.js");
  const withSuites = [...addresses, ...suiteVariants.map(item => item.read.replace("…", "cursor1"))];
  assert.deepEqual(unreached(shared("page-names.json").pages, withSuites), []);
  assert.deepEqual(unreached(older, withSuites), []);
});

test("an answer counts for a page only when the page asks so, including optional facets=none", () => {
  const cases = {"projects/p/tickets?facets=none": true, "projects/p/tickets?facets=none&cursor=c&limit=9": true, "projects/p/tickets": false, "projects/p/tickets?facets=none&since=x": false, "projects/p/tickets/t?facets=none": false};
  assert.deepEqual(Object.fromEntries(Object.keys(cases).map(address => [address, asks(read, address)])), cases);
  assert.equal(asks({...read, surface: ["overview"], query: ["surface", "facets"]}, "projects/p/tickets?facets=none&surface=other"), false);

  const plainTickets = {path: "projects/{project}/tickets", query: ["cursor", "facets", "limit"], example: "projects/{project}/tickets?limit=50", suite: "tickets"};
  assert.equal(asks(plainTickets, "projects/p/tickets?limit=50"), true);
  assert.equal(asks(plainTickets, "projects/p/tickets?limit=50&facets=none"), true);
  assert.equal(asks(plainTickets, "projects/p/tickets?limit=50&facets=few"), false);

  const broken = {address: "projects/p/tickets?limit=50&facets=none", decoder: "decode_rich_tickets", scope: {project_id: "p"}, answer: {data: {rows: [{...row, state: "paused"}]}}};
  const {mac} = said([row], {address: "projects/p/tickets?limit=50", app: {"lists/one.json": names(all, [plainTickets])}, extraAnswers: [broken]});
  assert.deepEqual(faults(mac), [["tickets", plainTickets.path, {unreadable: ["rows.state"]}]]);
  assert.deepEqual(mac.unjudged, []);
});

test("unreached checks every page, read, surface, word, optional facets=none, continuation, text skip, and throws on bad entries", () => {
  const pages = {
    tickets: {
      reads: [
        {path: "projects/{project}/tickets", query: ["cursor", "facets", "limit"], example: "projects/{project}/tickets?limit=50"},
        {path: "projects/{project}", query: ["more"], example: "projects/{project}?more=1"},
        {path: "projects/{project}/batches/{id}", query: ["members"], example: "projects/{project}/batches/batch-1"},
      ],
    },
    overview: {
      reads: [
        {path: "workspace/overview", query: ["limit", "since", "surface"], surface: ["completed_since", "needs_active", "needs_pickup"], example: "workspace/overview?surface=needs_pickup&limit=50"},
        {path: "agents/roster", query: ["limit", "view"], example: "agents/roster?view=work&limit=50"},
      ],
    },
    media: {
      reads: [
        {path: "workspace", query: ["limit", "owner_inbox_kind", "surface"], surface: ["requests"], example: "workspace?surface=requests&owner_inbox_kind=media&limit=50"},
        {path: "projects/{project}/media/rounds/{id}", query: ["directions"], example: "projects/{project}/media/rounds/r-1"},
        {path: "projects/{project}/media/rounds/{id}", query: ["tickets"], example: "projects/{project}/media/rounds/r-1"},
        {path: "agents/{id}/received", query: ["message_id", "project_id"], example: "agents/s/received?project_id={project}&message_id=m", text: true},
      ],
    },
  };
  const complete = [
    "projects/p/tickets?limit=50", "projects/p/tickets?limit=50&facets=none",
    "projects/p?more=1", "projects/p/batches/b1", "projects/p/batches/b1?members=c1",
    "workspace/overview?surface=completed_since&since=2026-12-01T00:00:00Z&limit=50",
    "workspace/overview?surface=needs_active&limit=50", "workspace/overview?surface=needs_pickup&limit=50",
    "agents/roster?view=work&limit=50",
    "workspace?surface=requests&owner_inbox_kind=media&limit=50",
    "projects/p/media/rounds/r1", "projects/p/media/rounds/r1?directions=d1", "projects/p/media/rounds/r1?tickets=t1",
  ];
  assert.deepEqual(unreached(pages, complete), []);
  const without = (drop, replace = []) => unreached(pages, [...complete.filter(address => address !== drop), ...replace]);
  assert.deepEqual(without("projects/p/tickets?limit=50&facets=none"), [{page: "tickets", read: "projects/{project}/tickets?limit=50&facets=none"}]);
  assert.deepEqual(without("projects/p?more=1", ["projects/p", "projects/p?more=2"]), [{page: "tickets", read: "projects/{project}?more=1"}]);
  assert.deepEqual(without("projects/p/batches/b1?members=c1"), [{page: "tickets", read: "projects/{project}/batches/batch-1?members=…"}]);
  assert.deepEqual(without("workspace/overview?surface=needs_active&limit=50"), [{page: "overview", read: "workspace/overview?surface=needs_active&limit=50"}]);
  assert.deepEqual(without("agents/roster?view=work&limit=50", ["agents/roster?limit=50", "agents/roster?view=tasks&limit=50"]), [{page: "overview", read: "agents/roster?view=work&limit=50"}]);
  assert.deepEqual(without("workspace?surface=requests&owner_inbox_kind=media&limit=50", ["workspace?surface=requests&limit=50"]), [{page: "media", read: "workspace?surface=requests&owner_inbox_kind=media&limit=50"}]);
  assert.deepEqual(without("projects/p/media/rounds/r1?directions=d1"), [{page: "media", read: "projects/{project}/media/rounds/r-1?directions=…"}]);
  assert.deepEqual(without("projects/p/media/rounds/r1?tickets=t1"), [{page: "media", read: "projects/{project}/media/rounds/r-1?tickets=…"}]);
  assert.deepEqual(without("projects/p/media/rounds/r1"), [{page: "media", read: "projects/{project}/media/rounds/r-1"}]);
  assert.throws(() => unreached({bad: {reads: [{path: "projects/{project}", query: []}]}}, []), TypeError);
  assert.throws(() => unreached({bad: {reads: [{path: "workspace/overview", query: ["surface"], surface: [], example: "workspace/overview?surface=overview"}]}}, []), /empty surface/);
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
