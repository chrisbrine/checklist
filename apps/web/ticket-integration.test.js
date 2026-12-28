import assert from "node:assert/strict";
import {test} from "node:test";
import {ticketApp, project, skip} from "./testing/ticket-app.js";
const {ui} = await import("./layout.js");
const {renderReviewsSection} = await import("./review-view.js");

const key = id => ui.detailBody.querySelector(`[data-key="${id}"]`);
const handle = "a".repeat(32);
const capabilities = ["ticket_selection", "handles", "ticket_change", "ticket_form", "work_form", "review_form", "files_add", "file_manage", "hand_out"];
function press(id) {
  const node = key(id);
  assert.ok(node, id);
  for (const click of node.listeners.get("click")) click({currentTarget: node});
}

function setup(t, desktop = true) {
  return ticketApp(t, {capabilities: desktop ? capabilities : [], reply: kind =>
    kind === "handles" ? {handles: JSON.stringify({files: [{id: "att-1", handle}]})} : null});
}

const ticket = {kind: "ticket", project, id: "task-1", title: "CL-101"};

test("the production pane opens native panels for the displayed revision and file handle", {skip}, async t => {
  const {pane, calls} = setup(t);
  await pane.show(ticket, "row");
  assert.deepEqual(calls.map(c => c.kind), ["handles", "ticket_selection"]);
  press("edit-fact:tags");
  assert.equal(calls.at(-1).kind, "ticket_change");
  assert.equal(calls.at(-1).payload.revision, "5");
  press("detail:more");
  press("edit-form:archive");
  assert.deepEqual(calls.at(-1), {kind: "ticket_form", payload: {project_id: project, task_id: "task-1", revision: "5", form: "archive"}});
  pane.segmentState.select("ticket", "files");
  await pane.load("passive");
  press("file-manage:att-1");
  assert.deepEqual(calls.at(-1), {kind: "file_manage", payload: {project_id: project, task_id: "task-1", handle}});
  press("files:add");
  assert.deepEqual(calls.at(-1), {kind: "files_add", payload: {project_id: project, task_id: ticket.id, revision: "5"}});
});

test("Files Add keeps the rendered revision when a collapsed Triage member refreshes in the list", {skip}, async t => {
  let listRevision = "5";
  const {app, pane, calls} = ticketApp(t, {
    capabilities: [...capabilities, "view", "place"],
    reply(kind, payload) {
      if (kind === "view" && !payload.query) return {
        project, tab: "tickets", query: JSON.stringify({project}), open: JSON.stringify([ticket]), openTriages: "[]",
      };
    },
    adapt(body, decoder) {
      if (decoder === "decodeRichTickets") body.data.tickets_page.units.find(u => u.ticket?.id === ticket.id).ticket.revision = listRevision;
    },
  });
  await app.main.load("initial");
  pane.segmentState.select("ticket", "files");
  await pane.load("passive");
  listRevision = "6";
  await app.main.load("passive");
  assert.equal(app.main.page.data.tickets_page.units.find(u => u.ticket?.id === ticket.id).ticket.revision, "6");
  assert.ok(!app.main.orderedTickets.some(row => row.id === ticket.id));
  assert.equal(pane.data.summary.revision, "5");
  press("files:add");
  assert.deepEqual(calls.at(-1), {kind: "files_add", payload: {project_id: project, task_id: ticket.id, revision: "5"}});
});

test("the native drop target changes only after the refreshed ticket replaces the visible detail", {skip}, async t => {
  let refresh = false, started, release;
  const pending = new Promise(resolve => { started = resolve; });
  const held = new Promise(resolve => { release = resolve; });
  const painted = [];
  const priority = () => key("edit-fact:priority")?.textContent;
  const {pane, calls} = ticketApp(t, {capabilities, reply(kind, payload) {
    if (kind === "ticket_selection") painted.push([payload.revision, priority()]);
  }, async adapt(body, decoder) {
    if (!refresh) return;
    if (decoder === "decodeTicketDetail") Object.assign(body.data.item.summary, {revision: "6", priority: "low"});
    if (decoder === "decodeTicketRelations") { started(); await held; }
  }});
  pane.segmentState.select("ticket", "files");
  await pane.show(ticket, "row");
  assert.match(priority(), /High/);
  const high = priority();
  refresh = true;
  const loading = pane.load("passive");
  try {
    await pending;
    assert.equal(priority(), high);
    assert.deepEqual(painted, [["5", high]]);
    press("files:add");
    assert.equal(calls.at(-1).payload.revision, "5");
  } finally { release(); }
  await loading;
  assert.match(priority(), /Low/);
  assert.deepEqual(painted, [["5", high], ["6", priority()]]);
  press("files:add");
  assert.equal(calls.at(-1).payload.revision, "6");
});

