import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {ProjectionCache, cachedAuxRead, cachedRead, maxBytes, maxEntries} from "./cache.js";
import {LiveFrontier, Workspace, affects, extractTicketDeltas} from "./live.js";
import {TemporaryReadFailure} from "./read.js";
import {describe, paths, projectSelector} from "./routes.js";

installDom();
const {App} = await import("./app.js");
const {core, skip} = await loadWebCore();

const signal = new AbortController().signal;
const project = "project.one";
const otherProject = "project.two";
const selector = projectSelector(project);
const otherSelector = projectSelector(otherProject);
const jsonHeaders = {"Content-Type": "application/json"};

function reply(body, etag, status = 200) {
  return new Response(body, {status, headers: etag ? {...jsonHeaders, ETag: etag} : jsonHeaders});
}

function notModified(etag) {
  return new Response(null, {status: 304, headers: {ETag: etag}});
}

function serve(t, answer) {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (path, request = {}) => {
    calls.push({path, validator: request.headers?.["If-None-Match"] ?? null});
    return answer(path, request.headers ?? {}, calls.length);
  });
  return calls;
}

function makeOpenStream(chunks, abortSignal) {
  let index = 0;
  return new Response(new ReadableStream({
    pull(controller) {
      if (index < chunks.length) {
        controller.enqueue(new TextEncoder().encode(chunks[index++]));
        return;
      }
      return new Promise(resolve => {
        abortSignal?.addEventListener("abort", () => {
          try { controller.close(); } catch {}
          resolve();
        }, {once: true});
      });
    },
  }), {status: 200, headers: {"Content-Type": "text/event-stream"}});
}

test("CL-694 Part 2: large-board cache limits, hit-rate, and bytesSaved telemetry", async t => {
  assert.equal(maxEntries, 64);
  assert.equal(maxBytes, 24 * 1024 * 1024);
  const cache = new ProjectionCache("v");
  const payload = JSON.stringify({data: {rows: Array.from({length: 50}, (_, i) => ({id: `t-${i}`, title: "Ticket " + i}))}});
  const payloadBytes = new TextEncoder().encode(payload).length;
  const views = Array.from({length: 30}, (_, i) => paths.ticket(project, `t-${i}`));
  const tags = new Map(views.map((p, i) => [p, `"tag-${i}"`]));
  const calls = serve(t, (path, headers) => {
    const tag = tags.get(path);
    return headers["If-None-Match"] === tag ? notModified(tag) : reply(payload, tag);
  });

  for (const path of views) {
    const r = await cachedRead(cache, path, signal);
    assert.equal(r.revalidated, false);
  }
  for (let round = 0; round < 3; round += 1) {
    for (const path of views) {
      const r = await cachedRead(cache, path, signal);
      assert.equal(r.revalidated, true);
    }
  }
  assert.equal(calls.length, 120);
  const stats = cache.stats;
  assert.equal(stats.requests, 120);
  assert.equal(stats.fullReads, 30);
  assert.equal(stats.revalidated, 90);
  assert.equal(stats.hitRate, 0.75);
  assert.equal(stats.bytesReceived, payloadBytes * 30);
  assert.equal(stats.bytesSaved, payloadBytes * 90);
  assert.equal(stats.evictions, 0);
  assert.equal(cache.size, 30);
});

test("CL-694 Part 2: cachedAuxRead revalidates /v1/projects with strong ETag and clears on reset", async t => {
  const cache = new ProjectionCache("v");
  const body = JSON.stringify({data: {projects: [{id: project, selector, name: "One"}], has_more: false}});
  const calls = serve(t, (_, headers) =>
    headers["If-None-Match"] === '"proj-1"' ? notModified('"proj-1"') : reply(body, '"proj-1"'),
  );

  const first = await cachedAuxRead(cache, "/v1/projects", signal);
  assert.equal(first.revalidated, false);
  const second = await cachedAuxRead(cache, "/v1/projects", signal);
  assert.equal(second.revalidated, true);
  assert.equal(second.text, body);
  assert.deepEqual(calls.map(c => c.validator), [null, '"proj-1"']);
  assert.equal(cache.stats.revalidated, 1);

  cache.clear();
  const third = await cachedAuxRead(cache, "/v1/projects", signal);
  assert.equal(third.revalidated, false);
  assert.equal(calls[2].validator, null);
});

