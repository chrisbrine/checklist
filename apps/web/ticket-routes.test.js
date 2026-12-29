import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {cacheable, describe, encodeFilter, projectSelector, scopedKey} from "./routes.js";
import {passesEdge} from "./testing/edge.js";
import {
  TooManyFilters, addressBytes, checkAddressBudget, encodeTicketFilter, fitsAddressBudget,
  isUncacheableTicketRoute, ownerWebPrefixBytes, targetBytes, ticketChangeFamilies, ticketReads, ticketRouteSpecs,
} from "./ticket-routes.js";

const project = "proj-demo";
const selector = projectSelector(project);
const cursor = "A".repeat(59);

test("every ticketReads path passes the edge and matches its route metadata and cacheability", () => {
  const cases = [
    [ticketReads.projects({archived: true, cursor}), null, false],
    [ticketReads.allTickets({surface: "trash", tag_ids: ["t1", "t2"], tag_mode: "all"}, cursor), {project: null, classes: ["tickets", "triages", "epics", "taxonomy", "integration"], capability: "tickets_read"}, true],
    [ticketReads.tickets(project, {planned_assignee: "human"}, null), {project: selector, classes: ["tickets", "triages", "epics", "taxonomy", "integration"], capability: "tickets_read"}, true],
    [ticketReads.projectMore(project), {project: selector, classes: ["projects"], capability: "projects_read"}, true],
    [ticketReads.triages(project, {state: "past", text: "release"}, cursor), {project: selector, classes: ["tickets", "triages"], capability: "tickets_read"}, true],
    [ticketReads.epics(project, {epicId: "epic-1", text: "shared", archived: false}, cursor), {project: selector, classes: ["tickets", "epics"], capability: "epics_read"}, true],
    [ticketReads.history(project, {taskId: "task-1", kind: "message"}, cursor), {project: selector, classes: ["tickets", "received", "history"], capability: "ticket_detail_read"}, true],
    [ticketReads.history(project, {triageId: "triage-1", kind: "event"}, null), {project: selector, classes: ["tickets", "received", "history"], capability: "ticket_detail_read"}, true],
    [ticketReads.attachmentsMore(project, "task-1", cursor), {project: selector, classes: ["tickets", "taxonomy", "integration"], capability: "ticket_detail_read"}, true],
    [ticketReads.triageStays(project, "triage-1", {state: "current"}, cursor), {project: selector, classes: ["tickets", "triages"], capability: "tickets_read"}, true],
    [ticketReads.triageBatches(project, "triage-1", cursor), {project: selector, classes: ["tickets", "triages"], capability: "ticket_detail_read"}, true],
    [ticketReads.batchDetail(project, "batch-1", cursor), {project: selector, classes: ["tickets", "triages"], capability: "ticket_detail_read"}, true],
    [ticketReads.ticketRequests(project, "task-1", cursor), {project: selector, classes: ["tickets", "needs_you"], capability: "needs_you_read"}, true],
    [ticketReads.ticketHealth(project, "task-1"), {project: selector, classes: ["tickets", "projects", "agents"], capability: "ticket_detail_read"}, true],
    [ticketReads.earlierFiles(project, "task-1", cursor), {project: selector, classes: ["tickets"], capability: "ticket_detail_read"}, true],
    [ticketReads.ticketSources(project, "task-1", cursor), {project: selector, classes: ["tickets"], capability: "ticket_detail_read"}, false],
    [ticketReads.submissions(project, "task-1", cursor), {project: selector, classes: ["tickets"], capability: "ticket_detail_read"}, true],
    [ticketReads.submissionDetail(project, "task-1", "sub-1"), {project: selector, classes: ["tickets"], capability: "ticket_detail_read"}, true],
    [ticketReads.note(project, "msg-1"), {project: selector, classes: ["history"], capability: "ticket_detail_read"}, false],
    [ticketReads.noteDeliveries(project, "msg-1", cursor), {project: selector, classes: ["history"], capability: "ticket_detail_read"}, false],
  ];
  for (const [path, expected, wantsCache] of cases) {
    assert.ok(passesEdge(path), `edge should allow ${path}`);
    assert.deepEqual(describe(path), expected, `describe mismatch for ${path}`);
    assert.equal(cacheable(path), wantsCache, `cacheable mismatch for ${path}`);
  }
  assert.equal(describe(`/v1/projects/${selector}/tickets/task-1/unknown`), null);
  assert.equal(isUncacheableTicketRoute(`/v1/projects/${selector}/messages/msg-1`), true);
  assert.equal(isUncacheableTicketRoute(`/v1/projects/${selector}/messages/msg-1/deliveries`), true);
  assert.equal(isUncacheableTicketRoute(`/v1/projects/${selector}/tickets/task-1/sources`), true);
  assert.equal(isUncacheableTicketRoute(`/v1/projects/${selector}/tickets/task-1/submissions`), false);
});

