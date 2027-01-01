import assert from "node:assert/strict";
import {test} from "node:test";
import {setImmediate} from "node:timers/promises";
import {installDesktopAdapter} from "./desktop-adapter.js";
import {host, useHost} from "./host.js";
import {LiveConnection} from "./live-refresh.js";
import {model} from "./testing/live-model.js";

async function adapter(t, holdFirst = false) {
  const view = "11111111-2222-4333-8444-555555555555";
  const previous = host(), calls = [];
  let late;
  const scope = {ipc: {postMessage(raw) {
    const request = JSON.parse(raw);
    calls.push(request);
    const reply = {view, version: "1", number: request.number};
    if (request.operation === "open") Object.assign(reply, {chrome: "app", actions: ["*"], start: {}});
    if (holdFirst && !late && request.operation === "subscribe") { late = reply; return; }
    queueMicrotask(() => scope.checklistDesktop.reply(reply));
  }}};
  const {desktop, close} = await installDesktopAdapter({view, scope, throwOnError: true, configure() {}});
  t.after(() => { close(); useHost(previous); });
  const subscriptions = () => calls.filter(call => call.operation === "subscribe").map(call => call.after);
  return {view, desktop, subscriptions, calls, release: () => desktop.reply(late)};
}

async function desktopStream(t, holdFirst = false) {
  const bridge = await adapter(t, holdFirst);
  const {desktop, view} = bridge, received = [], status = [];
  const connection = new LiveConnection({
    app: {session: {protect: (_, work) => work()}, owner: {connected: value => status.push(value)}},
    frontier: {applied: "view_4"},
    receive(frame) { received.push(frame); return true; },
  });
  t.after(() => connection.stop());
  t.mock.timers.enable({apis: ["setTimeout"]});
  const tick = async ms => { t.mock.timers.tick(ms); await setImmediate(); };
  connection.resume();
  await tick(0);
  const emit = async type => { desktop.event({view, type, sequence: 4}); await tick(0); };
  return {...bridge, connection, received, status, tick, emit};
}

test("quiet desktop startup and replay connect before any change and keep the applied view cursor", async t => {
  const {connection, subscriptions, received, status, tick, emit} = await desktopStream(t);
  assert.equal(status.length, 0, "a subscription acknowledgement is not a live server");
  await emit("ready");
  assert.equal(status.at(-1), true);
  for (let i = 0; i < 40; i++) {
    await tick(15000);
    await emit("heartbeat");
  }
  assert.equal(connection.isOpen, true);
  assert.deepEqual(subscriptions(), ["view_4"]);
  assert.deepEqual(received, [{type: "ready", cursor: "view_4"}]);
  assert.deepEqual(status, [true]);
  await tick(47000); // Let the native 45 s watchdog and 2 s retry finish first.
  assert.deepEqual(subscriptions(), ["view_4"]);
  await emit("ready");
  assert.deepEqual(status, [true]);
  await tick(60000); // No frame at all. The adapter closes the stalled subscription.
  assert.equal(status.at(-1), false);
  assert.equal(connection.isOpen, false);
  await tick(1000);
  assert.deepEqual(subscriptions(), ["view_4", "view_4"]);
  await emit("ready");
  assert.deepEqual(status, [true, false, true]);
  assert.deepEqual(received.at(-1), received[0]);
});

test("a scope reset alone never reports a healthy desktop stream", async t => {
  const {emit, received, status, connection} = await desktopStream(t);
  await emit("reset");
  assert.deepEqual(received, [{type: "reset"}]);
  assert.equal(status.includes(true), false);
  assert.equal(connection.isOpen, false);
});

test("a lost subscribe reply expires once, and a late reply cannot affect the replacement", async t => {
  const {calls, emit, subscriptions, release, tick, status, received} = await desktopStream(t, true);
  await emit("ready"); // A queued frame on the abandoned reader cannot mark the replacement connected.
  await tick(55000);
  await tick(1000);
  assert.deepEqual(calls.map(c => c.operation), ["open", "subscribe", "unsubscribe", "subscribe"]);
  assert.deepEqual(subscriptions(), ["view_4", "view_4"]);
  assert.equal(release(), false);
  assert.equal(status.includes(true), false);
  assert.deepEqual(received, []);
  await emit("ready");
  await tick(30000);
  assert.deepEqual(received, [{type: "ready", cursor: "view_4"}]);
  assert.equal(status.at(-1), true);
  assert.equal(subscriptions().length, 2);
});

