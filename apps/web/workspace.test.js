import assert from "node:assert/strict";
import {test} from "node:test";
import {ProjectionCache, cachedRead, maxBytes, maxEntries} from "./cache.js";
import {Backoff, LiveFrontier, affects, changeClasses} from "./live.js";
import {Reader, Unavailable} from "./loader.js";
import {AccessRequired, BrowserSession, CursorReset, ReadRefused} from "./read.js";
import {cacheable, clampText, describe, encodeFilter, normalize, paths, projectSelector, scopedKey, segment} from "./routes.js";

const signal = new AbortController().signal;
const project = "project.one";
const selector = projectSelector(project);
const json = {"Content-Type": "application/json"};

function reply(body, etag, status = 200) {
  return new Response(body, {status, headers: etag ? {...json, ETag: etag} : json});
}

function notModified(etag) {
  return new Response(null, {status: 304, headers: {ETag: etag}});
}

function failure(status, code) {
  return Response.json({error: {code}}, {status});
}

/** Install a fetch mock that answers from `answer(path, headers)` and records every request. */
function serve(t, answer) {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (path, request) => {
    calls.push({path, validator: request.headers?.["If-None-Match"] ?? null});
    return answer(path, request.headers ?? {}, calls.length);
  });
  return calls;
}

test("revalidates with the exact strong tag and reuses memory on a matching 304", async t => {
  const cache = new ProjectionCache("v");
  const path = paths.epics(project, null);
  const calls = serve(t, (_, headers) => headers["If-None-Match"] ? notModified('"one"') : reply('{"first":1}', '"one"'));
  assert.deepEqual(await cachedRead(cache, path, signal), {text: '{"first":1}', revalidated: false});
  assert.deepEqual(await cachedRead(cache, path, signal), {text: '{"first":1}', revalidated: true});
  assert.deepEqual(calls.map(call => call.validator), [null, '"one"']);
});

test("ignores weak and wildcard tags, so they are never sent back", async t => {
  const cache = new ProjectionCache("v");
  const path = paths.policy(project);
  for (const tag of ['W/"weak"', "*"]) {
    const calls = serve(t, () => reply("{}", tag));
    await cachedRead(cache, path, signal);
    await cachedRead(cache, path, signal);
    assert.deepEqual(calls.map(call => call.validator), [null, null]);
    t.mock.restoreAll();
  }
  assert.equal(cache.size, 0);
});

test("a 304 without a matching memory entry retries once without a validator", async t => {
  const cache = new ProjectionCache("v");
  const path = paths.taxonomy(project);
  const calls = serve(t, (_, headers, count) => count === 1 ? notModified('"stale"') : reply('{"fresh":1}', '"two"'));
  assert.deepEqual(await cachedRead(cache, path, signal), {text: '{"fresh":1}', revalidated: false});
  assert.deepEqual(calls.map(call => call.validator), [null, null]);
  cache.put(path, '"two"', '{"fresh":1}', 11);
  calls.length = 0;
  t.mock.restoreAll();
  serve(t, () => notModified('"other"'));
  await assert.rejects(cachedRead(cache, path, signal), /unrequested 304/);
});

test("evicts the least recently used entry past eight representations or 16 MiB", () => {
  const cache = new ProjectionCache("v");
  const pathFor = index => paths.epics(`project-${index}`, null);
  for (let index = 0; index < maxEntries + 1; index += 1) {
    cache.put(pathFor(index), `"${index}"`, "{}", 2);
    if (index === 1) cache.get(pathFor(0));
  }
  assert.equal(cache.size, maxEntries);
  assert.ok(cache.get(pathFor(0)), "recently used entry stays");
  assert.equal(cache.get(pathFor(1)), null, "least recently used entry leaves");
  const half = maxBytes / 2;
  cache.put(pathFor(20), '"a"', "a", half);
  cache.put(pathFor(21), '"b"', "b", half);
  assert.ok(cache.bytes <= maxBytes);
  cache.put(pathFor(22), '"c"', "c", 1);
  assert.ok(cache.bytes <= maxBytes);
  assert.equal(cache.get(pathFor(20)), null);
  cache.put(pathFor(23), '"d"', "d", maxBytes + 1);
  assert.equal(cache.get(pathFor(23)), null, "an oversized representation is not kept");
});

