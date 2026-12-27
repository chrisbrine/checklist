import assert from "node:assert/strict";
import {test} from "node:test";
import {ProjectionCache} from "./cache.js";
import {Lane, Reader, Unavailable} from "./loader.js";
import {
  AccessRequired,
  BrowserSession,
  CapabilityRefused,
  ReadRefused,
  TemporaryReadFailure,
  readPage,
  writeText,
} from "./read.js";
import {paths} from "./routes.js";

const project = "project.alpha";
const csrfToken = "A".repeat(43);
const forbidden = '{"error":{"code":"CAPABILITY_FORBIDDEN"}}';
const jsonHeaders = {"Content-Type": "application/json"};
const encoder = new TextEncoder();

const bootstrapPayload = {
  data: {projects: [{id: project, selector: "p1_70726f6a6563742e616c706861", name: "Alpha", tickets_readable: true}]},
  events_covered: true,
  event_cursor: "frontier-1",
};

const decodeBootstrap = text => {
  const wire = JSON.parse(text);
  return JSON.stringify({projects: wire.data.projects, events_covered: wire.events_covered, event_cursor: wire.event_cursor});
};

/** Stream a partial body chunk and then stall until `signal` aborts, mimicking a real fetch aborted mid-body. */
function streamingBody(prefix, signal, mode = "error") {
  let started;
  const ready = new Promise(resolve => { started = resolve; });
  let canceled = false;
  const body = new ReadableStream({
    start(controller) {
      controller.enqueue(encoder.encode(prefix));
      started();
      if (mode === "error") {
        signal?.addEventListener("abort", () => {
          try { controller.error(signal.reason); } catch { /* stream already closed */ }
        }, {once: true});
      } else if (mode === "truncate") {
        signal?.addEventListener("abort", () => {
          try { controller.close(); } catch { /* stream already closed */ }
        }, {once: true});
      }
    },
    cancel() { canceled = true; },
  });
  return {body, ready, wasCanceled: () => canceled};
}

/** Establish an active BrowserSession with protected cache/reader state and a refusal spy. */
async function activeSession(t, answer) {
  const cache = new ProjectionCache("v1");
  const reader = new Reader(cache, {decodeEpics: text => text, decodeAgentsRoster: text => text});
  cache.put(paths.epics(project, null), '"e1"', '{"rows":[]}', 11);
  let signOuts = 0;
  const session = new BrowserSession(() => {
    signOuts += 1;
    cache.clear();
    reader.clear();
  });
  t.mock.method(globalThis, "fetch", async (path, request) => {
    if (path === "/v1/web/session") return Response.json({data: {csrf_token: csrfToken}});
    if (path === "/v1/workspace/bootstrap") return Response.json(bootstrapPayload);
    return answer(path, request);
  });
  await session.bootstrap(new AbortController().signal, decodeBootstrap);
  return {session, cache, reader, signOuts: () => signOuts};
}

/** Script two concurrent per-project 403 refusals: `firstPath` waits for `release()`, others stream until aborted. */
function concurrentRefusalFetch(firstPath) {
  let release;
  const pending = new Promise(resolve => { release = resolve; });
  let secondStream = null;
  const answer = async (path, request) => {
    if (path === firstPath) {
      await pending;
      return new Response(forbidden, {status: 403, headers: jsonHeaders});
    }
    secondStream = streamingBody('{"error":', request.signal, "error");
    return new Response(secondStream.body, {status: 403, headers: jsonHeaders});
  };
  const releaseAfterSecondStarts = async () => {
    while (!secondStream) await new Promise(resolve => setImmediate(resolve));
    await secondStream.ready;
    release();
  };
  return {answer, releaseAfterSecondStarts};
}

