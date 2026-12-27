import assert from "node:assert/strict";
import {test} from "node:test";
import {createHost, writeMethods} from "./host.js";
import {
  TicketHost, buildTicketIntent, bulkMaxTickets, bulkTaskIdsMaxBytes, fieldMaxBytes, placeMaxBytes,
  readTicketsPlace, rowMenuAction, ticketIntentKinds, writeTicketsPlace,
} from "./ticket-intents.js";

const project = "proj-demo";
const handle = "0123456789abcdef0123456789abcdef";

test("every closed ticket intent kind builds cleanly with valid arguments", () => {
  const valid = [
    ["ticket_selection", {project_id: project, task_id: "task-1", revision: "4"}],
    ["ticket_selection", {project_id: project, triage_id: "triage-1", revision: "2"}],
    ["deselect", {project_id: project}],
    ["ticket_change", {project_id: project, task_id: "task-1", revision: "4", what: "status", anchor: {x: 10, y: 20, width: 80, height: 30}}],
    ["ticket_form", {project_id: project, task_id: "task-1", revision: "4", form: "archive"}],
    ["new_ticket", {project_id: project, epic_id: "epic-1"}],
    ["note", {project_id: project, task_id: "task-1"}],
    ["note_correct", {project_id: project, message_id: "msg-1"}],
    ["files_add", {project_id: project, task_id: "task-1"}],
    ["file_manage", {project_id: project, task_id: "task-1", handle}],
    ["file_lookup", {project_id: project, task_id: "task-1"}],
    ["source_lookup", {project_id: project, task_id: "task-1"}],
    ["handles", {project_id: project, task_id: "task-1"}],
    ["hand_out", {project_id: project, handle}],
    ["row_menu", {project_id: project, task_id: "task-1", anchor: {x: 12, y: 40}}],
    ["copy_text", {project_id: project, message_id: "msg-1", part: "source"}],
    ["group_form", {project_id: project, group: "triage", group_id: "triage-1", revision: "2", form: "orchestrate"}],
    ["bulk_form", {project_id: project, task_ids: ["task-1", "task-2"], change: "status"}],
    ["bulk_form", {project_id: project, change: "undo"}],
    ["work_form", {project_id: project, task_id: "task-1", revision: "4", form: "complete"}],
    ["review_form", {project_id: project, task_id: "task-1", form: "waive", finding_id: "find-1"}],
    ["handoff_form", {project_id: project, task_id: "task-1", form: "codex"}],
    ["open_request", {project_id: project, request_id: "req-1"}],
    ["open_project", {project_id: project}],
    ["native_sheet", {project_id: project, sheet: "project_settings"}],
    ["native_page", {project_id: project, page: "epics"}],
    ["view", {project_id: project, query: {status: "blocked"}, open: {kind: "ticket", id: "task-1"}}],
    ["saved_view", {project_id: project, form: "save", name: "My view"}],
    ["place", {place: writeTicketsPlace({openTriages: ["triage-1"], detailWidth: 520, segment: "work"})}],
  ];
  assert.deepEqual([...new Set(valid.map(([k]) => k))].sort(), Object.keys(ticketIntentKinds).sort());
  for (const [kind, args] of valid) assert.ok(buildTicketIntent(kind, args), kind);
});

test("hostile intent payloads are refused: unknown kinds, extra fields, raw URLs, oversized values and bad bulk sets", () => {
  const rejected = [
    ["task_transition", {project_id: project, task_id: "task-1"}],
    ["ticket_change", {project_id: project, task_id: "task-1", revision: "1", what: "status", new_status: "done"}],
    ["ticket_change", {project_id: project, task_id: "task-1", revision: "1", what: "delete"}],
    ["ticket_selection", {project_id: project, task_id: "task-1", triage_id: "triage-1", revision: "1"}],
    ["hand_out", {project_id: project, handle: "https://evil.example/payload"}],
    ["file_lookup", {project_id: project, task_id: "task-1", attachment_id: "att-1"}],
    ["source_lookup", {project_id: project, task_id: "task-1", source_id: "src-1"}],
    ["bulk_form", {project_id: project, change: "status"}],
    ["bulk_form", {project_id: project, task_ids: [], change: "status"}],
    ["bulk_form", {project_id: project, task_ids: ["task-1", "task-1"], change: "status"}],
    ["bulk_form", {project_id: project, task_ids: Array.from({length: bulkMaxTickets + 1}, (_, i) => `t-${i}`), change: "status"}],
    ["saved_view", {project_id: project, form: "save", name: "a".repeat(fieldMaxBytes + 1)}],
    ["place", {place: "x".repeat(placeMaxBytes + 1)}],
  ];
  for (const [kind, args] of rejected) assert.throws(() => buildTicketIntent(kind, args), undefined, `${kind}`);
  // 200 max-length 512-byte IDs fit within 131,072 bytes.
  const twoHundred = Array.from({length: bulkMaxTickets}, (_, i) => `${String(i).padStart(3, "0")}-${"x".repeat(500)}`);
  const built = buildTicketIntent("bulk_form", {project_id: project, task_ids: twoHundred, change: "archive"});
  assert.ok(Buffer.byteLength(built.task_ids, "utf8") <= bulkTaskIdsMaxBytes);
});

