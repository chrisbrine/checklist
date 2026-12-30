import assert from "node:assert/strict";
import {setImmediate} from "node:timers/promises";
import {test} from "node:test";
import {ProjectionCache} from "./cache.js";
import {host, useHost} from "./host.js";
import {TemporaryReadFailure} from "./read.js";
import {LiveFrontier, Workspace, affects} from "./live.js";
import {LiveConnection, batchDelay} from "./live-refresh.js";
import {describe, paths, projectSelector} from "./routes.js";

function change(frontier, project, id) {
  const data = JSON.stringify({project_id: project, projection: "tickets", tickets: [{id}]});
  frontier.receive({type: "change", cursor: id}, data, JSON.parse);
}

test("50 ticket hints per batch, then only affected projects even across failed reads", () => {
  const frontier = new LiveFrontier();
  for (let i = 0; i < 50; i++) change(frontier, "a", String(i));
  const reading = frontier.take();
  assert.equal(reading.tickets.get(projectSelector("a")).size, 50);
  change(frontier, "b", "next");
  frontier.restore(reading);
  for (let i = 0; i < 500; i++) change(frontier, "a", String(i));
  const pending = frontier.take();
  assert.equal(pending.cursor, "499");
  assert.equal(pending.tickets.size, 0);
  assert.equal(pending.ticketScopeComplete.size, 0);
  for (const project of ["a", "b", "c"]) {
    const path = paths.ticket(project, "other");
    assert.equal(affects(pending, describe(path), path), project !== "c");
  }
});

test("invalid scope leaves just one resync marker and the latest cursor", () => {
  const frontier = new LiveFrontier();
  change(frontier, "p", "first");
  frontier.receive({type: "change", cursor: "bad"}, "{", JSON.parse);
  for (let i = 0; i < 100; i++) change(frontier, "p", String(i));
  const batch = frontier.take();
  assert.ok(batch.all);
  assert.equal(batch.cursor, "99");
  for (const map of [batch.changes, batch.facets, batch.tickets, batch.ticketScopeComplete]) assert.equal(map.size, 0);
  frontier.reset("new");
  frontier.restore(batch);
  frontier.complete(batch);
  assert.deepEqual([frontier.applied, frontier.pending], ["new", null]);
});

test("a fixed window and one pending batch serialize refreshes behind a slow visible read", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const loads = [];
  const workspace = new Workspace({
    cache: {invalidate() {}}, state: {projects: [{id: "p"}]}, core: {decodeChange: text => text},
    main: {paths: () => [paths.allTickets({}, null)], load: () => new Promise(resolve => loads.push(resolve))},
    detail: {paths: () => []}, markStale() {},
  });
  const send = cursor => workspace.receive({type: "change", cursor}, '{"project_id":"p","projection":"tickets"}');
  send("first");
  t.mock.timers.tick(batchDelay - 1);
  send("second");
  assert.equal(loads.length, 0);
  t.mock.timers.tick(1);
  for (let i = 0; i < 500; i++) send(String(i));
  t.mock.timers.tick(5000);
  assert.equal(loads.length, 1);
  assert.equal(workspace.frontier.applied, null);
  loads[0](true);
  await setImmediate();
  assert.equal(workspace.frontier.applied, "second");
  t.mock.timers.tick(batchDelay);
  assert.equal(loads.length, 2);
  loads[1](true);
  await setImmediate();
  assert.equal(workspace.frontier.applied, "499");
  assert.equal(workspace.frontier.pending, null);
  workspace.stop();
});