test("CL-694 Part 2: row-level ticket delta extraction and narrow invalidation with safe fallback", () => {
  const withIds = extractTicketDeltas({ticket_ids: ["t-1", "t-2"], tickets: [{id: "t-3", revision: 4}]});
  assert.equal(withIds.size, 3);
  assert.equal(withIds.get("t-3"), 4);

  const entityOnly = extractTicketDeltas({entity_kind: "task", entity_id: "t-9", revision: 7});
  assert.equal(entityOnly.get("t-9"), 7);

  const withoutIds = extractTicketDeltas({project_id: project, projection: "tickets"});
  assert.equal(withoutIds.size, 0);

  const frontier = new LiveFrontier();
  const decode = text => JSON.parse(text);
  frontier.receive(
    {type: "change", cursor: "c-1"},
    JSON.stringify({project_id: project, projection: "tickets", ticket_ids: ["t-1"]}),
    decode,
  );
  const narrowBatch = frontier.take();
  const listPath = paths.tickets(project, {}, null);
  const t1Path = paths.ticket(project, "t-1");
  const t2Path = paths.ticket(project, "t-2");
  const h1Path = paths.history(project, "t-1", null);
  const h2Path = paths.history(project, "t-2", null);
  const policyPath = paths.policy(project);
  const otherListPath = paths.tickets(otherProject, {}, null);

  assert.equal(affects(narrowBatch, describe(listPath), listPath), true);
  assert.equal(affects(narrowBatch, describe(t1Path), t1Path), true);
  assert.equal(affects(narrowBatch, describe(t2Path), t2Path), false, "unrelated ticket detail stays cached");
  assert.equal(affects(narrowBatch, describe(h1Path), h1Path), true);
  assert.equal(affects(narrowBatch, describe(h2Path), h2Path), false, "unrelated ticket history stays cached");
  assert.equal(affects(narrowBatch, describe(policyPath), policyPath), false, "unrelated policy stays cached");
  assert.equal(affects(narrowBatch, describe(otherListPath), otherListPath), false, "unrelated project stays cached");

  // Frame without ticket IDs safely falls back to invalidating every ticket view in that project.
  frontier.receive(
    {type: "change", cursor: "c-2"},
    JSON.stringify({project_id: project, projection: "tickets"}),
    decode,
  );
  const fallbackBatch = frontier.take();
  assert.equal(affects(fallbackBatch, describe(t2Path), t2Path), true, "missing delta IDs safely falls back");
  assert.equal(affects(fallbackBatch, describe(otherListPath), otherListPath), false, "other project still stays cached");
});

function makeWorkspaceApp({cache, projectsList, listPath, loadCalls, deltaCalls, statusLog, onBootstrap}) {
  return {
    cache,
    state: {projects: projectsList},
    core: {decodeBootstrap: text => text, decodeProjects: text => text, decodeChange: text => text},
    session: {active: true, bootstrap: onBootstrap, protect: async (_signal, fn) => fn()},
    main: {
      paths: () => [listPath],
      load: async mode => { loadCalls.push(mode); return true; },
      applyDeltas: async deltas => { deltaCalls.push(deltas); return true; },
    },
    detail: {view: null, paths: () => [], clear: () => {}, load: async () => true},
    abort: () => {}, adopt: () => {}, applyProjects: () => true, notify: () => {}, markStale: () => {},
    status: (text, warning = false) => statusLog.push({text, warning}),
    wipe: () => {},
    run: async (_lane, fn) => fn(signal),
  };
}

function mockRestartStream(t, {projectsList, cache, t1Path, t2Path, onBeforeReset, onSettled}) {
  let sseAttempt = 0;
  t.mock.method(globalThis, "fetch", async (url, init = {}) => {
    if (url !== "/v1/events") return reply(JSON.stringify({data: {projects: projectsList, has_more: false}}), '"p1"');
    sseAttempt += 1;
    const lastEventId = init.headers?.["Last-Event-ID"] ?? null;
    if (sseAttempt === 1) {
      assert.equal(lastEventId, "boot-1");
      return new Response(
        `event: ready\nid: c-1\ndata: {}\n\nevent: change\nid: c-2\ndata: ${JSON.stringify({project_id: project, projection: "tickets", ticket_ids: ["t-1"]})}\n\n`,
        {status: 200, headers: {"Content-Type": "text/event-stream"}},
      );
    }
    if (sseAttempt === 2) {
      assert.equal(lastEventId, "c-2");
      onBeforeReset({t1: cache.get(t1Path) !== null, t2: cache.get(t2Path) !== null, policy: cache.get(paths.policy(project)) !== null});
      return new Response(`event: ready\nid: c-2\ndata: {}\n\nevent: reset\ndata: {"reason":"cursor_expired"}\n\n`, {status: 200, headers: {"Content-Type": "text/event-stream"}});
    }
    assert.equal(lastEventId, "boot-3");
    onSettled();
    return makeOpenStream([`event: ready\nid: c-3\ndata: {}\n\n`], init.signal);
  });
  return () => sseAttempt;
}