test("CL-929: concurrent per-project 403 refusals with mid-flight cancellation never sign out the browser session", async t => {
  const firstPath = paths.epics(project, null);
  const secondPath = paths.received(project, "session-1", null);
  const {answer, releaseAfterSecondStarts} = concurrentRefusalFetch(firstPath);
  const {session, cache, reader, signOuts} = await activeSession(t, answer);

  const lane1 = new Lane();
  const lane2 = new Lane();
  const run = (lane, path) => lane.run(signal => session.protect(signal, () => reader.json(path, "decodeEpics", {}, signal)));

  // Start both per-project reads concurrently; the first refusal cancels the second while its 403 body is mid-flight.
  const secondRead = run(lane2, secondPath);
  const firstRead = run(lane1, firstPath).catch(error => {
    if (error instanceof Unavailable) lane2.abort();
    throw error;
  });

  await releaseAfterSecondStarts();

  await assert.rejects(firstRead, error => error instanceof Unavailable && error.capability === "epics_read");
  await assert.rejects(secondRead, {name: "AbortError"});
  assert.equal(signOuts(), 0, "cancelling a concurrent per-project 403 refusal must not sign out");
  assert.equal(session.active, true);
  assert.equal(session.csrfToken, csrfToken);
  assert.ok(cache.get(firstPath), "protected cache state remains intact");
});

test("CL-929: direct concurrent readPage per-project refusals keep the session when one cancels the other", async t => {
  const firstPath = paths.policy(project);
  const secondPath = paths.taxonomy(project);
  const {answer, releaseAfterSecondStarts} = concurrentRefusalFetch(firstPath);
  const {session, signOuts} = await activeSession(t, answer);

  const firstCtrl = new AbortController();
  const secondCtrl = new AbortController();
  const secondRead = session.protect(secondCtrl.signal, () => readPage(secondPath, secondCtrl.signal));
  const firstRead = session.protect(firstCtrl.signal, () => readPage(firstPath, firstCtrl.signal)).catch(error => {
    if (error instanceof CapabilityRefused) secondCtrl.abort();
    throw error;
  });

  await releaseAfterSecondStarts();

  await assert.rejects(firstRead, CapabilityRefused);
  await assert.rejects(secondRead, {name: "AbortError"});
  assert.equal(signOuts(), 0);
  assert.equal(session.active, true);
  assert.equal(session.csrfToken, csrfToken);
});

/** Start one streaming refusal under an active session, abort it mid-body, and return session/stream state. */
async function abortMidBody(t, {path = paths.policy(project), status = 403, prefix = '{"error":', mode = "error", reason, run}) {
  let stream = null;
  const ctx = await activeSession(t, async (_reqPath, request) => {
    stream = streamingBody(prefix, request.signal, mode);
    return new Response(stream.body, {status, headers: jsonHeaders});
  });
  const controller = new AbortController();
  const pending = ctx.session.protect(controller.signal, () => (run ? run(controller.signal) : readPage(path, controller.signal)));
  while (!stream) await new Promise(resolve => setImmediate(resolve));
  await stream.ready;
  controller.abort(reason);
  return {...ctx, stream, pending};
}

test("CL-929: cancelling a stalled or truncated per-project 403 body rejects with abort and keeps the session", {timeout: 1500}, async t => {
  for (const mode of ["stalled", "truncate"]) {
    const {session, signOuts, stream, pending} = await abortMidBody(t, {mode});
    await assert.rejects(pending, {name: "AbortError"});
    assert.equal(signOuts(), 0, `${mode} 403 body cancellation must not sign out`);
    assert.equal(session.active, true);
    assert.equal(session.csrfToken, csrfToken);
    if (mode === "stalled") assert.equal(stream.wasCanceled(), true, "stalled stream is canceled on abort");
    t.mock.restoreAll();
  }
});

test("CL-929: timing out mid-body on a per-project 403 refusal throws TemporaryReadFailure without signing out", async t => {
  const {session, signOuts, pending} = await abortMidBody(t, {reason: new TemporaryReadFailure("Timed out")});
  await assert.rejects(pending, TemporaryReadFailure);
  assert.equal(signOuts(), 0);
  assert.equal(session.active, true);
  assert.equal(session.csrfToken, csrfToken);
});

