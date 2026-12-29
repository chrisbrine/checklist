import assert from "node:assert/strict";
import {test} from "node:test";
import {ProjectionCache} from "./cache.js";
import {Workspace} from "./live.js";
import {batchDelay} from "./live-refresh.js";
import {Lane} from "./loader.js";
import {AccessRequired, BrowserSession, CapabilityRefused, ReadRefused, TemporaryReadFailure, readPage} from "./read.js";
import {paths} from "./routes.js";

const project = "project";
const ticket = "ticket";
const bootstrapBody = {data: {projects: [{id: project, name: "Project"}]}, events_covered: true, event_cursor: "frontier"};

/** A scripted surface: `outcomes` lists results per load; "fail" is a temporary failure. */
function surface(visible, outcomes = []) {
  const loads = [];
  return {
    view: {kind: "ticket", project, id: ticket},
    loads,
    paths: visible,
    clear() {},
    async load(mode) {
      loads.push(mode);
      if (outcomes.shift() !== "fail") return true;
      if (mode === "passive") throw new TemporaryReadFailure();
      return false;
    },
  };
}

/** The Fetch API as the gateway answers it; `/v1/events` stays open until its request aborts. */
function gateway(t, answer = () => null, hooks = {}) {
  const streams = [];
  t.mock.method(globalThis, "fetch", async (path, request) => {
    if (path === "/v1/web/session") return hooks.session?.() ?? Response.json({data: {csrf_token: "A".repeat(43)}});
    if (path === "/v1/workspace/bootstrap") return hooks.bootstrap?.() ?? Response.json(bootstrapBody);
    if (path !== "/v1/events") return answer(path);
    const stream = {request, frames: null};
    streams.push(stream);
    const body = new ReadableStream({start(frames) {
      stream.frames = frames;
      request.signal.addEventListener("abort", () => frames.error(request.signal.reason));
    }});
    return new Response(body, {headers: {"Content-Type": "text/event-stream"}});
  });
  return streams;
}

function workspaceWith({main, detail}) {
  const wipes = [];
  const statuses = [];
  const app = {
    core: {
      decodeBootstrap: text => JSON.stringify({...JSON.parse(text), projects: JSON.parse(text).data.projects}),
      decodeChange: text => text,
    },
    cache: new ProjectionCache("v"),
    state: {projects: []},
    main,
    detail,
    abort() {},
    adopt(projects) { app.state.projects = projects; },
    status: (text, stale) => statuses.push([text, stale]),
    notify() {},
    markStale() {},
    wipe: message => wipes.push(message),
    run: (lane, operation) => lane.run(signal => app.session.protect(signal, () => operation(signal))),
  };
  const workspace = new Workspace(app);
  app.session = new BrowserSession(() => workspace.revoke("Checklist access is required."));
  return {app, workspace, wipes, statuses};
}

async function settle() {
  for (let round = 0; round < 20; round += 1) await new Promise(resolve => setImmediate(resolve));
}

function send(stream, cursor, change) {
  stream.frames.enqueue(new TextEncoder().encode(`event: change\nid: ${cursor}\ndata: ${JSON.stringify(change)}\n\n`));
}

/* Until CL-1026 the frontier waited for every visible read, so that no change was lost for one that failed. Now such a read is owed whole: the server answers it with its
 * newest state, and what changes later comes with the stream. So one list that cannot be read holds back neither the others nor their changes. */
test("bootstrap follows the changes as soon as something was read, and a failed read is owed whole", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const streams = gateway(t);
  const main = surface(() => [paths.allTickets({}, null)]);
  const detail = surface(() => [paths.ticket(project, ticket)], ["fail", "fail"]);
  const {workspace, statuses} = workspaceWith({main, detail});
  void workspace.bootstrap(true);
  await settle();
  assert.deepEqual([main.loads, detail.loads], [["passive"], ["passive"]]);
  assert.equal(workspace.frontier.applied, "frontier");
  assert.equal(streams.length, 1, "the list was read, so its changes are followed");
  assert.equal(streams[0].request.headers["Last-Event-ID"], "frontier");
  assert.deepEqual(statuses.at(-1)[1], true, "the detail stays marked stale");
  t.mock.timers.tick(1000);
  await settle();
  assert.equal(detail.loads.length, 2);
  t.mock.timers.tick(1999);
  await settle();
  assert.equal(detail.loads.length, 2, "the second retry waits two seconds");
  t.mock.timers.tick(1);
  await settle();
  assert.deepEqual([main.loads.length, detail.loads.length], [1, 3], "only what failed is read again");
  workspace.stop();
});