test("TicketHost enforces capabilities, offers read-only navigation hooks and exposes row menu modes", async () => {
  const browserHost = new TicketHost({});
  assert.equal(browserHost.available, false);
  assert.equal(browserHost.hasStrip, false);
  await assert.rejects(browserHost.ask("deselect", {project_id: project}));
  assert.equal(rowMenuAction(browserHost, {projectId: project, taskId: "task-1"}).mode, "browser");

  const calls = [];
  const scope = {
    document: {documentElement: {dataset: {}, style: {setProperty() {}}}},
    dispatchEvent() {},
    __checklistHost: {
      version: 1, modifier: "Ctrl", capabilities: ["ticket_selection", "row_menu", "place"],
      place: writeTicketsPlace({openTriages: ["triage-1"], segment: "files", scrollTop: 120}),
      request: async (kind, payload) => { calls.push([kind, payload]); return {ok: true}; },
    },
  };
  const host = new TicketHost(scope);
  assert.deepEqual([host.available, host.hasStrip, host.modifier], [true, true, "Ctrl "]);
  assert.deepEqual(host.place.openTriages, ["triage-1"]);
  await assert.rejects(host.ask("ticket_form", {project_id: project, task_id: "task-1", revision: "1", form: "title"}));
  const menu = rowMenuAction(host, {projectId: project, taskId: "task-1", anchor: {x: 4, y: 8}});
  assert.equal(menu.mode, "host");
  await menu.ask();
  assert.equal(calls[0][0], "row_menu");
  host.offer({refresh() {}, move() {}, select() {}, find() {}, back() {}, close() {}, preview() {}}, scope);
  assert.deepEqual(Object.keys(scope.__checklistPage).sort(), ["back", "close", "find", "move", "preview", "refresh", "select", "setTextScale", "version"]);
});

test("tickets place note never stores search text and trims long open-triage lists within 8,000 bytes", () => {
  const raw = writeTicketsPlace({openTriages: ["triage-1"], detailWidth: 480, segment: "notes", scrollTop: 310, anchor: "task-1", text: "secret search", search: "secret"});
  assert.doesNotMatch(raw, /secret/);
  assert.deepEqual(readTicketsPlace(raw), {kind: "tickets", openTriages: ["triage-1"], detailWidth: 480, segment: "notes", scrollTop: 310, anchor: "task-1"});
  assert.equal(readTicketsPlace(JSON.stringify({kind: "media", openTriages: []})), null);
  const huge = Array.from({length: 200}, (_, i) => `triage-${i}-${"a".repeat(80)}`);
  const trimmed = writeTicketsPlace({openTriages: huge});
  assert.ok(Buffer.byteLength(trimmed, "utf8") <= placeMaxBytes);
  assert.ok(readTicketsPlace(trimmed).openTriages.length < huge.length);
});

test("browser authority stays closed to the four literal owner commands", t => {
  assert.deepEqual([...writeMethods].sort(), ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"]);
  const sent = t.mock.method(globalThis, "fetch", async () => new Response("{}"));
  const host = createHost({});
  const csrf = "A".repeat(43);
  for (const method of ["task_transition", "task_edit", "task_bulk_edit", "task_archive", "task_create", "work_claim"]) {
    assert.throws(() => host.write({method, projectId: project, args: {}, commandId: "c1", csrf, signal: null}), /Unsupported/, method);
  }
  assert.equal(sent.mock.callCount(), 0);
});
