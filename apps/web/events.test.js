import assert from "node:assert/strict";
import {test} from "node:test";
import {readEvents} from "./events.js";
import {AccessRequired} from "./read.js";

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
    new Response(`event: ready\nid: cursor\ndata: ${"a".repeat(96 * 1024)}\n\n`, {headers: eventHeaders}));
  await assert.rejects(readEvents(null, signal, assert.fail), /byte limit/);
  fetch.mock.mockImplementation(async () => new Response(new Uint8Array([0xc3, 0x0a, 0x0a]), {headers: eventHeaders}));
  await assert.rejects(readEvents(null, signal, assert.fail), TypeError);
  fetch.mock.mockImplementation(async () => new Response("event: ready\nid: a b\n\n", {headers: eventHeaders}));
  await assert.rejects(readEvents(null, signal, assert.fail), /Invalid event cursor/);
});
