/* Unit tests for Triage detail (Tickets, Notes, Batches, History, orchestration, intents) and read-only Batch view (CL-864 T6: rows 104-110). */
import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {detailSegments} = await import("./detail-segments.js");
const {TicketHost} = await import("./ticket-intents.js");
const {openNewTriage, renderTriageDetail, requestTriageAction, triageMenuItems, triagePaths} = await import("./triage-detail.js");
const {ticketReads} = await import("./ticket-routes.js");
const {appendBatchMembers, batchDetailPath, renderBatchDetail} = await import("./batch-view.js");
const {passesEdge} = await import("./testing/edge.js");
const {TicketTestServer} = await import("./testing/ticket-server.js");

function desktopTriageHost() {
  const intents = [];
  const bridge = {version: 1, capabilities: ["group_form", "note", "ticket_selection"], request: (kind, payload) => { intents.push({kind, payload}); return {ok: true}; }};
  return {host: new TicketHost({__checklistHost: bridge}), calls: intents};
}

const sampleTriage = {
  id: "triage-1", project_id: "proj-demo", key: "CL-T1", name: "Pass 42 · Shared ticket pages",
  purpose: "Coordinate T0-T8 ticket page rollout.", revision: "4", archived: false, member_count: "3",
  orchestrator: {label: "Painter", provider: "claude", current: true},
  status_counts: [{category: "active", name: "In progress", count: "1"}, {category: "blocked", name: "Blocked", count: "2"}],
  orchestration: {state: "active", connection: "claude-t3-live", progress: "Staging T6 groups", started_at: "2026-12-26T16:00:00Z"},
  created_at: "2026-12-26T15:30:00Z",
};

const sampleBatchDetail = {
  summary: {
    id: "batch-1", project_id: "proj-demo", triage_id: "triage-1", name: "Round 1 · Shared ground",
    phase: "review", state: "open", member_count: "2", created_at: "2026-12-26T16:20:00Z", submitted_at: "2026-12-26T17:30:00Z", finished_at: null,
  },
  reason: "Combined verification round.",
  members: [
    {ticket: {id: "task-1", project_id: "proj-demo", key: "CL-101", title: "List view", status_name: "Blocked", status_category: "blocked"}, state: "pending_review", verdict: null, reason: "Waiting on CL-102"},
    {ticket: {id: "task-2", project_id: "proj-demo", key: "CL-102", title: "Shared ground", status_name: "In progress", status_category: "active"}, state: "reviewed", verdict: "pass", reason: "Checks passed"},
  ],
  more_members: "cursor-2",
  dispatch: {text: "Dispatched to independent reviewer", actor: "Painter", at: "2026-12-26T17:31:00Z"},
  disposition: {text: "Awaiting final verdict", actor: null, at: "2026-12-26T17:45:00Z"},
  facts: [{name: "Batch ID", value: "batch-1"}, {name: "Manifest SHA-256", value: "a".repeat(64)}],
};

test("all four Triage segments register with T0 detailSegments and all Triage/Batch read routes pass edge & TicketTestServer", () => {
  for (const seg of ["tickets", "notes", "batches", "history"]) {
    assert.equal(detailSegments.has("triage", seg), true, `segment ${seg} registered`);
  }
  const routes = [
    triagePaths.members("proj-demo", "triage-1"),
    ticketReads.history("proj-demo", {triageId: "triage-1"}), // What the Notes segment asks for.
    triagePaths.batches("proj-demo", "triage-1"),
    triagePaths.stays("proj-demo", "triage-1", "current"),
    triagePaths.stays("proj-demo", "triage-1", "past"),
    batchDetailPath("proj-demo", "batch-1"),
    batchDetailPath("proj-demo", "batch-1", "cursor_2"),
  ];
  for (const route of routes) assert.ok(passesEdge(route), route);

  const server = new TicketTestServer({project: "proj-demo"});
  assert.equal(server.answer(ticketReads.history("proj-demo", {triageId: "triage-1"})).status, 200);
  assert.equal(server.answer(triagePaths.batches("proj-demo", "triage-1")).status, 200);
  assert.equal(server.answer(triagePaths.stays("proj-demo", "triage-1", "current")).status, 200);
  assert.equal(server.answer(batchDetailPath("proj-demo", "batch-1")).status, 200);

  server.oldServer = true;
  assert.equal(server.answer(triagePaths.batches("proj-demo", "triage-1")).status, 404);
});