test("bootstrap waits without a stream while nothing at all can be read", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const streams = gateway(t);
  const main = surface(() => [paths.allTickets({}, null)], ["fail", "fail"]), detail = surface(() => [paths.ticket(project, ticket)]);
  const {workspace, statuses} = workspaceWith({main, detail});
  void workspace.bootstrap(true);
  for (const delay of [1000, 2000]) {
    await settle();
    assert.deepEqual([workspace.frontier.applied, streams.length, detail.loads.length, statuses.at(-1)[1]], [null, 0, 0, true]);
    t.mock.timers.tick(delay);
  }
  await settle();
  assert.deepEqual([main.loads.length, detail.loads.length, streams.length, workspace.frontier.applied], [3, 1, 1, "frontier"]);
  workspace.stop();
});

test("history changes refresh the visible ticket History and forget hidden History pages", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const streams = gateway(t);
  const visibleHistory = paths.history(project, ticket, null);
  const hiddenHistory = paths.history(project, "other", null);
  const hiddenEpics = paths.epics(project, null);
  const main = surface(() => [paths.allTickets({}, null)]);
  const detail = surface(() => [paths.ticket(project, ticket), visibleHistory]);
  const {app, workspace} = workspaceWith({main, detail});
  void workspace.bootstrap(true);
  await settle();
  for (const path of [hiddenHistory, hiddenEpics]) app.cache.put(path, '"t"', "{}", 2);
  send(streams[0], "c1", {project_id: project, projection: "history"});
  await settle();
  t.mock.timers.tick(batchDelay);
  await settle();
  assert.deepEqual([main.loads.length, detail.loads.length], [1, 2], "only the History-showing detail refreshes");
  assert.equal(workspace.frontier.applied, "c1");
  assert.equal(app.cache.get(hiddenHistory), null, "hidden History is fetched again on open");
  assert.ok(app.cache.get(hiddenEpics), "unrelated hidden views stay cached");
  send(streams[0], "c2", {project_id: project, projection: "tickets", projections: ["tickets", "history"]});
  await settle();
  t.mock.timers.tick(batchDelay);
  await settle();
  assert.deepEqual([main.loads.length, detail.loads.length], [2, 3]);
  assert.equal(workspace.frontier.applied, "c2");
  workspace.stop();
});

test("a bare 403 revokes at once and stops live updates; a scoped CAPABILITY_FORBIDDEN does not", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  let refusal;
  const streams = gateway(t, () => refusal());
  const main = surface(() => []);
  const {app, workspace, wipes} = workspaceWith({main, detail: surface(() => [])});
  void workspace.bootstrap(false);
  await settle();
  const read = () => app.run(new Lane(), signal => readPage(paths.policy(project), signal));
  refusal = () => new Response('{"error":{"code":"CAPABILITY_FORBIDDEN"}}', {status: 403, headers: {"Content-Type": "application/json"}});
  await assert.rejects(read(), CapabilityRefused);
  assert.deepEqual([wipes.length, streams[0].request.signal.aborted, workspace.frontier.applied], [0, false, "frontier"]);
  refusal = () => new Response(null, {status: 403});
  await assert.rejects(read(), AccessRequired);
  assert.deepEqual(wipes, ["Checklist access is required."]);
  assert.equal(streams[0].request.signal.aborted, true, "the open event stream is canceled");
  assert.equal(app.session.csrfToken, null);
  assert.equal(workspace.frontier.applied, null);
  t.mock.timers.tick(60000);
  await settle();
  assert.equal(streams.length, 1, "no reconnect until reauthorization");
});

/* The applied frontier goes on past a list that fails (CL-1026): held back, each new stream would bring everything since the failure again, and in the end a reset. The list is
 * owed a whole read instead, says so, and gets it by itself. */
test("a list that is refused with HTTP 413 holds back no change, keeps its message and is read again", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const streams = gateway(t);
  let refused = true, reads = 0;
  const main = {
    paths: () => [paths.allTickets({}, null)],
    clear() {},
    async load(mode) {
      reads += 1;
      if (!refused) return true;
      const error = new ReadRefused(413, "RESULT_TOO_LARGE");
      if (mode === "passive") throw error;
      return error;
    },
  };
  const {workspace, statuses} = workspaceWith({main, detail: {view: null, paths: () => [], clear() {}}});
  void workspace.bootstrap(false);
  await settle();
  assert.equal(workspace.frontier.applied, "frontier", "the server has answered, so the page follows its changes");
  assert.equal(streams.length, 1);
  assert.match(statuses.at(-1)[0], /RESULT_TOO_LARGE/, "bootstrap status preserves RESULT_TOO_LARGE");
  refused = false;
  t.mock.timers.tick(1000);
  await settle();
  assert.equal(reads, 2, "read again by itself");
  refused = true;
  send(streams[0], "c1", {project_id: project, projection: "tickets"});
  await settle();
  t.mock.timers.tick(batchDelay);
  await settle();
  assert.equal(workspace.frontier.applied, "c1");
  assert.match(statuses.at(-1)[0], /RESULT_TOO_LARGE/);
  refused = false;
  t.mock.timers.tick(1000);
  await settle();
  assert.equal(reads, 4, "the change that the refused read was for is not lost");
  workspace.stop();
});

