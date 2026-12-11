import assert from "node:assert/strict";
import {existsSync, readFileSync, readdirSync, statSync} from "node:fs";
import {join, resolve} from "node:path";
import {test} from "node:test";
import {fileURLToPath, pathToFileURL} from "node:url";
import {readEvents} from "./events.js";
import {MacHost, WebHost, createHost, host, useHost} from "./host.js";
import {AccessRequired, BrowserSession, readPage} from "./read.js";
import {projectSelector} from "./routes.js";

const csrf = `${"B".repeat(42)}w`;
const command = "10000000-0000-4000-8000-000000000001";

/** A native message handler that records posts and answers through `reply(request)` when it returns a value. */
function nativePort(reply = () => null) {
  const posted = [];
  const scope = {};
  const port = {
    postMessage(message) {
      posted.push(message);
      const answer = reply(message);
      if (answer) queueMicrotask(() => scope.__checklistMacBridge.deliver({id: message.id, ...answer}));
    },
  };
  scope.window = {webkit: {messageHandlers: {checklist: port}}};
  return {port, posted, scope};
}

test("createHost picks the Mac bridge only inside the WKWebView shell", () => {
  assert.ok(createHost({}) instanceof WebHost);
  assert.ok(createHost({window: {}}) instanceof WebHost);
  const {scope} = nativePort();
  const mac = createHost(scope);
  assert.ok(mac instanceof MacHost);
  assert.equal(typeof scope.__checklistMacBridge.deliver, "function");
  assert.throws(() => new MacHost(undefined, {}), /bridge is unavailable/);
});

test("WebHost posts owner commands with the exact gateway fetch contract", async t => {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (path, init) => {
    calls.push({path, init});
    return Response.json({});
  });
  const signal = new AbortController().signal;
  const args = {request_id: "r", expected_revision: 3, form_revision: 1, snoozed: true};
  await new WebHost().write({method: "human_request_snooze", projectId: "p", args, commandId: command, csrf, signal});
  assert.equal(calls.length, 1);
  const [{path, init}] = calls;
  assert.equal(path, "/v1/commands/human_request_snooze");
  assert.deepEqual({...init, body: undefined, signal: undefined}, {
    mode: "cors", credentials: "same-origin", cache: "no-store", redirect: "error", method: "POST",
    headers: {"Content-Type": "application/json", "X-Checklist-CSRF": csrf}, body: undefined, signal: undefined,
  });
  assert.equal(init.signal, signal);
  assert.equal(init.body, JSON.stringify({project_id: "p", args, command_id: command}));
  assert.throws(() => new WebHost().write({method: "task_create", projectId: "p", args, commandId: command, csrf}), /Unsupported/);
  assert.throws(() => new WebHost().write({method: "message_send", projectId: "p", args, commandId: command, csrf: null}), /not ready/);
});

test("WebHost validates the session CSRF token before page memory keeps it", async () => {
  const web = new WebHost();
  assert.equal(await web.openSession(async () => JSON.stringify({data: {csrf_token: csrf}})), csrf);
  await assert.rejects(web.openSession(async () => JSON.stringify({data: {csrf_token: "short"}})), /Invalid Checklist session/);
});

test("MacHost reads, writes and opens the session through typed bridge requests", async t => {
  const {port, posted, scope} = nativePort(request => {
    if (request.kind === "bootstrap") return {status: 200};
    if (request.kind === "read") return {status: 200, contentType: "application/json", body: '{"data":1}'};
    if (request.kind === "write") return {status: 403, contentType: "application/json", body: '{"error":{"code":"CAPABILITY_FORBIDDEN"}}'};
    return null;
  });
  const mac = new MacHost(port, scope);
  t.after(() => useHost(null));
  useHost(mac);
  t.mock.method(globalThis, "fetch", () => assert.fail("the shell never uses browser fetch"));
  const session = new BrowserSession(() => assert.fail("no refusal"));
  const snapshot = await session.bootstrap(new AbortController().signal, text => text);
  assert.equal(snapshot.data, 1);
  assert.equal(session.active, true);
  assert.equal(session.csrfToken, null, "the shell keeps no CSRF token");
  assert.equal(await readPage("/v1/projects", new AbortController().signal), '{"data":1}');
  const reply = await host().write({method: "message_send", projectId: "p", args: {task_id: "t", body: "hi"}, commandId: command});
  assert.equal(reply.status, 403);
  assert.deepEqual(posted.map(item => item.kind), ["bootstrap", "read", "read", "write"]);
  assert.deepEqual(posted[3], {id: posted[3].id, kind: "write", method: "message_send", project_id: "p",
    args: {task_id: "t", body: "hi"}, command_id: command});
  assert.ok(posted.every(item => !("csrf" in item) && !("token" in item)));
  assert.equal(new Set(posted.map(item => item.id)).size, posted.length, "every request has its own ID");
});

test("MacHost turns a native failure into a network error and ignores stray deliveries", async () => {
  const {port, scope} = nativePort(() => ({error: "offline"}));
  const mac = new MacHost(port, scope);
  await assert.rejects(mac.fetch("/v1/projects"), TypeError);
  assert.equal(mac.deliver({id: "unknown", status: 200}), false);
  assert.equal(mac.deliver(null), false);
});