test("renderTriageDetail keeps Triage notes read-only in browser, hides IDs/connection until Details expands, and supports all 4 panels", async () => {
  const panels = {
    tickets: {rows: [{id: "task-1", project_id: "proj-demo", key: "CL-101", title: "List view", status_name: "Blocked", status_category: "blocked"}]},
    notes: {rows: [{id: "msg-triage-1", actor: "Owner", occurred_at: "2026-12-26T17:30:00Z", delivery_state: "saved_for_pickup", text_preview: "Land Contract first."}]},
    batches: {rows: [sampleBatchDetail.summary]},
    history: {stayState: "all", stays: [{id: "stay-1", ticket: {id: "task-1", project_id: "proj-demo", key: "CL-101", title: "List view"}, joined_at: "2026-12-26T16:15:00Z", join_reason: "Added", exited_at: null, actor: null}]},
  };

  // Browser notes panel: strictly read-only, zero note composer or write button.
  const notesView = renderTriageDetail(sampleTriage, {segment: "notes", panels, host: null, detailsOpen: false});
  assert.ok(notesView.textContent.includes("Triage notes are sent in the Checklist desktop app."));
  assert.equal(notesView.querySelector('[data-key="triage:write-note"]'), null);
  assert.equal(notesView.querySelector("textarea"), null);
  assert.ok(!notesView.textContent.includes("triage-1"), "no raw Triage ID outside Details");
  assert.ok(!notesView.textContent.includes("claude-t3-live"), "no raw connection outside Details");
  assert.ok(notesView.textContent.includes("Orchestrating"));
  assert.ok(notesView.textContent.includes("Painter"));

  // History panel uses "an agent" when actor is null (agents_read withheld).
  const historyView = renderTriageDetail(sampleTriage, {segment: "history", panels, host: null});
  assert.ok(historyView.textContent.includes("By an agent"));
  assert.ok(historyView.textContent.includes("CL-101"));

  // Batches panel handles older server gracefully.
  const oldBatches = renderTriageDetail(sampleTriage, {segment: "batches", panels: {batches: {unavailable: true}}, host: null});
  assert.ok(oldBatches.textContent.includes("not available from this server yet"));

  // Details expanded shows Triage ID and connection.
  const expanded = renderTriageDetail(sampleTriage, {segment: "tickets", panels, detailsOpen: true});
  assert.ok(expanded.textContent.includes("triage-1"));
  assert.ok(expanded.textContent.includes("claude-t3-live"));
});

test("triageMenuItems and group_form intents enforce orchestration archive guard and desktop-only actions", async () => {
  const {host, calls} = desktopTriageHost();
  const activeItems = triageMenuItems(sampleTriage, host);
  assert.deepEqual(activeItems.map(i => i.id), ["edit", "members", "status", "orchestrate", "finish", "archive"]);
  assert.equal(activeItems.find(i => i.id === "archive").disabled, true, "actively orchestrated Triage disables archive");
  assert.equal(activeItems.find(i => i.id === "finish").danger, true);

  const planItems = triageMenuItems({...sampleTriage, orchestration: {state: "plan"}}, host);
  assert.deepEqual(planItems.map(i => i.id), ["edit", "members", "status", "orchestrate", "archive"]);
  assert.equal(planItems.find(i => i.id === "archive").disabled, false);
  assert.deepEqual(triageMenuItems(sampleTriage, null), []);

  await openNewTriage(host, "proj-demo");
  await requestTriageAction(host, sampleTriage, "status");
  await requestTriageAction(host, sampleTriage, "orchestrate");
  assert.deepEqual(calls, [
    {kind: "group_form", payload: {project_id: "proj-demo", group: "triage", form: "new"}},
    {kind: "group_form", payload: {project_id: "proj-demo", group: "triage", group_id: "triage-1", revision: "4", form: "status"}},
    {kind: "group_form", payload: {project_id: "proj-demo", group: "triage", group_id: "triage-1", revision: "4", form: "orchestrate"}},
  ]);

  // Desktop Notes panel shows Write a note button focusing native strip via `note` intent.
  const desktopNotes = renderTriageDetail(sampleTriage, {segment: "notes", panels: {notes: {rows: []}}, host});
  assert.ok(desktopNotes.querySelector('[data-key="triage:write-note"]'));
});

test("renderBatchDetail is strictly read-only, merges paged members without duplicates and hides hashes in Details", () => {
  const folded = renderBatchDetail(sampleBatchDetail, {detailsOpen: false, onMoreMembers: () => {}});
  assert.ok(folded.textContent.includes("Read only"));
  assert.ok(folded.textContent.includes("Verdict: pass"));
  assert.ok(folded.textContent.includes("Dispatched to independent reviewer"));
  assert.ok(!folded.textContent.includes("a".repeat(64)), "SHA-256 hidden while Details is folded");
  assert.ok(!folded.textContent.includes("batch-1"), "Batch ID hidden while Details is folded");
  assert.ok(folded.querySelector('[data-key="batch:more-members"]'));

  const expanded = renderBatchDetail(sampleBatchDetail, {detailsOpen: true});
  assert.ok(expanded.textContent.includes("a".repeat(64)), "SHA-256 visible inside expanded Details");
  assert.ok(expanded.textContent.includes("batch-1"));

  const merged = appendBatchMembers(sampleBatchDetail, {
    summary: sampleBatchDetail.summary,
    members: [
      sampleBatchDetail.members[0],
      {ticket: {id: "task-3", project_id: "proj-demo", key: "CL-103", title: "Third", status_name: "Done", status_category: "done"}, state: "reviewed", verdict: "pass", reason: null},
    ],
    more_members: null,
  });
  assert.deepEqual(merged.members.map(m => m.ticket.id), ["task-1", "task-2", "task-3"]);
  assert.equal(merged.more_members, null);
});