test("CL-694 Part 2: Workspace uses row-level deltas, reconnects without full rebootstrap, and recovers from reset/503 restart", async t => {
  const statusLog = [];
  const loadCalls = [];
  const deltaCalls = [];
  const projectsList = [{id: project, selector, name: "One"}, {id: otherProject, selector: otherSelector, name: "Two"}];
  const cache = new ProjectionCache("v");
  const listPath = paths.tickets(project, {}, null);
  const t1Path = paths.ticket(project, "t-1");
  const t2Path = paths.ticket(project, "t-2");
  let bootstrapCalls = 0;
  let cachedBeforeReset = null;
  let settledDone;
  const donePromise = new Promise(resolve => { settledDone = resolve; });

  const getAttempts = mockRestartStream(t, {
    projectsList, cache, t1Path, t2Path,
    onBeforeReset: state => { cachedBeforeReset = state; },
    onSettled: () => settledDone(),
  });
  const origSetTimeout = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (fn, ms) => origSetTimeout(fn, ms <= 10000 ? 5 : ms));

  const app = makeWorkspaceApp({
    cache, projectsList, listPath, loadCalls, deltaCalls, statusLog,
    onBootstrap: async () => {
      bootstrapCalls += 1;
      if (bootstrapCalls === 2) throw new TemporaryReadFailure("restarting");
      return {events_covered: true, event_cursor: `boot-${bootstrapCalls}`, projects: projectsList};
    },
  });
  const workspace = new Workspace(app);
  await workspace.bootstrap(false);
  cache.put(t1Path, '"t1-v1"', '{"id":"t-1"}', 12);
  cache.put(t2Path, '"t2-v1"', '{"id":"t-2"}', 12);
  cache.put(paths.policy(project), '"pol-v1"', '{"rev":1}', 9);
  await donePromise;
  await new Promise(resolve => origSetTimeout(resolve, 20));
  workspace.stop();

  assert.equal(bootstrapCalls, 3, "boot-1 + failed 503 restart + recovered boot-3 (valid c-2 reconnect skipped rebootstrap)");
  assert.equal(getAttempts(), 3);
  assert.deepEqual(cachedBeforeReset, {t1: false, t2: true, policy: true}, "row-level delta invalidated only t-1");
  assert.equal(deltaCalls.length, 1, "row-level delta hook invoked for ticket_ids change");
  assert.equal(deltaCalls[0].get(selector)?.has("t-1"), true);
  assert.ok(loadCalls.includes("initial") && loadCalls.includes("passive"));
  assert.ok(statusLog.some(entry => entry.text === "Connected" && entry.warning === false));
});

test("CL-694 W1: consecutive Workspace.recheck() revalidates /v1/projects with If-None-Match", async t => {
  const projectsList = [{id: project, selector, name: "One"}];
  const body = JSON.stringify({data: {projects: projectsList, has_more: false}});
  const bodyBytes = new TextEncoder().encode(body).length;
  const cache = new ProjectionCache("v");
  const calls = serve(t, (path, headers) => {
    assert.equal(path, "/v1/projects");
    return headers["If-None-Match"] === '"p-etag-1"' ? notModified('"p-etag-1"') : reply(body, '"p-etag-1"');
  });
  const app = makeWorkspaceApp({
    cache, projectsList, listPath: paths.tickets(project, {}, null),
    loadCalls: [], deltaCalls: [], statusLog: [],
    onBootstrap: async () => ({events_covered: false, event_cursor: null, projects: projectsList}),
  });
  const workspace = new Workspace(app);
  workspace.recheck();
  await new Promise(resolve => setTimeout(resolve, 10));
  workspace.recheck();
  await new Promise(resolve => setTimeout(resolve, 10));

  assert.deepEqual(calls.map(c => c.validator), [null, '"p-etag-1"']);
  assert.equal(cache.stats.requests, 2);
  assert.equal(cache.stats.revalidated, 1);
  assert.equal(cache.stats.bytesSaved, bodyBytes);
});

