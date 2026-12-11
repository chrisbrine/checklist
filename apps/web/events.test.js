import assert from "node:assert/strict";
import {test} from "node:test";
import {readEvents} from "./events.js";
import {AccessRequired, BrowserSession, TemporaryReadFailure, chooseProject, readPage} from "./read.js";

const encoder = new TextEncoder();
const signal = new AbortController().signal;
const eventHeaders = {"Content-Type": "text/event-stream; charset=utf-8"};

test("replays split UTF-8 and CRLF frames with the applied cursor", async t => {
  const chunks = encoder.encode(": heartbeat\r\n\r\nevent: change\r\nid: cursor-2\r\ndata: é\r\n\r\n" +
    "event: ready\nid: cursor-3\n\nevent: checkpoint\nid: cursor-4\n\n");
  const body = new ReadableStream({start(controller) {
    for (const byte of chunks) controller.enqueue(Uint8Array.of(byte));
    controller.close();
  }});
  t.mock.method(globalThis, "fetch", async (path, request) => {
    assert.equal(path, "/v1/events");
    assert.equal(request.headers["Last-Event-ID"], "cursor-1");
    assert.equal(request.credentials, "same-origin");
    assert.equal(request.redirect, "error");
    return new Response(body, {headers: eventHeaders});
  });
  const events = [];
  await readEvents("cursor-1", signal, frame => events.push(frame));
  assert.deepEqual(events, [
    {type: "change", cursor: "cursor-2"},
    {type: "ready", cursor: "cursor-3"},
    {type: "checkpoint", cursor: "cursor-4"},
  ]);
});

test("reset cancels the old response before subsequent frames", async t => {
  let canceled = false;
  const body = new ReadableStream({
    start(controller) {
      controller.enqueue(encoder.encode("event: reset\n\nevent: ready\nid: stale\n\n"));
    },
    cancel() { canceled = true; },
  });
  t.mock.method(globalThis, "fetch", async () => new Response(body, {headers: eventHeaders}));
  const events = [];
  await readEvents("old", signal, frame => { events.push(frame); return false; });
  assert.deepEqual(events, [{type: "reset"}]);
  assert.equal(canceled, true);
});

test("distinguishes authorization refusal and expired replay windows", async t => {
  const fetch = t.mock.method(globalThis, "fetch", async () => new Response(null, {status: 403}));
  await assert.rejects(readEvents(null, signal, assert.fail), AccessRequired);
  fetch.mock.mockImplementation(async () => new Response(null, {status: 409}));
  const events = [];
  await readEvents("old", signal, frame => events.push(frame));
  assert.deepEqual(events, [{type: "reset"}]);
});

test("a canceled request cannot deliver its delayed reset", async t => {
  const request = new AbortController();
  const {promise: canceled, resolve: notifyCancel} = Promise.withResolvers();
  const {promise: finish, resolve: finishCancel} = Promise.withResolvers();
  const body = new ReadableStream({cancel() { notifyCancel(); return finish; }});
  t.mock.method(globalThis, "fetch", async () => new Response(body, {status: 409}));
  const reading = readEvents("old", request.signal, assert.fail);
  await canceled;
  request.abort();
  finishCancel();
  await assert.rejects(reading, {name: "AbortError"});
});

test("refuses oversized, malformed, and unsafe cursor frames", async t => {
  const fetch = t.mock.method(globalThis, "fetch", async () =>
    new Response(`event: ready\nid: cursor\ndata: ${"a".repeat(8 * 1024)}\n\n`, {headers: eventHeaders}));
  await assert.rejects(readEvents(null, signal, assert.fail), /byte limit/);
  fetch.mock.mockImplementation(async () => new Response(new Uint8Array([0xc3, 0x0a, 0x0a]), {headers: eventHeaders}));
  await assert.rejects(readEvents(null, signal, assert.fail), TypeError);
  fetch.mock.mockImplementation(async () => new Response("event: ready\nid: a b\n\n", {headers: eventHeaders}));
  await assert.rejects(readEvents(null, signal, assert.fail), /Invalid event cursor/);
});

const csrfToken = "A".repeat(43);
const snapshot = {
  data: {projects: [{id: "one", selector: "p1_6f6e65", name: "Project", tickets_readable: true}]},
  events_covered: true,
  event_cursor: "frontier",
};
const decodeBootstrap = text => {
  const wire = JSON.parse(text);
  return JSON.stringify({
    projects: wire.data.projects,
    events_covered: wire.events_covered,
    event_cursor: wire.event_cursor,
  });
};