test("never caches sessions, events, request forms or full messages", async t => {
  const excluded = ["/v1/web/session", "/v1/events", "/v1/projects", paths.request(project, "ask"),
    paths.message(project, "agent", "message")];
  for (const path of excluded) assert.equal(cacheable(path), false, path);
  assert.equal(cacheable(`${paths.request(project, "ask")}?more=1`), false);
  for (const path of [paths.received(project, "agent", null), paths.roster(null), paths.inbox({}, null),
    `${paths.request(project, "ask")}/answers`, `${paths.request(project, "ask")}/files?kind=submitted`,
    `${paths.request(project, "ask")}/recipients?answer=a1`,
    paths.ticket(project, "ticket"), paths.history(project, "ticket", null)]) {
    assert.equal(cacheable(path), true, path);
  }
  assert.deepEqual(describe(paths.inbox({}, null)).classes, ["needs_you"]);
  assert.deepEqual(describe(paths.inbox({text: "sienna"}, null)).classes, ["needs_you", "history", "agents"]);
  assert.deepEqual(describe(`${paths.request(project, "ask")}/files?kind=submitted`).classes, ["needs_you", "tickets"]);
  assert.deepEqual(describe(`${paths.request(project, "ask")}/recipients?answer=a1`).classes, ["needs_you", "agents"]);
  const cache = new ProjectionCache("v");
  const calls = serve(t, () => reply("{}", '"form"'));
  await cachedRead(cache, paths.request(project, "ask"), signal);
  await cachedRead(cache, paths.request(project, "ask"), signal);
  assert.deepEqual(calls.map(call => call.validator), [null, null]);
  assert.equal(cache.size, 0);
});

test("keys entries by normalized URL, session generation and decoder version", () => {
  const cache = new ProjectionCache("v1");
  const path = `/v1/agents?project_id=${selector}&limit=25`;
  cache.put(path, '"x"', "{}", 2);
  assert.ok(cache.get(`/v1/agents?limit=25&project_id=${selector}`));
  cache.clear();
  assert.equal(cache.get(path), null, "a new session generation never revalidates an old entry");
  assert.equal(cache.size, 0);
  assert.notEqual(new ProjectionCache("v2").key(path), cache.key(path));
});

test("an auth refusal clears the cache and capability memory through the session", async t => {
  const cache = new ProjectionCache("v");
  const reader = new Reader(cache, {decodeEpics: text => text});
  cache.put(paths.epics(project, null), '"e"', "{}", 2);
  const session = new BrowserSession(() => {
    cache.clear();
    reader.clear();
  });
  serve(t, () => new Response(null, {status: 401}));
  await assert.rejects(session.protect(signal, () => reader.json(paths.epics(project, null), "decodeEpics", {}, signal)),
    AccessRequired);
  assert.equal(cache.size, 0);
});

test("CURSOR_RESET restarts the first page once; other 409s keep their error", async t => {
  const cache = new ProjectionCache("v");
  const reader = new Reader(cache, {decodeEpics: text => text});
  const build = cursor => paths.epics(project, cursor);
  cache.put(build("old"), '"old"', '{"page":2}', 10);
  const calls = serve(t, path => path.includes("cursor=") ? failure(409, "CURSOR_RESET") : reply('{"page":1}', '"p1"'));
  const result = await reader.page(build, "old", "decodeEpics", {}, signal);
  assert.deepEqual(result, {data: {page: 1}, revalidated: false, cursor: null, reset: true});
  assert.deepEqual(calls.map(call => call.path), [build("old"), build(null)]);
  assert.equal(cache.get(build("old")), null, "the reset cursor's validator is forgotten");
  t.mock.restoreAll();
  serve(t, () => failure(409, "REVISION_CONFLICT"));
  await assert.rejects(reader.page(build, "old", "decodeEpics", {}, signal),
    error => error instanceof ReadRefused && error.code === "REVISION_CONFLICT");
  t.mock.restoreAll();
  serve(t, () => failure(409, "CURSOR_RESET"));
  await assert.rejects(reader.page(build, null, "decodeEpics", {}, signal), CursorReset);
});

const forbidden = '{"error":{"code":"CAPABILITY_FORBIDDEN"}}';

test("only the exact JSON CAPABILITY_FORBIDDEN keeps the session; it is remembered per project", async t => {
  const reader = new Reader(new ProjectionCache("v"), {decodeEpics: text => text});
  let refused = 0;
  const session = new BrowserSession(() => { refused += 1; });
  const calls = serve(t, () => reply(forbidden, null, 403));
  const read = path => session.protect(signal, () => reader.json(path, "decodeEpics", {}, signal));
  await assert.rejects(read(paths.epics(project, null)), error => error instanceof Unavailable && error.fresh && error.capability === "epics_read");
  await assert.rejects(read(paths.epics(project, null)), error => error instanceof Unavailable && !error.fresh);
  assert.equal(calls.length, 1, "the known-missing capability is not requested again");
  await assert.rejects(read(paths.roster(null)), error => error instanceof Unavailable && error.capability === "agents_read");
  assert.equal(refused, 0);
  for (const path of ["/v1/projects", "/v1/workspace/bootstrap"]) await assert.rejects(read(path), AccessRequired);
  assert.equal(refused, 2, "a 403 on Projects or Bootstrap ends the session even with the scoped body");
});

