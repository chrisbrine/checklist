import assert from "node:assert/strict";
import {test} from "node:test";
import {ticketApp, project, skip} from "./testing/ticket-app.js";
import {loadExampleReply} from "./testing/ticket-server.js";
const {groupFor} = await import("./group-pane.js");
const {epicCatalog, epicSpec} = await import("./group-catalog.js");
const {renderTriageDetail, renderTriageNotesPanel} = await import("./triage-detail.js");
const {TicketHost} = await import("./ticket-intents.js");
const {scopedKey} = await import("./routes.js");

const key = (node, id) => node.querySelector(`[data-key="${id}"]`);
function press(node, id) {
  const control = key(node, id);
  assert.ok(control, id);
  for (const click of control.listeners.get("click")) click({currentTarget: control, stopPropagation() {}});
}

const setup = t => ticketApp(t, {capabilities: ["ticket_selection", "group_form", "note"]});

function loadGroup(pane, kind, id, segment = "tickets") {
  pane.extras = {};
  pane.view = {kind, project, id};
  pane.segmentState.select("triage", segment);
  return groupFor(pane).load(new AbortController().signal);
}

test("Triage notes and batches use the scoped decoder and keep native actions out of the browser", {skip}, async t => {
  const {pane, calls, reads} = setup(t);
  const [members] = await loadGroup(pane, "triage", "triage-1");
  assert.ok(key(members, "triage-ticket:" + scopedKey(project, "task-1")));
  assert.deepEqual(calls[0], {kind: "ticket_selection", payload: {project_id: project, triage_id: "triage-1", revision: "4"}});
  const [notes] = await loadGroup(pane, "triage", "triage-1", "notes");
  assert.match(notes.textContent, /Land Contract/);
  press(notes, "notes:focus-strip");
  assert.deepEqual(calls.at(-1), {kind: "note", payload: {project_id: project, triage_id: "triage-1"}});
  assert.ok(reads.some(path => path.includes("history?triage_id=triage-1")));
  pane.host = new TicketHost({});
  const [browser] = await loadGroup(pane, "triage", "triage-1", "notes");
  assert.equal(key(browser, "notes:focus-strip"), null);
  const [batches] = await loadGroup(pane, "triage", "triage-1", "batches");
  assert.ok(key(batches, "batch:" + scopedKey(project, "batch-1")));
  const [batch] = await loadGroup(pane, "batch", "batch-1");
  assert.match(batch.textContent, /Round 1/);
  const [stays] = await loadGroup(pane, "triage", "triage-1", "history");
  assert.match(stays.textContent, /Joined/);
});

test("Epics use search, progress and paged tickets from the main application's reader", {skip}, async t => {
  const {app, pane, calls} = setup(t);
  app.state.tab = "epics";
  const spec = epicSpec(app, "Demo · Epics");
  const {data} = await app.reader.json(spec.build(null), spec.decoder, spec.scope);
  const [catalog] = epicCatalog(data, app).nodes;
  assert.ok(key(catalog, "epic:" + scopedKey(project, "epic-1")));
  press(catalog, "epics:new");
  assert.deepEqual(calls.at(-1), {kind: "group_form", payload: {project_id: project, group: "epic", form: "new"}});
  const [detail] = await loadGroup(pane, "epic", "epic-1");
  assert.match(detail.textContent, /9 of 14/);
  assert.ok(key(detail, "epic-ticket:" + scopedKey(project, "task-1")));
  assert.equal(key(detail, "epic:surface:open").getAttribute("aria-pressed"), "true");
});

test("recovery connection takes precedence and a missing Triage cannot open the note strip", () => {
  const triage = loadExampleReply("triage-members").data.triage;
  triage.orchestration = {state: "active", connection: "recovery_required"};
  const panel = renderTriageDetail(triage);
  assert.match(panel.textContent, /Recovery required/);
  assert.equal(key(renderTriageNotesPanel({}, {host: {can: () => true, hasStrip: true}}), "triage:write-note"), null);
});