function requirePrivateFetch(request) {
  assert.equal(request.mode, "cors");
  assert.equal(request.credentials, "same-origin");
  assert.equal(request.cache, "no-store");
  assert.equal(request.redirect, "error");
}

test("establishes session before bootstrap and resumes SSE from the covered frontier", async t => {
  const paths = [];
  t.mock.method(globalThis, "fetch", async (path, request) => {
    paths.push(path);
    requirePrivateFetch(request);
    if (path === "/v1/web/session") return Response.json({data: {csrf_token: csrfToken}});
    if (path === "/v1/workspace/bootstrap") return Response.json(snapshot);
    assert.equal(request.headers["Last-Event-ID"], "frontier");
    return new Response(": heartbeat\n\n", {headers: eventHeaders});
  });
  const session = new BrowserSession(assert.fail);
  const page = await session.bootstrap(signal, decodeBootstrap);
  assert.deepEqual(page.projects, snapshot.data.projects);
  assert.equal(session.csrfToken, csrfToken);
  await readEvents(page.event_cursor, signal, assert.fail);
  assert.deepEqual(paths, ["/v1/web/session", "/v1/workspace/bootstrap", "/v1/events"]);
});

test("a 401 read or 403 stream clears CSRF, drops page state, and permits a fresh bootstrap", async t => {
  let refusal;
  const fetch = t.mock.method(globalThis, "fetch", async (path, request) => {
    requirePrivateFetch(request);
    if (path === "/v1/web/session") return Response.json({data: {csrf_token: csrfToken}});
    if (path === "/v1/workspace/bootstrap") return Response.json(snapshot);
    return new Response(null, {status: refusal});
  });
  let visible = null;
  const session = new BrowserSession(() => { visible = null; });
  for (const [status, operation] of [
    [401, () => readPage("/v1/projects", signal)],
    [403, () => readEvents("frontier", signal, assert.fail)],
  ]) {
    visible = await session.bootstrap(signal, decodeBootstrap);
    assert.equal(visible.event_cursor, "frontier");
    refusal = status;
    await assert.rejects(session.protect(signal, operation), AccessRequired);
    assert.equal(session.csrfToken, null);
    assert.equal(visible, null);
  }
  assert.equal(fetch.mock.calls.length, 6);
});

test("429 and upstream 5xx request retries without clearing the session", async t => {
  const fetch = t.mock.method(globalThis, "fetch", async () => new Response(null, {status: 429}));
  await assert.rejects(readPage("/v1/projects", signal), TemporaryReadFailure);
  fetch.mock.mockImplementation(async () => new Response(null, {status: 503}));
  await assert.rejects(readEvents(null, signal, assert.fail), TemporaryReadFailure);
});

test("authorization refusal clears state even while the response body is still canceling", async t => {
  const {promise, resolve} = Promise.withResolvers();
  const body = new ReadableStream({cancel() { return promise; }});
  t.mock.method(globalThis, "fetch", async () => new Response(body, {status: 401}));
  try {
    await assert.rejects(readEvents(null, signal, assert.fail), AccessRequired);
  } finally {
    resolve();
  }
});

test("supports partial grants without tickets_read or events_read", async t => {
  const partial = {
    data: {
      projects: [
        {id: "projects-only", selector: "p1_70726f6a656374732d6f6e6c79", name: "Projects Only", tickets_readable: false},
        {id: "readable.dotted", selector: "p1_7265616461626c652e646f74746564", name: "Readable Tickets", tickets_readable: true},
      ],
    },
    events_covered: false,
    event_cursor: null,
  };
  const paths = [];
  t.mock.method(globalThis, "fetch", async (path, request) => {
    paths.push(path);
    requirePrivateFetch(request);
    if (path === "/v1/web/session") return Response.json({data: {csrf_token: csrfToken}});
    if (path === "/v1/workspace/bootstrap") return Response.json(partial);
    assert.fail(`unexpected path ${path}`);
  });
  const session = new BrowserSession(assert.fail);
  const page = await session.bootstrap(signal, decodeBootstrap);
  assert.equal(page.events_covered, false);
  assert.equal(page.event_cursor, null);
  assert.equal(chooseProject(page.projects)?.id, "readable.dotted");
  assert.equal(chooseProject(page.projects)?.selector, "p1_7265616461626c652e646f74746564");
  assert.equal(chooseProject(page.projects, "projects-only")?.id, "projects-only");
  assert.equal(chooseProject([partial.data.projects[0]])?.id, "projects-only");
  assert.deepEqual(paths, ["/v1/web/session", "/v1/workspace/bootstrap"]);
});