test("encodeTicketFilter and encodeFilter encode trash, multi-tag modes and planned/actual assignees", () => {
  const decoded = raw => JSON.parse(Buffer.from(raw, "base64url").toString("utf8"));
  const trash = decoded(encodeTicketFilter({
    surface: "trash", tag_ids: [scopedKey(project, "t1"), "t2", "t1"], tag_mode: "none",
    planned_assignee: "human", actual_assignee: "sess-1", epic: scopedKey(project, "epic-1"),
  }));
  assert.deepEqual(trash.view, {
    surface: "trash", status_filter: "all", tag_filter: "all", group_by: "status", order_by: "manual",
    tag_ids: ["t1", "t2"], tag_mode: "none", planned_assignee: "human", actual_assignee: "sess-1", epic_id: "epic-1",
  });
  const compat = encodeFilter({status: "queued", tag: "t1", assignee: "ana", archived: true});
  assert.equal(encodeTicketFilter({status: "queued", tag: "t1", assignee: "ana", archived: true}), compat);
});

test("address budget enforces the 16,384-byte limit including /v1/owner/web and cursor reserve", () => {
  const shortPath = ticketReads.tickets(project, {text: "hello"}, null);
  assert.ok(fitsAddressBudget(shortPath, {includeOwnerPrefix: true, reserveCursor: true}));
  const exact = `/v1/tickets?q=${"a".repeat(targetBytes - ownerWebPrefixBytes - 14)}`;
  assert.equal(addressBytes(exact, {includeOwnerPrefix: true}), targetBytes);
  assert.equal(checkAddressBudget(exact), exact);
  assert.throws(() => checkAddressBudget(`${exact}a`), err => err instanceof TooManyFilters
    && err.message === "Too many filters for this list. Remove one first.");
  const manyTags = Array.from({length: 100}, (_, idx) => `tag-${idx}-${"x".repeat(120)}`);
  assert.throws(() => ticketReads.tickets("p".repeat(512), {tag_ids: manyTags, text: "a".repeat(4000)}), TooManyFilters);
});

test("route builders reject invalid enums, limits and ambiguous history targets", () => {
  assert.throws(() => ticketReads.triages(project, {state: "bogus"}));
  assert.throws(() => ticketReads.triageStays(project, "g1", {state: "all"}));
  assert.throws(() => ticketReads.triageBatches(project, "g1", null, 0));
  assert.throws(() => ticketReads.triageBatches(project, "g1", null, 51));
  assert.throws(() => ticketReads.history(project, {}));
  assert.throws(() => ticketReads.history(project, {taskId: "t1", triageId: "g1"}));
  assert.throws(() => ticketReads.history(project, {taskId: "t1", kind: "other"}));
});

test("ticketRouteSpecs decoder names and change families match shared change-families.json bidirectionally", () => {
  assert.deepEqual(ticketRouteSpecs.map(spec => spec.decoder), [
    "decodeTriageStays", "decodeTriageBatches", "decodeBatchDetail", "decodeTicketRequests",
    "decodeTicketHealth", "decodeEarlierFiles", "decodeTicketSources", "decodeSubmissions",
    "decodeSubmissionDetail", "decodeNoteDetail", "decodeNoteDeliveries",
  ]);
  const shared = JSON.parse(readFileSync(new URL("../macos/Tests/Shared/change-families.json", import.meta.url), "utf8"));
  const expectedFamilies = shared.cases.map(entry => entry.family).sort();
  assert.deepEqual(Object.keys(ticketChangeFamilies).sort(), expectedFamilies);
  for (const {family, classes} of shared.cases) {
    assert.deepEqual(ticketChangeFamilies[family], classes, `class mismatch for family ${family}`);
  }
  for (const quiet of shared.quiet_families) {
    assert.equal(Object.hasOwn(ticketChangeFamilies, quiet), false, `quiet family ${quiet} must not be listed`);
  }
});