test("MacHost aborts a pending request when its signal aborts", async () => {
  const {port, posted, scope} = nativePort();
  const mac = new MacHost(port, scope);
  const controller = new AbortController();
  const reading = mac.fetch("/v1/projects", {signal: controller.signal});
  controller.abort(new Error("navigated"));
  await assert.rejects(reading, /navigated/);
  assert.equal(mac.deliver({id: posted[0].id, status: 200}), false, "a late reply is dropped");
});

test("MacHost streams pushed frames as SSE and stops native events on abort", async t => {
  const {port, posted, scope} = nativePort(request => request.kind === "eventsStart" ? {status: 200} : null);
  const mac = new MacHost(port, scope);
  t.after(() => useHost(null));
  useHost(mac);
  const controller = new AbortController();
  const frames = [];
  const following = readEvents("c0", controller.signal, (frame, data) => {
    frames.push([frame.type, frame.cursor, data]);
    if (frames.length === 2) queueMicrotask(() => controller.abort(new DOMException("done", "AbortError")));
    return true;
  });
  await new Promise(resolve => setImmediate(resolve));
  const start = posted[0];
  assert.deepEqual({kind: start.kind, cursor: start.cursor}, {kind: "eventsStart", cursor: "c0"});
  assert.ok(mac.deliver({id: start.id, kind: "event", frame: {type: "ready", cursor: "c1"}}));
  assert.ok(mac.deliver({id: start.id, kind: "event", frame: {type: "change", cursor: "c2", data: '{"a":1}\n{"b":2}'}}));
  await assert.rejects(following, /done/);
  assert.deepEqual(frames, [["ready", "c1", null], ["change", "c2", '{"a":1}\n{"b":2}']]);
  assert.deepEqual(posted.slice(1).map(item => [item.kind, item.stream]), [["eventsStop", start.id]]);
  assert.equal(mac.deliver({id: start.id, kind: "event", frame: {type: "ready", cursor: "c3"}}), false);
});

test("MacHost reports a native events refusal like the browser stream does", async t => {
  const {port, scope} = nativePort(request => request.kind === "eventsStart" ? {status: 401} : null);
  t.after(() => useHost(null));
  useHost(new MacHost(port, scope));
  await assert.rejects(readEvents(null, new AbortController().signal, () => true), AccessRequired);
});

test("MacHost closes the stream when native ends it", async t => {
  const {port, posted, scope} = nativePort(request => request.kind === "eventsStart" ? {status: 200} : null);
  const mac = new MacHost(port, scope);
  t.after(() => useHost(null));
  useHost(mac);
  const following = readEvents(null, new AbortController().signal, () => true);
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(mac.deliver({id: posted[0].id, kind: "eventsEnd"}));
  await following;
});

test("MacHost accepts only the bridge's exact owner-device receipt for this command", () => {
  const {port, scope} = nativePort();
  const mac = new MacHost(port, scope);
  const expected = {project_id: "p", method: "message_send", command_id: command};
  const receipt = {command_id: command, status: "succeeded", proof_kind: "owner_device", result: {project_id: "p"}};
  assert.deepEqual(mac.decodeReceipt(null, JSON.stringify(receipt), expected), receipt);
  for (const changed of [{proof_kind: "browser_authelia_session"}, {command_id: "other"}, {status: "accepted"},
    {result: {project_id: "q"}}, {token: "secret"}]) {
    assert.throws(() => mac.decodeReceipt(null, JSON.stringify({...receipt, ...changed}), expected), /Invalid Checklist owner receipt/);
  }
});

test("MacHost reports a write whose reply never arrived as unconfirmed, not canceled", async () => {
  const {port, posted, scope} = nativePort();
  const mac = new MacHost(port, scope);
  const controller = new AbortController();
  const args = {request_id: "r", expected_revision: 1, form_revision: 1, snoozed: true};
  const writing = mac.write({method: "human_request_snooze", projectId: "p", args, commandId: command, signal: controller.signal});
  controller.abort(new DOMException("Timed out", "TimeoutError"));
  const error = await writing.then(() => assert.fail("expected an unconfirmed outcome"), failure => failure);
  assert.ok(error instanceof TypeError, "a network-style failure keeps the command ID for an exact retry");
  assert.equal(error.cause.name, "TimeoutError");
  assert.equal(posted.length, 1);
  assert.equal(mac.deliver({id: posted[0].id, status: 200}), false, "the late reply is dropped; the retry recovers it");
  const before = new AbortController();
  before.abort(new DOMException("navigated", "AbortError"));
  await assert.rejects(mac.write({method: "message_send", projectId: "p", args: {}, commandId: command, signal: before.signal}),
    {name: "AbortError"});
  assert.equal(posted.length, 1, "nothing is posted after an earlier abort");
});