test("stopping with a subscribe in flight retires the correlation and cancels retry", async t => {
  const {connection, calls, release, tick} = await desktopStream(t, true);
  connection.stop();
  await tick(130000);
  assert.equal(release(), false);
  assert.deepEqual(calls.map(c => c.operation), ["open", "subscribe", "unsubscribe"]);
});

// Exercise actual Workspace reads and retries with the desktop event channel.
async function workspaceStream(t, holdFirst = false) {
  const prior = {window: globalThis.window, document: globalThis.document};
  Object.assign(globalThis, {window: new EventTarget(), document: Object.assign(new EventTarget(), {hidden: false})});
  t.after(() => Object.assign(globalThis, prior));
  const page = model(t), {server, app, later, shown} = page;
  const {desktop, view, subscriptions, release} = await adapter(t, holdFirst);
  const decode = app.core.decodeBootstrap;
  app.core.decodeBootstrap = text => JSON.stringify({...JSON.parse(decode(text)), event_cursor: "view_0"});
  const events = host().fetch;
  useHost({...host(), fetch: (path, init) => path === "/v1/events" ? events(path, init) : fetch(path, init)});
  const status = [];
  app.owner = {onBatch() {}, connected(current) { status.push({current, detail: shown().detail}); }};
  const emit = async type => {
    desktop.event({view, type, sequence: server.versions.detail - 1, project: "project", classes: ["received"]});
    await later(200);
  };
  await page.start();
  await emit("ready");
  if (!holdFirst) assert.deepEqual(status.at(-1), {current: true, detail: 1});
  return {...page, status, emit, subscriptions, release};
}

test("a change queued behind a lost subscription acknowledgement is reconciled on quiet reopen", async t => {
  const {server, workspace, later, shown, status, subscriptions, emit, release} = await workspaceStream(t, true);
  server.change("detail");
  await emit("change");
  await later(57000);
  assert.deepEqual(subscriptions(), ["view_0", "view_0"]);
  assert.equal(release(), false);
  assert.equal(workspace.frontier.applied, "view_0");
  await emit("ready");
  assert.equal(shown().detail, 2);
  assert.equal(workspace.frontier.applied, "view_1");
  assert.deepEqual(status.filter(s => s.current).map(s => s.detail), [2]);
});

test("routine changes do not flash Reconnecting or hide a later refusal", async t => {
  const {server, app, later, shown, status, subscriptions, emit} = await workspaceStream(t);
  server.change("detail");
  await emit("change");
  assert.equal(shown().detail, 2);
  assert.deepEqual(status.map(s => s.current), [true]);
  server.refusesAccess = true;
  server.change("detail");
  await emit("change");
  await later(60000);
  assert.ok(app.wiped);
  assert.deepEqual(status.map(s => s.current), [true, false]);
  assert.equal(subscriptions().length, 1);
});

test("ready-only reopen waits for the failed detail and reports success without a further event", async t => {
  const {server, app, later, shown, said, status, subscriptions, emit} = await workspaceStream(t);
  server.faults.detail = "broken";
  server.change("detail");
  await emit("change");
  assert.equal(status.at(-1).current, false, "a 503 makes the view stale before any stream interruption");
  await later(57000);
  assert.equal(status.at(-1).current, false);
  assert.equal(subscriptions().at(-1), "view_1");
  status.length = 0;
  await emit("ready");
  assert.ok(said().detail);
  assert.equal(shown().detail, 1);
  assert.equal(app.isStale, true);
  assert.equal(status.some(s => s.current), false, "ready cannot cover a failed read");
  server.faults = {};
  await later(12000);
  assert.deepEqual([shown().detail, said().detail, app.isStale], [2, null, false]);
  assert.deepEqual(status.at(-1), {current: true, detail: 2});
  assert.equal(subscriptions().length, 2);
});

for (const pause of ["offline", "hidden"]) {
  test(`${pause} clears Connected and a quiet return waits for delayed revalidation`, async t => {
    const {workspace, server, later, status, emit, subscriptions} = await workspaceStream(t);
    function visible(value) {
      document.hidden = !value;
      document.dispatchEvent(new Event("visibilitychange"));
      if (value) workspace.recheck();
    }
    if (pause === "offline") window.dispatchEvent(new Event("offline"));
    else visible(false);
    server.change("detail");
    await later(130000);
    assert.equal(status.at(-1).current, false);
    assert.equal(subscriptions().length, 1);
    server.delays.detail = 1800;
    if (pause === "offline") window.dispatchEvent(new Event("online"));
    else visible(true);
    await emit("ready");
    assert.equal(status.at(-1).current, false);
    await later(2100);
    assert.deepEqual(status.filter(s => s.current).map(s => s.detail), [1, 2]);
    assert.equal(subscriptions().length, 2);
  });
}
