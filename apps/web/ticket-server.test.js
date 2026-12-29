import assert from "node:assert/strict";
import {test} from "node:test";
import {TicketTestServer, defaultProject} from "./testing/ticket-server.js";
import {loadWebCore} from "./testing/web-core.js";
import {ticketReads} from "./ticket-routes.js";

const {core, skip} = await loadWebCore();

function injectPrivate(value) {
  if (Array.isArray(value)) return value.map(injectPrivate);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries([...Object.entries(value).map(([k, v]) => [k, injectPrivate(v)]), ["private_hold", "PRIVATE_MARKER"]]);
}

test("every CL-864 T0 TicketTestServer reply passes its real WebAssembly decoder and strips private fields", {skip}, () => {
  const server = new TicketTestServer();
  const cases = [
    ["decodeTriageStays", ticketReads.triageStays(defaultProject, "triage-1", {state: "current"}), {project_id: defaultProject, parent_id: "triage-1"}],
    ["decodeTriageBatches", ticketReads.triageBatches(defaultProject, "triage-1"), {project_id: defaultProject, parent_id: "triage-1"}],
    ["decodeBatchDetail", ticketReads.batchDetail(defaultProject, "batch-1"), {project_id: defaultProject, parent_id: "batch-1"}],
    ["decodeTicketRequests", ticketReads.ticketRequests(defaultProject, "task-1"), {project_id: defaultProject, parent_id: "task-1"}],
    ["decodeTicketHealth", ticketReads.ticketHealth(defaultProject, "task-1"), {project_id: defaultProject, parent_id: "task-1"}],
    ["decodeEarlierFiles", ticketReads.earlierFiles(defaultProject, "task-1"), {project_id: defaultProject, parent_id: "task-1"}],
    ["decodeTicketSources", ticketReads.ticketSources(defaultProject, "task-1"), {project_id: defaultProject, parent_id: "task-1"}],
    ["decodeSubmissions", ticketReads.submissions(defaultProject, "task-1"), {project_id: defaultProject, parent_id: "task-1"}],
    ["decodeSubmissionDetail", ticketReads.submissionDetail(defaultProject, "task-1", "sub-1"), {project_id: defaultProject, parent_id: "task-1", object_id: "sub-1"}],
    ["decodeNoteDetail", ticketReads.note(defaultProject, "msg-1"), {project_id: defaultProject, parent_id: "msg-1"}],
    ["decodeNoteDeliveries", ticketReads.noteDeliveries(defaultProject, "msg-1"), {project_id: defaultProject, parent_id: "msg-1"}],
  ];
  for (const [decoder, path, scope] of cases) {
    const reply = server.answer(path);
    assert.equal(reply.status, 200, path);
    const parsed = JSON.parse(reply.body);
    const decoded = core[decoder](JSON.stringify({data: injectPrivate(parsed.data)}), JSON.stringify(scope));
    assert.ok(!decoded.includes("PRIVATE_MARKER"), `${decoder} leaked injected field`);
    assert.ok(JSON.parse(decoded), decoder);
    assert.throws(() => core[decoder](reply.body, JSON.stringify({...scope, project_id: "foreign"})), undefined, `${decoder} accepted foreign project`);
  }
});

test("TicketTestServer answers all CL-864 T0 reads, enforces edge rules and honors validator semantics", () => {
  const server = new TicketTestServer();
  const cacheablePaths = [
    ticketReads.projects({archived: true}),
    ticketReads.projectMore(defaultProject),
    ticketReads.history(defaultProject, {triageId: "triage-1", kind: "message"}),
    ticketReads.triageStays(defaultProject, "triage-1", {state: "current"}),
    ticketReads.triageBatches(defaultProject, "triage-1"),
    ticketReads.batchDetail(defaultProject, "batch-1"),
    ticketReads.ticketRequests(defaultProject, "task-1"),
    ticketReads.ticketHealth(defaultProject, "task-1"),
    ticketReads.earlierFiles(defaultProject, "task-1"),
    ticketReads.submissions(defaultProject, "task-1"),
    ticketReads.submissionDetail(defaultProject, "task-1", "sub-1"),
  ];
  for (const path of cacheablePaths) {
    const first = server.answer(path);
    assert.equal(first.status, 200, path);
    assert.ok(first.headers.ETag, `expected ETag for ${path}`);
    assert.equal(server.answer(path, {"If-None-Match": first.headers.ETag}).status, 304, path);
  }
  const uncacheablePaths = [
    ticketReads.note(defaultProject, "msg-1"),
    ticketReads.noteDeliveries(defaultProject, "msg-1"),
    ticketReads.ticketSources(defaultProject, "task-1"),
  ];
  for (const path of uncacheablePaths) {
    const first = server.answer(path);
    assert.equal(first.status, 200, path);
    assert.equal(first.headers.ETag, undefined, `must omit ETag for ${path}`);
    const again = server.answer(path, {"If-None-Match": '"any"'});
    assert.equal(again.status, 200, `must never return 304 for ${path}`);
  }
  assert.equal(server.answer("/v1/projects?state=active").status, 404);
  assert.equal(server.answer(ticketReads.ticketHealth("foreign-project", "task-1")).status, 403);
});

test("TicketTestServer pages rows and returns 409 CURSOR_RESET when version advances or 404 on oldServer", () => {
  const many = Array.from({length: 3}, (_, i) => ({id: `stay-${i}`, project_id: defaultProject, triage_id: "triage-1", ticket: null, joined_at: "2026-12-26T18:00:00Z", join_reason: null, exited_at: null, exit_reason: null, actor: null}));
  const server = new TicketTestServer({fixtures: {"triage-stays": many}});
  const p1 = JSON.parse(server.answer(ticketReads.triageStays(defaultProject, "triage-1", {limit: 2})).body).data;
  assert.equal(p1.rows.length, 2);
  assert.equal(p1.has_more, true);
  const p2 = JSON.parse(server.answer(ticketReads.triageStays(defaultProject, "triage-1", {limit: 2}, p1.next_cursor)).body).data;
  assert.equal(p2.rows.length, 1);
  assert.equal(p2.has_more, false);
  server.version += 1;
  assert.equal(server.answer(ticketReads.triageStays(defaultProject, "triage-1", {limit: 2}, p1.next_cursor)).status, 409);
  server.oldServer = true;
  assert.equal(server.answer(ticketReads.ticketHealth(defaultProject, "task-1")).status, 404);
});

test("all 29 empty compiling T2-T7 JS shells import cleanly as valid ES modules", async () => {
  const shells = [
    "./ticket-row.js", "./row-heights.js", "./ticket-filter.js", "./ticket-views.js", "./ticket-select.js", "./past-triages.js", "./rail.js",
    "./detail-ticket.js", "./detail-links.js", "./next-step.js", "./rich-text.js", "./rich-draw.js", "./rich-chart.js", "./test-results.js",
    "./detail-notes.js", "./note-card.js", "./note-delivery.js", "./detail-files.js",
    "./detail-edit.js",
    "./epics-view.js", "./epic-detail.js", "./triage-detail.js", "./batch-view.js", "./bulk-bar.js",
    "./detail-work.js", "./attempts-view.js", "./submission-view.js", "./review-view.js", "./conversations-view.js",
  ];
  for (const mod of shells) {
    const loaded = await import(mod);
    assert.ok(Object.keys(loaded).length >= 1, mod);
  }
});