test("CL-694 W2: /relations ignores single-ticket narrowing and applyDeltas keeps detail cache for revalidation", async t => {
  const frontier = new LiveFrontier();
  frontier.receive(
    {type: "change", cursor: "c-1"},
    JSON.stringify({project_id: project, projection: "tickets", ticket_ids: ["t-1"]}),
    text => JSON.parse(text),
  );
  const batch = frontier.take();
  const t2Relations = paths.section(project, "t-2", "relations", null);
  const t2Attachments = paths.section(project, "t-2", "attachments", null);
  assert.equal(affects(batch, describe(t2Relations), t2Relations), true, "target ticket edit must invalidate other ticket's /relations");
  assert.equal(affects(batch, describe(t2Attachments), t2Attachments), false, "unrelated ticket /attachments stays cached");

  // When main.applyDeltas returns true, detail cache entry must survive until detail.load revalidates.
  const projectsList = [{id: project, selector, name: "One"}];
  const cache = new ProjectionCache("v");
  const listPath = paths.tickets(project, {}, null);
  const t1Path = paths.ticket(project, "t-1");
  let detailLoadCount = 0;
  let detailHadTag = false;
  let releaseDetail;
  const detailRefreshed = new Promise(resolve => { releaseDetail = resolve; });
  t.mock.method(globalThis, "fetch", async (_url, init = {}) => makeOpenStream([
    `event: ready\nid: c-1\ndata: {}\n\nevent: change\nid: c-2\ndata: ${JSON.stringify({project_id: project, projection: "tickets", ticket_ids: ["t-1"]})}\n\n`,
  ], init.signal));
  const deltaCalls = [];
  const app = makeWorkspaceApp({
    cache, projectsList, listPath, loadCalls: [], deltaCalls, statusLog: [],
    onBootstrap: async () => ({events_covered: true, event_cursor: "boot-1", projects: projectsList}),
  });
  app.detail = {
    view: {ticket: "t-1"},
    paths: () => [t1Path],
    clear: () => {},
    load: async () => {
      detailLoadCount += 1;
      if (detailLoadCount === 1) {
        cache.put(listPath, '"list-1"', '{"rows":[]}', 11);
        cache.put(t1Path, '"t1-1"', '{"id":"t-1"}', 12);
        return true;
      }
      await new Promise(resolve => setTimeout(resolve, 15));
      detailHadTag = cache.get(t1Path)?.etag === '"t1-1"';
      releaseDetail();
      return true;
    },
  };
  const workspace = new Workspace(app);
  await workspace.bootstrap(false);
  await detailRefreshed;
  await new Promise(resolve => setTimeout(resolve, 15));
  workspace.stop();

  assert.equal(deltaCalls.length, 1);
  assert.equal(detailHadTag, true, "applyDeltas must preserve detailed entry in keep for concurrent detail.load revalidation");
  assert.equal(cache.get(listPath), null, "list-page cache entry must still be evicted after applyDeltas");
});

function makeDeltaTicket(n, overrides = {}) {
  return {
    id: `t-${n}`, project_id: project, key: `P-${n}`, title: `Ticket ${n}`, revision: "1",
    status_id: "s-q", status_name: "Queued", status_category: "queued", kind: null, readiness: "ready",
    priority: "normal", epic_id: null, triage_id: null, planned_assignee: null, actual_assignee: null,
    tags: [], archived: false, updated_at: "2026-12-16T00:00:00Z", order: String(n), ...overrides,
  };
}

function deltaPageJson(tickets, matched, scoped) {
  return JSON.stringify({
    data: {
      schema_version: 1,
      tickets_page: {
        project_id: project, has_more: false, next_cursor: null,
        facets: {statuses: [], tags: [], epics: [], triages: []},
        units: tickets.map(ticket => ({kind: "ticket", ticket})),
        counts: {scoped: String(scoped), matched: String(matched), categories: [{category: "queued", count: String(scoped)}]},
      },
    },
  });
}