/** The newest built Milestone 4 package (apps/web/build.sh), or CHECKLIST_WEB_PACKAGE. */
async function webCore() {
  const root = join(resolve(fileURLToPath(new URL("../../server", import.meta.url)), process.env.CARGO_TARGET_DIR ?? "target"),
    "wasm32-unknown-unknown", "web-packages");
  const built = existsSync(root) ? readdirSync(root).filter(name => !name.startsWith(".")).map(name => join(root, name)) : [];
  const directory = process.env.CHECKLIST_WEB_PACKAGE ?? built.filter(path => existsSync(join(path, "host.js")))
    .sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
  assert.ok(directory, "run apps/web/build.sh first to produce the WebAssembly package");
  const core = await import(pathToFileURL(join(directory, "checklist_web_core.js")).href);
  core.initSync({module: readFileSync(join(directory, "checklist_web_core_bg.wasm"))});
  return core;
}

/**
 * Browser DTOs as the native `/v1/owner/web` projections return them; the Mac bridge forwards them unchanged
 * (see NativeProjectionTests in the Mac package for the route mapping).
 */
const macProjects = '{"data":{"projects":[{"id":"proj.a","name":"Checklist","selector":"p1_70726f6a2e61","tickets_readable":true,'
  + '"writable_actions":["human_request_answer","human_request_cancel","human_request_snooze","message_send"]},'
  + '{"id":"Café ☕","name":"Unicode","selector":"p1_436166c3a920e29895","tickets_readable":true,"writable_actions":[]}]}}';
const macBootstrap = `${macProjects.slice(0, -1)},"event_cursor":"boot-1_A","events_covered":true}`;
const queued = {id: "queued", project_id: "proj.a", name: "Queued", color: "#336699", category: "queued", revision: "1",
  sort_order: "0", retired: false};
const macTicket = {id: "t1", project_id: "proj.a", key: "CL-1", title: "Ship", revision: "3", status_id: "queued",
  status_name: "Queued", status_category: "queued", kind: null, readiness: "ready", priority: null, epic_id: null, triage_id: null,
  planned_assignee: null, actual_assignee: null, tags: [], archived: false, updated_at: null, order: null};
const macTickets = JSON.stringify({data: {schema_version: 1, tickets_page: {project_id: null, has_more: false, next_cursor: null,
  facets: {statuses: [queued], tags: [], epics: [], triages: []}, units: [{kind: "ticket", ticket: macTicket}],
  counts: {scoped: "1", matched: "1", categories: [{category: "queued", count: "1"}]}}}});
const macNeedsYou = JSON.stringify({data: {schema_version: 1, project_id: null, parent_id: null, has_more: false, next_cursor: null,
  rows: [{id: "ask", project_id: "proj.a", task_id: null, revision: "1", form_revision: "1", kind: "request", target_id: null,
    round_id: null, title: "Question", status: "open", blocking: true, created_at: "2026-12-01T00:00:00Z"}],
  open_count: "1", snoozed_count: "0", answered_count: "0"}});

test("browser DTOs read through MacHost pass the real WebAssembly decoders", async t => {
  const core = await webCore();
  const bodies = new Map([["/v1/workspace/bootstrap", macBootstrap], ["/v1/projects", macProjects],
    ["/v1/tickets?limit=50", macTickets], ["/v1/workspace?surface=requests&owner_inbox_status=open", macNeedsYou]]);
  const {port, posted, scope} = nativePort(request => ({status: 200, contentType: "application/json", body: bodies.get(request.path)}));
  t.after(() => useHost(null));
  useHost(new MacHost(port, scope));
  const read = path => readPage(path, new AbortController().signal);
  const allowed = JSON.stringify({allowed_projects: ["proj.a", "Café ☕"]});
  const rows = decoded => decoded.projects.map(row => [row.id, row.selector, row.tickets_readable, row.writable_actions]);
  const expected = [
    ["proj.a", projectSelector("proj.a"), true, ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"]],
    ["Café ☕", projectSelector("Café ☕"), true, []],
  ];
  const covered = JSON.parse(core.decodeBootstrap(await read("/v1/workspace/bootstrap")));
  assert.deepEqual([rows(covered), covered.events_covered, covered.event_cursor], [expected, true, "boot-1_A"]);
  assert.deepEqual(rows(JSON.parse(core.decodeProjects(await read("/v1/projects")))), expected);
  const page = JSON.parse(core.decodeAllTickets(await read("/v1/tickets?limit=50"), allowed)).tickets_page;
  assert.deepEqual([page.units[0].ticket.key, page.counts.matched, page.facets.statuses[0].name], ["CL-1", "1", "Queued"]);
  const inbox = JSON.parse(core.decodeNeedsYou(await read("/v1/workspace?surface=requests&owner_inbox_status=open"), allowed));
  assert.deepEqual([inbox.rows[0].title, inbox.open_count, inbox.answered_count], ["Question", "1", "0"]);
  assert.deepEqual(posted.map(item => item.path), [...bodies.keys()], "each read crossed the bridge once, unchanged");
  const native = JSON.stringify({data: {projects: [{id: "proj.a", name: "Checklist", archived: false}], event_cursor: "boot"}});
  assert.throws(() => core.decodeBootstrap(native), "a native, non-browser bootstrap is refused");
  assert.throws(() => core.decodeAllTickets(JSON.stringify({data: {tickets: [macTicket]}}), allowed));
});