test("a bare Authelia 403, any other 403 body or type, and any 401 end the browser session", async t => {
  const refusals = [
    new Response(null, {status: 403}),
    new Response("<html>Forbidden</html>", {status: 403, headers: {"Content-Type": "text/html"}}),
    new Response(forbidden, {status: 403, headers: {"Content-Type": "application/json; charset=utf-8"}}),
    new Response(forbidden, {status: 403, headers: {"Content-Type": "text/plain"}}),
    failure(403, "FORBIDDEN"),
    new Response('{"error":{"code":"CAPABILITY_FORBIDDEN","detail":1}}', {status: 403, headers: json}),
    new Response('{"error":{"code":"OTHER","code":"CAPABILITY_FORBIDDEN"}}', {status: 403, headers: json}),
    new Response(' {"error":{"code":"CAPABILITY_FORBIDDEN"}} ', {status: 403, headers: json}),
    new Response(new Uint8Array([0xef, 0xbb, 0xbf, ...new TextEncoder().encode(forbidden)]), {status: 403, headers: json}),
    new Response("{", {status: 403, headers: json}),
    reply(forbidden, null, 401),
  ];
  serve(t, () => refusals.shift());
  let refused = 0;
  const session = new BrowserSession(() => { refused += 1; });
  const reader = new Reader(new ProjectionCache("v"), {decodeEpics: text => text});
  for (let count = 1; refusals.length; count += 1) {
    await assert.rejects(session.protect(signal, () => reader.json(paths.epics(project, null), "decodeEpics", {}, signal)),
      AccessRequired);
    assert.equal(refused, count);
  }
});

test("a read that started before a session wipe never writes page memory", async t => {
  const cache = new ProjectionCache("v");
  const path = paths.epics(project, null);
  const {promise, resolve} = Promise.withResolvers();
  serve(t, () => promise);
  const before = cache.sessionGeneration;
  const read = cachedRead(cache, path, signal);
  cache.clear();
  assert.equal(cache.sessionGeneration, before + 1);
  resolve(reply('{"old":1}', '"old"'));
  await assert.rejects(read, error => error.name === "AbortError");
  assert.equal(cache.size, 0, "the pre-wipe response is dropped");
  cache.put(path, '"old"', "{}", 2, before);
  assert.equal(cache.size, 0, "a write carrying an older generation is refused");
  cache.put(path, '"new"', "{}", 2, cache.sessionGeneration);
  assert.equal(cache.size, 1);
});

test("full messages read as exact plain text without validators", async t => {
  const reader = new Reader(new ProjectionCache("v"), {});
  const calls = serve(t, () => new Response("Plain <b>text</b>", {headers: {"Content-Type": "text/plain; charset=utf-8", ETag: '"m"'}}));
  assert.equal(await reader.text(paths.message(project, "agent", "m1"), signal), "Plain <b>text</b>");
  assert.equal(await reader.text(paths.message(project, "agent", "m1"), signal), "Plain <b>text</b>");
  assert.deepEqual(calls.map(call => call.validator), [null, null]);
});

test("encodes the closed view filter canonically in unpadded base64url", () => {
  const epic = scopedKey(project, "epic/é");
  const status = scopedKey(project, "custom-queued");
  const tag = scopedKey(project, "t1");
  const encoded = encodeFilter({status, group: "status", epic, tag, assignee: "ana", archived: true});
  assert.match(encoded, /^[A-Za-z0-9_-]+$/);
  const decoded = new TextDecoder().decode(Buffer.from(encoded, "base64url"));
  assert.equal(decoded, '{"view":{"surface":"archived","status_filter":"custom-queued","tag_filter":"all","group_by":"status",' +
    '"order_by":"manual","tag_ids":["t1"],"tag_mode":"any","actual_assignee":"ana","epic_id":"epic/é"}}');
  const plain = new TextDecoder().decode(Buffer.from(encodeFilter({}), "base64url"));
  assert.equal(plain, '{"view":{"surface":"tickets","status_filter":"all","tag_filter":"all","group_by":"status","order_by":"manual"}}');
  const url = new URL(paths.tickets(project, {text: "find me"}, "c1"), "https://x.invalid");
  assert.deepEqual([...url.searchParams.keys()], ["limit", "cursor", "text", "filter"]);
  assert.equal(url.pathname, `/v1/projects/${selector}/tickets`);
});

