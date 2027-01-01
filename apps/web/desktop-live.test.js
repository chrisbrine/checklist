import assert from "node:assert/strict";
import {test} from "node:test";
import {setImmediate} from "node:timers/promises";
import {installDesktopAdapter} from "./desktop-adapter.js";
import {host, useHost} from "./host.js";
import {LiveConnection} from "./live-refresh.js";

async function desktopStream(t) {
  const view = "11111111-2222-4333-8444-555555555555";
  const previous = host(), calls = [], received = [], status = [];
  const scope = {ipc: {postMessage(raw) {
    const request = JSON.parse(raw);
    calls.push(request);
    const reply = {view, version: "1", number: request.number};
    if (request.operation === "open") Object.assign(reply, {chrome: "app", actions: ["*"], start: {}});
    queueMicrotask(() => scope.checklistDesktop.reply(reply));
  }}};
  const {desktop, close} = await installDesktopAdapter({view, scope, throwOnError: true, configure() {}});
  const connection = new LiveConnection({
    app: {session: {protect: (_, work) => work()}, owner: {connected: value => status.push(value)}},
    frontier: {applied: "view_4"},
    receive(frame) { received.push(frame); return true; },
  });
  t.after(() => { connection.stop(); close(); useHost(previous); });
  t.mock.timers.enable({apis: ["setTimeout"]});
  const tick = async ms => { t.mock.timers.tick(ms); await setImmediate(); };
  connection.resume();
  await tick(0);
  const emit = async type => { desktop.event({view, type, sequence: 4}); await tick(0); };
  const subscriptions = () => calls.filter(call => call.operation === "subscribe").map(call => call.after);
  return {connection, subscriptions, received, status, tick, emit};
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
  assert.deepEqual(status, [true, true]);
  await tick(60000); // No frame at all. The adapter closes the stalled subscription.
  assert.equal(status.at(-1), false);
  assert.equal(connection.isOpen, false);
  await tick(1000);
  assert.deepEqual(subscriptions(), ["view_4", "view_4"]);
  await emit("ready");
  assert.deepEqual(status, [true, true, false, true]);
  assert.deepEqual(received.at(-1), received[0]);
});

test("a scope reset alone never reports a healthy desktop stream", async t => {
  const {emit, received, status, connection} = await desktopStream(t);
  await emit("reset");
  assert.deepEqual(received, [{type: "reset"}]);
  assert.equal(status.includes(true), false);
  assert.equal(connection.isOpen, false);
});