test("429 and short ready/EOF streams back off to ten seconds, and stopping cancels retries", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const cursors = [];
  t.mock.method(globalThis, "fetch", async (_, request) => {
    cursors.push(request.headers["Last-Event-ID"]);
    if (cursors.length === 1) return new Response(null, {status: 429});
    return new Response("event: ready\nid: unseen\ndata: {}\n\n", {headers: {"Content-Type": "text/event-stream"}});
  });
  const connection = new LiveConnection({
    app: {session: {protect: (_, run) => run()}, status() {}}, frontier: {applied: "safe"}, receive: () => true,
  });
  connection.resume();
  connection.resume();
  for (const ms of [1000, 2000, 4000, 8000, 10000, 10000]) {
    await setImmediate();
    const before = cursors.length;
    t.mock.timers.tick(ms - 1);
    assert.equal(cursors.length, before);
    t.mock.timers.tick(1);
    await setImmediate();
    assert.equal(cursors.length, before + 1);
  }
  connection.stop();
  t.mock.timers.tick(60000);
  await setImmediate();
  assert.deepEqual(cursors, Array(7).fill("safe"));
});

function flagWorkspace(t) {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const app = {
    cache: new ProjectionCache("live"), state: {surface: "project", projects: [{id: "p"}], hasIntegrations: false},
    main: {paths: () => [paths.epics("p", null)]}, detail: {paths: () => []}, core: {decodeChange: text => text},
    run: (lane, operation) => lane.run(operation), markStale() {}, status() {},
  };
  const workspace = new Workspace(app);
  t.after(() => workspace.stop());
  workspace.frontier.reset("before");
  workspace.receive({type: "change", cursor: "link-added"}, '{"project_id":"p","projection":"integration"}');
  t.mock.timers.tick(batchDelay);
  return workspace;
}

/* The cursor goes on, because the indicator is owed a read of its own that brings the newest state (CL-1026). */
test("a failed link indicator read is tried again until it is valid, and holds back no other change", async t => {
  const attempts = [];
  t.mock.method(globalThis, "fetch", async (path, request) => {
    attempts.push([path, request.headers["If-None-Match"]]);
    if (attempts.length === 1) throw new TypeError("Failed to fetch");
    if (attempts.length === 2) return Response.json({schema_version: 1}, {headers: {ETag: '"malformed"'}});
    return Response.json({schema_version: 1, links: [{id: "link", project_id: "p"}]});
  });
  const {frontier, app} = flagWorkspace(t);
  for (const [i, delay] of [1000, 2000].entries()) {
    await setImmediate();
    assert.deepEqual([frontier.applied, frontier.pending], ["link-added", null]);
    assert.equal(app.state.hasIntegrations, false);
    t.mock.timers.tick(delay - 1);
    assert.equal(attempts.length, i + 1);
    t.mock.timers.tick(1);
  }
  await setImmediate();
  assert.deepEqual(attempts, Array(3).fill([paths.integrations(null, 1), undefined]));
  assert.equal(app.state.hasIntegrations, true);
  assert.equal(frontier.applied, "link-added");
  assert.equal(frontier.pending, null);
});

test("a missing optional integrations route settles the flag without retrying", async t => {
  const fetch = t.mock.method(globalThis, "fetch", async () => new Response(null, {status: 404}));
  const {frontier, app} = flagWorkspace(t);
  await setImmediate();
  assert.equal(app.state.integrationsSupported, false);
  assert.equal(frontier.applied, "link-added");
  t.mock.timers.tick(10000);
  assert.equal(fetch.mock.callCount(), 1);
});

test("startup parks without polling when hidden or offline, resumes once and cancels", async t => {
  const doc = Object.assign(new EventTarget(), {hidden: true});
  const win = Object.assign(new EventTarget(), {navigator: {onLine: false}});
  const original = {document: globalThis.document, window: globalThis.window};
  Object.assign(globalThis, {document: doc, window: win});
  t.after(() => Object.assign(globalThis, original));
  let calls = 0;
  const workspace = new Workspace({
    cache: {clear() {}}, abort() {}, status() {}, main: {}, detail: {clear() {}}, core: {},
    session: {bootstrap() { calls++; throw Error("stop"); }},
  });
  const first = workspace.bootstrap(false);
  await setImmediate();
  assert.equal(calls, 0);
  doc.hidden = false;
  doc.dispatchEvent(new Event("visibilitychange"));
  await setImmediate();
  assert.equal(calls, 0);
  win.navigator.onLine = true;
  win.dispatchEvent(new Event("online"));
  await first;
  assert.equal(calls, 1);
  doc.hidden = true;
  const pending = workspace.bootstrap(false);
  workspace.stop();
  await pending;
  assert.equal(calls, 1);
});