test("clamps search text at 4,000 UTF-8 bytes without splitting characters", () => {
  assert.equal(clampText("a".repeat(5000)).length, 4000);
  const wide = clampText("é".repeat(2001));
  assert.equal(new TextEncoder().encode(wide).byteLength, 4000);
  const emoji = clampText(`${"a".repeat(3998)}😀`);
  assert.equal(emoji, "a".repeat(3998), "a four-byte character that does not fit is dropped whole");
  assert.equal(clampText("a\0b"), "ab");
});

test("builds canonical selectors and closed path segments from validated IDs", () => {
  assert.equal(projectSelector("é/x"), "p1_c3a92f78");
  assert.equal(segment("CL-1:a@b"), "CL-1:a@b");
  assert.equal(segment("a b é"), "a%20b%20%C3%A9");
  for (const invalid of ["", "..", "a/b", "a?b", "a#b", "a%b", "a\nb"]) assert.throws(() => segment(invalid), invalid);
  assert.deepEqual(describe(paths.received(project, "agent", null)),
    {project: selector, classes: ["received"], capability: "agents_read"});
  assert.equal(describe(paths.allTickets({}, null)).project, null);
});

test("coalesces multi-projection changes and advances only completed frontiers", () => {
  const frontier = new LiveFrontier();
  frontier.reset("c0");
  const decode = text => JSON.parse(text);
  frontier.receive({type: "change", cursor: "c1"}, JSON.stringify({project_id: project, projection: "tickets"}), decode);
  frontier.receive({type: "change", cursor: "c2"},
    JSON.stringify({project_id: "other", projection: "needs_you", projections: ["needs_you", "received"]}), decode);
  frontier.receive({type: "checkpoint", cursor: "c3"}, null, decode);
  const batch = frontier.take();
  assert.equal(batch.cursor, "c3");
  assert.deepEqual([...batch.changes.get(selector)].sort(), ["epics", "tickets", "triages"]);
  assert.equal(affects(batch, describe(paths.epics(project, null))), true);
  assert.equal(affects(batch, describe(paths.policy(project))), false);
  assert.equal(affects(batch, describe(paths.received("other", "agent", null))), true);
  assert.equal(affects(batch, describe(paths.roster(null))), false);
  frontier.receive({type: "change", cursor: "c4"}, "not json", decode);
  frontier.restore(batch);
  assert.equal(frontier.applied, "c0", "a failed refresh keeps the applied frontier");
  const merged = frontier.take();
  assert.equal(merged.cursor, "c4");
  assert.equal(merged.all, true, "an undecodable change invalidates everything");
  frontier.complete(merged);
  assert.equal(frontier.applied, "c4");
  assert.deepEqual([...changeClasses({projection: "received"})], ["received"]);
});

test("invalidates hidden cached views but keeps visible ones for covered 304s", () => {
  const cache = new ProjectionCache("v");
  const visible = paths.tickets(project, {}, null);
  const hidden = paths.epics(project, null);
  const unrelated = paths.policy(project);
  for (const path of [visible, hidden, unrelated]) cache.put(path, '"t"', "{}", 2);
  const batch = {all: false, changes: new Map([[selector, changeClasses({projection: "tickets"})]])};
  cache.invalidate(info => affects(batch, info), new Set([normalize(visible)]));
  assert.ok(cache.get(visible));
  assert.equal(cache.get(hidden), null);
  assert.ok(cache.get(unrelated));
});

test("recent ticket views are bounded, consumed once and discarded on changes or session loss", () => {
  const cache = new ProjectionCache("v");
  const save = id => cache.rememberTickets(id, {filters: {text: "private"}, page: {
    loadedPaths: [id ? paths.tickets(id, {}, null) : paths.allTickets({}, null)],
  }});
  for (let i = 0; i < 9; i++) save("p" + i);
  assert.equal(cache.ticketFilters("p0"), undefined);
  assert.equal(cache.takeTickets("p8").filters.text, "private");
  assert.equal(cache.takeTickets("p8"), undefined);
  save(project);
  save(null);
  const batch = {all: false, changes: new Map([[selector, changeClasses({projection: "tickets"})]])};
  cache.invalidate(info => affects(batch, info));
  assert.equal(cache.takeTickets(project), undefined);
  assert.equal(cache.takeTickets(null), undefined);
  assert.ok(cache.ticketFilters("p7"));
  cache.clear();
  assert.equal(cache.takeTickets("p7"), undefined);
});

test("backs off between one and ten seconds", () => {
  const backoff = new Backoff();
  assert.deepEqual(Array.from({length: 6}, () => backoff.next()), [1000, 2000, 4000, 8000, 10000, 10000]);
  backoff.reset();
  assert.equal(backoff.next(), 1000);
});