function setupLiveDeltaApp(t) {
  const projectsList = [{id: project, selector, name: "One", tickets_readable: true}];
  const app = new App({...core, decodeChange: text => text}, () => {});
  app.loadIcon = async () => {};
  const t1Path = paths.ticket(project, "t-1");
  const detailJson = JSON.stringify({data: {schema_version: 1, item: {summary: makeDeltaTicket(1, {title: "Patched 1", revision: "2"}), brief: "", acceptance: [], evidence: null}}});
  const calls = [];
  let phase = 1, push = null;
  t.mock.method(globalThis, "fetch", async (url, init = {}) => {
    const path = String(url), inm = init.headers?.["If-None-Match"] ?? null;
    calls.push({path, inm});
    if (path === "/v1/projects") return reply(JSON.stringify({data: {projects: projectsList, has_more: false}}), '"proj-1"');
    if (path === "/v1/events") {
      return new Response(new ReadableStream({
        start(c) {
          push = frame => c.enqueue(new TextEncoder().encode(frame));
          push("event: ready\nid: c-0\ndata: {}\n\n");
          init.signal?.addEventListener("abort", () => { try { c.close(); } catch {} }, {once: true});
        },
      }), {status: 200, headers: {"Content-Type": "text/event-stream"}});
    }
    if (path.includes("ids=t-1")) return reply(deltaPageJson([makeDeltaTicket(1, {title: "Patched 1", revision: "2"})], 1, 2));
    if (path.includes("ids=t-3")) return reply(deltaPageJson([makeDeltaTicket(3, {title: "New 3"})], 1, 3));
    if (path === t1Path) return inm === '"detail-1"' ? notModified('"detail-1"') : reply(detailJson, '"detail-1"');
    const rows = phase === 1 ? [makeDeltaTicket(1), makeDeltaTicket(2)] : [makeDeltaTicket(1, {title: "Patched 1", revision: "2"}), makeDeltaTicket(2), makeDeltaTicket(3, {title: "New 3"})];
    return reply(deltaPageJson(rows, rows.length, rows.length), phase === 1 ? '"list-1"' : '"list-2"');
  });
  app.session = {active: true, bootstrap: async () => ({events_covered: true, event_cursor: "boot-1", projects: projectsList}), protect: async (_s, fn) => fn(), clear: () => {}};
  app.adopt(projectsList, false);
  app.state.surface = "project"; app.state.project = project;
  return {app, calls, t1Path, setPhase: n => { phase = n; }, send: frame => push(frame)};
}

test("CL-694/CL-695 E2E: SSE tickets batch drives MainPane.applyDeltas ?ids= patch, preserves keep, and falls back on entry", {skip}, async t => {
  const {app, calls, t1Path, setPhase, send} = setupLiveDeltaApp(t);
  const listPath = paths.tickets(project, app.state.filters, null);
  const workspace = new Workspace(app);
  try {
    await workspace.bootstrap(true);
    await cachedAuxRead(app.cache, "/v1/projects", signal, {project: null, classes: ["projects"], capability: "projects_read"});
    app.detail.view = {kind: "ticket", project, id: "t-1", title: "P-1"};
    app.detail.paths = () => [t1Path];
    let detailInm = null;
    app.detail.load = async () => {
      await app.reader.json(t1Path, "decodeTicketDetail", {project_id: project, parent_id: "t-1"}, signal);
      detailInm = calls.filter(c => c.path === t1Path).at(-1)?.inm ?? null;
      return true;
    };
    await app.detail.load("passive");
    const listReads = () => calls.filter(c => c.path.includes("/tickets?") && !c.path.includes("ids=")).length;
    const before = listReads();
    send(`event: change\nid: c-1\ndata: ${JSON.stringify({project_id: project, projection: "tickets", tickets: [{id: "t-1", revision: "2"}]})}\n\n`);
    for (let i = 0; i < 40 && workspace.frontier.applied !== "c-1"; i += 1) await new Promise(r => setTimeout(r, 10));
    assert.equal(workspace.frontier.applied, "c-1");
    assert.equal(app.main.page.data.tickets_page.units[0].ticket.title, "Patched 1");
    assert.equal(calls.filter(c => c.path.includes("ids=t-1")).length, 1);
    assert.equal(listReads(), before, "in-place delta skipped full list reload");
    assert.equal(app.cache.get(listPath), null, "evicted stale list cache entry");
    assert.equal(detailInm, '"detail-1"', "preserved detail cache in keep for If-None-Match revalidation");
    assert.equal(app.cache.getAux("/v1/projects")?.etag, '"proj-1"', "preserved /v1/projects aux cache entry");

    setPhase(2);
    send(`event: change\nid: c-2\ndata: ${JSON.stringify({project_id: project, projection: "tickets", tickets: [{id: "t-3", revision: "1"}]})}\n\n`);
    for (let i = 0; i < 40 && workspace.frontier.applied !== "c-2"; i += 1) await new Promise(r => setTimeout(r, 10));
    assert.equal(workspace.frontier.applied, "c-2");
    assert.equal(calls.filter(c => c.path.includes("ids=t-3")).length, 1);
    assert.ok(listReads() > before, "declined membership_entered fell back to passive list reload");
    assert.equal(app.main.page.data.tickets_page.units.length, 3);
  } finally { workspace.stop(); }
});
