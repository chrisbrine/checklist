import assert from "node:assert/strict";
import {setImmediate} from "node:timers/promises";
import {test} from "node:test";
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