test("Work uses scoped Wasm reads, folds verification and opens the exact review gate", {skip}, async t => {
  const {pane, calls, reads} = setup(t);
  await pane.show(ticket, "row");
  assert.equal(reads.some(p => p.endsWith("/health")), false);
  pane.segmentState.select("ticket", "work");
  await pane.load("passive");
  for (const part of ["health", "attempts", "review", "sources", "submissions"]) {
    assert.ok(reads.some(p => p.includes("/task-1/" + part)), part);
  }
  assert.doesNotMatch(ui.detailBody.textContent, /a{64}/);
  press("work:gate-verify:gate-1");
  assert.match(ui.detailBody.textContent, /a{64}/);
  press("work:inspect-gate:gate-1");
  assert.deepEqual(calls.at(-1), {kind: "review_form", payload: {project_id: project, task_id: "task-1", request_id: "gate-1", form: "inspect"}});
});

test("a decided rejection has no Retry action, matching the native form", () => {
  for (const state of ["decided", "blocked", "evidence_requested"]) {
    const gate = {kind: "gate", id: "gate-1", state, verdict: "reject", gate: "review", is_current: true};
    const panel = renderReviewsSection({host: {can: () => true}, detail: {summary: {id: "task-1", project_id: project}}, review: {rows: [gate]}});
    assert.equal(Boolean(panel.querySelector('[data-key="work:retry:gate-1"]')), state !== "decided");
  }
});

test("browser ticket detail has no native mutations", {skip}, async t => {
  const {pane, calls} = setup(t, false);
  for (const segment of ["ticket", "work", "files"]) {
    pane.segmentState.select("ticket", segment);
    await pane.show(ticket, "row");
    for (const id of ["edit-fact:tags", "work:inspect-gate:gate-1", "files:add"]) assert.equal(key(id), null);
  }
  assert.deepEqual(calls, []);
});

test("Trash keeps the brief and hides native edits, Work and notes even if Work was active", {skip}, async t => {
  const {pane, calls, reads} = ticketApp(t, {capabilities, adapt(fixture, decoder) {
    if (decoder === "decodeTicketDetail") fixture.data.item.summary.trashed = true;
  }});
  pane.segmentState.select("ticket", "work");
  await pane.show(ticket, "row");
  assert.match(ui.detailBody.textContent, /Brief/);
  assert.equal(key("edit-fact:status"), null);
  assert.equal(key("segment:ticket:notes"), null);
  assert.equal(key("segment:ticket:work"), null);
  pane.selectSegment("files");
  assert.deepEqual(calls, []);
  assert.equal(reads.length, 1);
  assert.deepEqual(pane.paths(), reads);
});

test("a second attachment page refreshes native handles for newly displayed files", {skip}, async t => {
  let second = false;
  const {pane, calls} = ticketApp(t, {
    capabilities,
    adapt(fixture, decoder, scope, path) {
      if (decoder !== "decodeTicketAttachments") return;
      if (path.includes("cursor=next-file")) {
        second = true;
        fixture.data.rows[0].id = "att-2";
      } else Object.assign(fixture.data, {has_more: true, next_cursor: "next-file"});
    },
    reply(kind) {
      if (kind === "handles") return {handles: JSON.stringify({files: second ? [{id: "att-2", handle}] : []})};
    },
  });
  pane.segmentState.select("ticket", "files");
  await pane.show(ticket, "row");
  assert.equal(key("file-manage:att-2"), null);
  await pane.loadSection("attachments", true);
  press("file-manage:att-2");
  assert.deepEqual(calls.at(-1), {kind: "file_manage", payload: {project_id: project, task_id: ticket.id, handle}});
});

test("an older submission reply arriving last cannot replace the newly chosen evidence", {skip}, async t => {
  const pending = Promise.withResolvers(), started = Promise.withResolvers();
  const {pane} = ticketApp(t, {adapt: async (fixture, decoder, scope) => {
    if (decoder !== "decodeSubmissionDetail" || scope.object_id !== "sub-0") return;
    started.resolve();
    await pending.promise;
    fixture.data.item.summary.id = "sub-0";
    fixture.data.item.summary.is_current = false;
  }});
  pane.segmentState.select("ticket", "work");
  await pane.show(ticket, "row");
  press("work:sub:sub-0");
  await started.promise;
  press("work:sub:sub-1");
  pending.resolve();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pane.extras.submission.summary.id, "sub-1");
  assert.equal(key("work:sub:sub-1").getAttribute("aria-pressed"), "true");
});

test("browser Work opens the submitted XML version in the verified text inspector", {skip}, async t => {
  const {pane, calls} = setup(t, false);
  let inspected;
  pane.textInspector.show = item => { inspected = item; };
  pane.segmentState.select("ticket", "work");
  await pane.show(ticket, "row");
  press("work:inspect:att-1");
  assert.equal(inspected.label, "layout-results.xml");
  assert.equal(inspected.version, "1");
  assert.equal(inspected.sha256, "1".repeat(64));
  assert.match(inspected.path, /task-1.*att-1/);
  assert.deepEqual(calls, []);
});