test("CL-929: aborting a per-project write 403 refusal mid-body does not sign out even without a writeText signal arg", async t => {
  const {session, signOuts, pending} = await abortMidBody(t, {
    run: async signal => {
      const response = await globalThis.fetch("/v1/commands/message_send", {signal});
      return writeText(response, "/v1/commands/message_send");
    },
  });
  await assert.rejects(pending, {name: "AbortError"});
  assert.equal(signOuts(), 0);
  assert.equal(session.active, true);
  assert.equal(session.csrfToken, csrfToken);
});

test("CL-929: aborting a per-project 409 coded refusal mid-body rejects with AbortError instead of ReadRefused", async t => {
  const {session, signOuts, pending} = await abortMidBody(t, {
    path: paths.epics(project, "c1"),
    status: 409,
    prefix: '{"error":{"code":',
  });
  await assert.rejects(pending, error => error.name === "AbortError" && !(error instanceof ReadRefused));
  assert.equal(signOuts(), 0);
  assert.equal(session.active, true);
});

test("CL-929: genuine 401 session loss and non-aborted unreadable 403 responses still clear protected state and sign out", async t => {
  const cases = [
    {label: "genuine 401", path: paths.epics(project, null), make: () => new Response(null, {status: 401})},
    {label: "genuine 401 with JSON body", path: paths.policy(project), make: () => new Response(forbidden, {status: 401, headers: jsonHeaders})},
    {label: "core path 403 even with CAPABILITY_FORBIDDEN", path: "/v1/projects", make: () => new Response(forbidden, {status: 403, headers: jsonHeaders})},
    {label: "bare 403 without abort", path: paths.epics(project, null), make: () => new Response(null, {status: 403})},
    {
      label: "non-abort network error mid-403 body",
      path: paths.epics(project, null),
      make: () => new Response(new ReadableStream({
        start(controller) {
          controller.enqueue(encoder.encode('{"error":'));
          controller.error(new TypeError("connection reset"));
        },
      }), {status: 403, headers: jsonHeaders}),
    },
    {
      label: "non-abort invalid UTF-8 in 403 body",
      path: paths.epics(project, null),
      make: () => new Response(new Uint8Array([0xff, 0xfe]), {status: 403, headers: jsonHeaders}),
    },
    {
      label: "non-abort oversized 403 body",
      path: paths.epics(project, null),
      make: () => new Response("x".repeat(65 * 1024), {status: 403, headers: jsonHeaders}),
    },
  ];
  for (const entry of cases) {
    const {session, cache, signOuts} = await activeSession(t, () => entry.make());
    const signal = new AbortController().signal;
    await assert.rejects(session.protect(signal, () => readPage(entry.path, signal)), AccessRequired, entry.label);
    assert.equal(signOuts(), 1, `${entry.label}: must sign out`);
    assert.equal(session.active, false, `${entry.label}: session becomes inactive`);
    assert.equal(session.csrfToken, null, `${entry.label}: CSRF token is cleared`);
    assert.equal(cache.size, 0, `${entry.label}: protected cache is cleared`);
    t.mock.restoreAll();
  }
});

test("CL-929: genuine 401 after a cancelled per-project 403 refusal still clears protected state and signs out", async t => {
  let step = 0;
  let stream = null;
  const {session, cache, signOuts} = await activeSession(t, async (_path, request) => {
    step += 1;
    if (step === 1) {
      stream = streamingBody('{"error":', request.signal, "error");
      return new Response(stream.body, {status: 403, headers: jsonHeaders});
    }
    return new Response(null, {status: 401});
  });
  const cancelled = new AbortController();
  const first = session.protect(cancelled.signal, () => readPage(paths.policy(project), cancelled.signal));
  while (!stream) await new Promise(resolve => setImmediate(resolve));
  await stream.ready;
  cancelled.abort();
  await assert.rejects(first, {name: "AbortError"});
  assert.equal(signOuts(), 0);
  assert.equal(session.active, true);
  assert.equal(cache.size, 1);

  const active = new AbortController();
  await assert.rejects(session.protect(active.signal, () => readPage(paths.policy(project), active.signal)), AccessRequired);
  assert.equal(signOuts(), 1);
  assert.equal(session.active, false);
  assert.equal(session.csrfToken, null);
  assert.equal(cache.size, 0);
});