/** CL-592: a reader with many projects reads the rest of its list from `/v1/projects?cursor=`. */
test("project lists follow continuation pages and restart once after CURSOR_RESET", async t => {
  const {readAllProjects, CursorReset} = await import("./read.js");
  const row = id => ({id, selector: `p1_${id}`, name: id, tickets_readable: true, writable_actions: []});
  const pages = {
    "/v1/projects?cursor=page%2B2": {projects: [row("b")], has_more: true, next_cursor: "page_3"},
    "/v1/projects?cursor=page_3": {projects: [row("c")], has_more: false, next_cursor: null},
  };
  const requested = [];
  let resets = 1;
  t.mock.method(globalThis, "fetch", async path => {
    requested.push(path);
    if (path === "/v1/projects?cursor=page_3" && resets-- > 0) {
      return Response.json({error: {code: "CURSOR_RESET"}}, {status: 409});
    }
    return Response.json({data: pages[path]});
  });
  const decode = text => JSON.stringify(JSON.parse(text).data);
  let firsts = 0;
  const readFirst = async () => {
    firsts += 1;
    return {projects: [row("a")], has_more: true, next_cursor: "page+2", event_cursor: "cursor"};
  };
  const signal = new AbortController().signal;
  const {first, projects} = await readAllProjects(readFirst, signal, decode);
  assert.deepEqual(projects.map(project => project.id), ["a", "b", "c"]);
  assert.equal(first.event_cursor, "cursor");
  assert.equal(firsts, 2, "the CURSOR_RESET restarted from the first page once");
  assert.equal(requested.length, 4);
  resets = 2;
  firsts = 0;
  await assert.rejects(readAllProjects(readFirst, signal, decode), CursorReset);
  assert.equal(firsts, 2, "a second reset is not retried");
  const single = {projects: [row("a")], has_more: false, next_cursor: null};
  assert.equal((await readAllProjects(async () => single, signal, decode)).projects, single.projects);
  const overlap = async () => ({projects: [row("c")], has_more: true, next_cursor: "page_3"});
  resets = 0;
  await assert.rejects(readAllProjects(overlap, signal, decode), /overlap/);
});

test("CL-697: bootstrap retries HTTP 502/503 with backoff without error or sign-out", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  let sessionFailures = 1;
  let bootstrapFailures = 1;
  const streams = gateway(t, () => null, {
    session: () => sessionFailures-- > 0 ? new Response(null, {status: 503}) : null,
    bootstrap: () => bootstrapFailures-- > 0 ? new Response(null, {status: 502}) : null,
  });
  const main = surface(() => [paths.allTickets({}, null)]);
  const {app, workspace, wipes, statuses} = workspaceWith({main, detail: surface(() => [])});
  void workspace.bootstrap(false);
  await settle();
  assert.equal(wipes.length, 0, "503 during fence must not sign out");
  assert.equal(statuses.at(-1)[1], true, "503 enters retry/stale state");
  assert.match(statuses.at(-1)[0], /temporarily unavailable.*retrying/i);
  assert.ok(!statuses.some(([text]) => /could not start this session/i.test(text)));
  t.mock.timers.tick(1000);
  await settle();
  assert.equal(wipes.length, 0, "502 on bootstrap must not sign out");
  assert.equal(statuses.at(-1)[1], true, "502 stays in retry/stale state");
  assert.equal(workspace.frontier.applied, null);
  t.mock.timers.tick(2000);
  await settle();
  assert.equal(wipes.length, 0);
  assert.equal(app.session.active, true);
  assert.equal(workspace.frontier.applied, "frontier");
  assert.equal(streams.length, 1);

  // SSE reset while upstream is fenced (503) also retries without signing out or terminal error.
  sessionFailures = 1;
  streams[0].frames.enqueue(new TextEncoder().encode("event: reset\nid: r1\ndata: {}\n\n"));
  await settle();
  assert.equal(wipes.length, 0, "SSE reset during 503 fence must not sign out");
  assert.equal(statuses.at(-1)[1], true);
  assert.ok(!statuses.some(([text]) => /could not start this session/i.test(text)));
  t.mock.timers.tick(1000);
  await settle();
  assert.equal(app.session.active, true);
  assert.equal(workspace.frontier.applied, "frontier");
  assert.equal(streams.length, 2);
  workspace.stop();
});