for (const failure of ["none", "bootstrap", "list"]) {
  test(`desktop paints before window attachment, hidden retry parks (${failure})`, async t => {
    t.mock.timers.enable({apis: ["setTimeout"]});
    const doc = Object.assign(new EventTarget(), {hidden: true});
    const old = {document: globalThis.document, window: globalThis.window};
    const prior = host();
    useHost({kind: "desktop"});
    Object.assign(globalThis, {document: doc, window: new EventTarget()});
    const calls = [];
    function read(kind) {
      calls.push(kind);
      if (kind === failure && calls.indexOf(kind) === calls.length - 1) throw new TemporaryReadFailure();
    }
    const workspace = new Workspace({
      cache: {clear() {}, invalidate() {}}, abort() {}, status() {}, adopt() {}, detail: {clear() {}, paths: () => [], load: () => true}, core: {}, state: {}, run: () => true,
      main: {paths: () => [], async load() { read("list"); return true; }},
      session: {bootstrap() { read("bootstrap"); return {projects: [], events_covered: false}; }},
    });
    t.after(() => { workspace.stop(); useHost(prior); Object.assign(globalThis, old); });
    const pending = workspace.bootstrap(false);
    await setImmediate();
    t.mock.timers.tick(30000);
    await setImmediate();
    assert.deepEqual(calls, failure === "bootstrap" ? ["bootstrap"] : ["bootstrap", "list"]);
    doc.hidden = false;
    doc.dispatchEvent(new Event("visibilitychange"));
    workspace.app.session.active = true;
    workspace.recheck(); // As main.js does when the page is shown.
    await pending;
    await setImmediate();
    const expected = ["bootstrap", "list"];
    if (failure !== "none") expected.splice(expected.indexOf(failure), 0, failure);
    assert.deepEqual(calls, expected);
  });
}

test("only an opted-in desktop keeps its event stream when the window is covered", async t => {
  const doc = Object.assign(new EventTarget(), {hidden: false});
  const previous = {document: globalThis.document, window: globalThis.window};
  const prior = host();
  Object.assign(globalThis, {document: doc, window: new EventTarget()});
  t.after(() => { useHost(prior); Object.assign(globalThis, previous); });

  for (const [kind, backgroundEvents, keep] of [["web", true, false], ["desktop", false, false], ["desktop", true, true]]) {
    const signals = [];
    const capabilities = Object.freeze({capabilities: backgroundEvents ? ["background_events"] : []});
    useHost({kind, capabilities, fetch: (_, {signal}) => new Promise((_, reject) => {
      signals.push(signal);
      signal.addEventListener("abort", () => reject(signal.reason), {once: true});
    })});
    doc.hidden = true;
    const connection = new LiveConnection({
      app: {session: {protect: (_, run) => run()}}, frontier: {applied: "safe"},
    });
    try {
      connection.resume();
      assert.equal(signals.length, Number(keep));
      doc.hidden = false;
      doc.dispatchEvent(new Event("visibilitychange"));
      connection.resume();
      assert.equal(signals.length, 1);
      doc.hidden = true;
      doc.dispatchEvent(new Event("visibilitychange"));
      assert.equal(signals[0].aborted, !keep);
      assert.equal(connection.suspended, !keep);
      window.dispatchEvent(new Event("offline"));
      assert.equal(signals[0].aborted, true);
    } finally {
      connection.stop();
      await setImmediate();
    }
  }
});
