import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {createHost, writeMethods} from "./host.js";
import {
  TicketHost, buildTicketIntent, bulkMaxTickets, bulkTaskIdsMaxBytes, fieldMaxBytes, placeMaxBytes,
  readTicketsPlace, rowMenuAction, ticketIntentKinds, writeTicketsPlace,
} from "./ticket-intents.js";

const project = "proj-demo";
const handle = "0123456789abcdef0123456789abcdef";
const parity = JSON.parse(readFileSync(new URL("../macos/Tests/Shared/ticket-bridge-parity.json", import.meta.url), "utf8"));

test("every closed ticket intent kind builds cleanly with valid arguments and matches shared bridge parity", () => {
  const substitute = obj => Object.fromEntries(Object.entries(obj).map(([k, v]) => [
    k, v === "$FILE_HANDLE" || v === "$LINK_HANDLE" ? handle : v,
  ]));
  const seenKinds = new Set(["place"]);
  for (const item of parity.intents) {
    seenKinds.add(item.kind);
    const actual = buildTicketIntent(item.kind, substitute(item.input));
    assert.deepEqual(actual, substitute(item.wire), `wire mismatch for ${item.name}`);
  }
  assert.deepEqual([...seenKinds].sort(), Object.keys(ticketIntentKinds).sort());
  const placeWire = buildTicketIntent("place", {place: writeTicketsPlace(parity.place.input)});
  assert.equal(placeWire.place, parity.place.canonical);
  assert.deepEqual(readTicketsPlace(parity.place.canonical), JSON.parse(parity.place.canonical));
});

test("hostile intent payloads are refused: unknown kinds, extra fields, raw URLs, oversized values and bad bulk sets", () => {
  const rejected = [
    ["task_transition", {project_id: project, task_id: "task-1"}],
    ["ticket_change", {project_id: project, task_id: "task-1", revision: "1", what: "status", new_status: "done"}],
    ["ticket_change", {project_id: project, task_id: "task-1", revision: "1", what: "delete"}],
    ["ticket_change", {project_id: project, task_id: "task-1", revision: "1", what: "status", anchor: {x: 99_999, y: 0}}],
    ["ticket_selection", {project_id: project, task_id: "task-1", triage_id: "triage-1", revision: "1"}],
    ["note", {project_id: project}],
    ["files_add", {project_id: project, task_id: "task-1"}],
    ["note", {project_id: project, task_id: "t1", triage_id: "g1"}],
    ["review_form", {project_id: project, task_id: "t1", form: "waive", request_id: "r1", finding_id: "f1"}],
    ["native_sheet", {sheet: "project_settings"}],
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
      version: 1, modifier: "Ctrl", capabilities: ["ticket_selection", "row_menu", "place", "native_page"],
      place: writeTicketsPlace({project, openTriages: [{project, id: "triage-1"}], segment: "files", scrollTop: 120}),
      request: async (kind, payload) => { calls.push([kind, payload]); return {ok: true}; },
    },
  };
  const host = new TicketHost(scope);
  assert.deepEqual([host.available, host.hasStrip, host.modifier], [true, true, "Ctrl "]);
  assert.deepEqual(host.place.openTriages, [{id: "triage-1", project}]);
  await assert.rejects(host.ask("ticket_form", {project_id: project, task_id: "task-1", revision: "1", form: "title"}));
  for (const payload of [{}, {project_id: project, page: "tickets"}, {project_id: project, page: "epics"}]) {
    await assert.rejects(host.ask("native_page", payload), /Unknown ticket intent/);
  }
  assert.deepEqual(calls, []);
  const menu = rowMenuAction(host, {projectId: project, taskId: "task-1", anchor: {x: 4, y: 8}});
  assert.equal(menu.mode, "host");
  await menu.ask();
  assert.equal(calls[0][0], "row_menu");
  host.offer({refresh() {}, move() {}, select() {}, find() {}, back() {}, close() {}, preview() {}}, scope);
  assert.deepEqual(Object.keys(scope.__checklistPage).sort(), ["back", "close", "find", "move", "preview", "refresh", "select", "setTextScale", "version"]);
});

test("tickets place note never stores search text and trims long open-triage lists within 8,000 bytes", () => {
  const raw = writeTicketsPlace({
    tab: "epics", project, openTriages: ["triage-1"], paneWidth: 480, segment: "notes", scrollTop: 310,
    anchors: [{item: `ticket:${JSON.stringify([project, "task-1"])}`, top: 24}],
    open: {kind: "ticket", project, id: "task-1"}, text: "secret search", search: "secret",
  });
  assert.doesNotMatch(raw, /secret/);
  assert.deepEqual(readTicketsPlace(raw), {
    anchors: [{item: `ticket:${JSON.stringify([project, "task-1"])}`, top: 24}],
    kind: "tickets", open: {id: "task-1", kind: "ticket", project},
    openTriages: [{id: "triage-1", project}], paneWidth: 480, project, scrollTop: 310, segment: "notes", tab: "epics",
  });
  assert.equal(readTicketsPlace(JSON.stringify({kind: "media", openTriages: []})), null);
  const huge = Array.from({length: 64}, (_, i) => ({project, id: `triage-${i}-${"a".repeat(200)}`}));
  const trimmed = writeTicketsPlace({project, openTriages: huge});
  assert.ok(Buffer.byteLength(trimmed, "utf8") <= placeMaxBytes);
  assert.ok(readTicketsPlace(trimmed).openTriages.length < huge.length);
});

test("browser owner authority admits ticket mutations and refuses host-only broker commands (CL-1034)", async t => {
  assert.deepEqual([...writeMethods].sort(), ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"]);
  const sent = t.mock.method(globalThis, "fetch", async () => new Response("{}"));
  const host = createHost({});
  const csrf = `${"A".repeat(42)}A`;
  for (const method of ["task_transition", "task_edit", "task_bulk_edit", "task_archive", "task_create"]) {
    await host.write({method, projectId: project, args: {}, commandId: "c1", csrf, signal: null});
  }
  assert.equal(sent.mock.callCount(), 5);
  for (const method of ["codex_thread_start", "agent_message_send", "t3_thread_start", "session_attach_task"]) {
    assert.throws(() => host.write({method, projectId: project, args: {}, commandId: "c1", csrf, signal: null}), /Unsupported/, method);
  }
  assert.equal(sent.mock.callCount(), 5);
});
