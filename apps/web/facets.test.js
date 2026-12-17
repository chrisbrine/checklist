import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {deleteFacetEntries, facetChanged, mergeBatch, rowDeltaPayload} from "./cache.js";
import {LiveFrontier, Workspace} from "./live.js";
import {paths, projectSelector} from "./routes.js";

installDom();
const {App} = await import("./app.js");
const {ui} = await import("./layout.js");
const {core, skip} = await loadWebCore();

const project = "project.facets";
const otherProject = "project.other";
const selector = projectSelector(project);
const otherSelector = projectSelector(otherProject);
const projects = [
  {id: project, selector, name: "Facets", tickets_readable: true},
  {id: otherProject, selector: otherSelector, name: "Other", tickets_readable: true},
];
const jsonHeaders = {"Content-Type": "application/json"};
const emptyFacets = {statuses: [], tags: [], epics: [], triages: []};

const wrap = data => JSON.stringify({data});
const okJson = (data, etag = null) => new Response(wrap(data), {status: 200, headers: etag ? {...jsonHeaders, ETag: etag} : jsonHeaders});
const optionTexts = name => (ui.toolbar.querySelector(`[data-key="filter:${name}"]`)?.querySelectorAll("option") ?? []).map(o => o.textContent);

function makeFacets(label, {withEpic = true, projectId = project} = {}) {
  return {
    statuses: [{id: `st-${label}`, project_id: projectId, name: `Status ${label}`, revision: "1", category: "queued", color: null, sort_order: "1", retired: false}],
    tags: [{id: `tag-${label}`, project_id: projectId, name: `Tag ${label}`, revision: "1", category: null, color: null, sort_order: "1", retired: false}],
    epics: withEpic ? [{id: "ep-1", project_id: projectId, name: `Epic ${label}`}] : [],
    triages: [{id: "tr-1", project_id: projectId, name: `Triage ${label}`}],
  };
}

function makeTicket(n, overrides = {}) {
  return {
    id: `t-${n}`, project_id: project, key: `FC-${n}`, title: `Ticket ${n}`, revision: "1",
    status_id: "st-v1", status_name: "Queued", status_category: "queued", kind: null, readiness: "ready",
    priority: "normal", epic_id: "ep-1", triage_id: null, planned_assignee: null, actual_assignee: null,
    tags: [], archived: false, updated_at: "2026-12-16T00:00:00Z", order: String(n), ...overrides,
  };
}

function makeTicketPage(units, {hasMore = false, cursor = null, matched = null, facets = emptyFacets, projectId = project} = {}) {
  const count = String(matched ?? units.length);
  return {
    schema_version: 1,
    tickets_page: {
      project_id: projectId, has_more: hasMore, next_cursor: cursor, facets, units,
      counts: {scoped: count, matched: count, categories: [{category: "queued", count}]},
    },
  };
}

async function waitFor(check, attempts = 80) {
  for (let i = 0; i < attempts; i += 1) {
    if (check()) return;
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  assert.fail("timed out waiting for live reconciliation");
}

function makeLiveHarness(t, respond) {
  const calls = [];
  let push = null, bootCount = 0;
  t.mock.method(globalThis, "fetch", async (url, init = {}) => {
    const path = String(url);
    calls.push(path);
    if (path === "/v1/projects") return okJson({projects, has_more: false});
    if (path === "/v1/events") {
      return new Response(new ReadableStream({
        start(controller) {
          push = frame => controller.enqueue(new TextEncoder().encode(frame));
          push(`event: ready\nid: r-${bootCount}\ndata: {}\n\n`);
          init.signal?.addEventListener("abort", () => { try { controller.close(); } catch {} }, {once: true});
        },
      }), {status: 200, headers: {"Content-Type": "text/event-stream"}});
    }
    return respond(path, init);
  });
  const app = new App({...core, decodeChange: text => text}, () => {});
  app.loadIcon = async () => {};
  app.session = {
    active: true,
    bootstrap: async () => ({events_covered: true, event_cursor: `boot-${++bootCount}`, projects}),
    protect: async (_signal, fn) => fn(),
    clear: () => {},
  };
  app.adopt(projects, false);
  app.state.surface = "project";
  app.state.project = project;
  const workspace = new Workspace(app);
  return {app, workspace, calls, send: frame => push(frame), bootCount: () => bootCount};
}

test("facetChanged, mergeBatch, deleteFacetEntries and rowDeltaPayload classify facet vs ticket-only changes", () => {
  const oneDelta = new Map([["t-1", "2"]]);
  assert.equal(facetChanged({projection: "taxonomy"}, null), true);
  assert.equal(facetChanged({projection: "tickets", projections: ["tickets", "taxonomy"]}, oneDelta), true);
  assert.equal(facetChanged({projection: "epics"}, new Map()), true);
  assert.equal(facetChanged({projection: "tickets", projections: ["tickets", "triages"]}, new Map()), true);
  assert.equal(facetChanged({projection: "projects"}, null), true);
  assert.equal(facetChanged({projection: "tickets", tickets: [{id: "t-1"}]}, oneDelta), false);
  assert.equal(facetChanged({projection: "tickets", projections: ["tickets", "triages", "epics", "history"]}, oneDelta), false);
  assert.equal(facetChanged({projection: "tickets"}, new Map()), false);

  const frontier = new LiveFrontier();
  const decode = text => JSON.parse(text);
  frontier.receive({type: "change", cursor: "c-1"}, JSON.stringify({project_id: project, projection: "tickets", tickets: [{id: "t-1", revision: "2"}]}), decode);
  frontier.receive({type: "change", cursor: "c-2"}, JSON.stringify({project_id: project, projection: "epics"}), decode);
  const coalesced = frontier.take();
  assert.equal(coalesced.facets.has(selector), true);
  assert.equal(rowDeltaPayload(coalesced, [paths.tickets(project, {}, null)]), null);

  const restored = {all: false, changes: new Map(), facets: new Set(), tickets: new Map(), ticketScopeComplete: new Map()};
  mergeBatch(restored, coalesced);
  assert.equal(restored.facets.has(selector), true);

  const cache = new Map([[project, {a: 1}], [otherProject, {b: 2}], ["__all__", {c: 3}]]);
  deleteFacetEntries(cache, selector);
  assert.deepEqual([...cache.keys()], [otherProject]);
  deleteFacetEntries(cache, null);
  assert.equal(cache.size, 0);
});

test("CL-694/CL-695 F1: SSE taxonomy/epics/triages invalidate facets while pure ticket deltas preserve facets=none", {skip}, async t => {
  let facets = makeFacets("v1");
  let tickets = [makeTicket(1, {title: "Initial 1", triage_id: "tr-1"})];
  const {app, workspace, calls, send} = makeLiveHarness(t, path => {
    if (path.includes("/tickets/t-1")) return okJson({schema_version: 1, item: {summary: tickets[0], brief: "", acceptance: [], evidence: null}});
    if (path.includes("ids=t-1")) return okJson(makeTicketPage([makeTicket(1, {title: "Delta 1", revision: "2", triage_id: "tr-1"})].map(ticket => ({kind: "ticket", ticket}))));
    if (path.includes("ids=t-2")) return okJson(makeTicketPage([makeTicket(2, {title: "Entered 2"})].map(ticket => ({kind: "ticket", ticket}))));
    const pageFacets = path.includes("facets=none") ? emptyFacets : facets;
    return okJson(makeTicketPage(tickets.map(ticket => ({kind: "ticket", ticket})), {facets: pageFacets}));
  });
  try {
    await workspace.bootstrap(true);
    await app.detail.show({kind: "ticket", project, id: "t-1", title: "FC-1", row: tickets[0]}, "ticket:t-1");
    assert.ok(optionTexts("epic").includes("Epic v1"));
    assert.match(ui.detailBody.textContent, /Epic v1/);

    // 1. Pure ticket-only & multi-projection server ticket deltas preserve #facetCache and use ?ids= + facets=none.
    calls.length = 0;
    tickets = [makeTicket(1, {title: "Delta 1", revision: "2", triage_id: "tr-1"})];
    send(`event: change\nid: c-1\ndata: ${JSON.stringify({project_id: project, projection: "tickets", projections: ["tickets", "triages", "epics", "history"], tickets: [{id: "t-1", revision: "2"}]})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "c-1");
    assert.ok(calls.some(p => p.includes("ids=t-1") && p.includes("facets=none")));
    assert.equal(calls.filter(p => p.includes("/tickets?") && !p.includes("ids=")).length, 0);

    // 2. Pure ticket-only SSE fallback (membership_entered) STILL sends facets=none and keeps cached facets.
    calls.length = 0;
    tickets = [...tickets, makeTicket(2, {title: "Entered 2"})];
    send(`event: change\nid: c-2\ndata: ${JSON.stringify({project_id: project, projection: "tickets", tickets: [{id: "t-2", revision: "1"}]})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "c-2");
    const fallbackUrl = calls.find(p => p.includes("/tickets?") && !p.includes("ids="));
    assert.ok(fallbackUrl?.includes("facets=none"), `expected facets=none on ticket-only fallback, got ${fallbackUrl}`);
    assert.ok(optionTexts("epic").includes("Epic v1"));

    // 3. SSE taxonomy change invalidates #facetCache, omits facets=none, and refreshes toolbar + detail pane.
    calls.length = 0;
    facets = makeFacets("v2");
    send(`event: change\nid: c-3\ndata: ${JSON.stringify({project_id: project, projection: "tickets", projections: ["tickets", "taxonomy"]})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "c-3");
    const taxUrl = calls.find(p => p.includes("/tickets?"));
    assert.ok(taxUrl && !taxUrl.includes("facets=none"), `expected fresh facets read on taxonomy change, got ${taxUrl}`);
    assert.ok(optionTexts("status").includes("Status v2") && optionTexts("epic").includes("Epic v2"));
    assert.match(ui.detailBody.textContent, /Epic v2/, "open ticket detail reflects refreshed facet name");

    // 4. SSE epics change clearing the last Epic must not re-merge stale Epic from cache.
    calls.length = 0;
    facets = makeFacets("v3", {withEpic: false});
    send(`event: change\nid: c-4\ndata: ${JSON.stringify({project_id: project, projection: "epics"})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "c-4");
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));
    assert.deepEqual(app.main.page.data.tickets_page.facets.epics, []);
    assert.equal(optionTexts("epic").includes("Epic v2"), false);

    // 5. SSE triages change refreshes triages without facets=none.
    calls.length = 0;
    facets = makeFacets("v4");
    send(`event: change\nid: c-5\ndata: ${JSON.stringify({project_id: project, projection: "tickets", projections: ["tickets", "triages"]})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "c-5");
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));
    assert.ok(optionTexts("triage").includes("Triage v4"));
  } finally { workspace.stop(); }
});

test("CL-694/CL-695 F1: SSE reset, Workspace.recheck(), and tab/project navigation invalidate facets while filters reuse cache", {skip}, async t => {
  let facetsA = makeFacets("A1");
  const facetsB = makeFacets("B1", {projectId: otherProject});
  const {app, workspace, calls, send, bootCount} = makeLiveHarness(t, path => {
    if (path.includes("/epics")) return okJson({schema_version: 1, project_id: project, rows: [], has_more: false, next_cursor: null});
    const isOther = path.includes(otherSelector);
    const activeFacets = path.includes("facets=none") ? emptyFacets : (isOther ? facetsB : facetsA);
    const row = makeTicket(1, {project_id: isOther ? otherProject : project});
    return okJson(makeTicketPage([{kind: "ticket", ticket: row}], {facets: activeFacets, projectId: isOther ? otherProject : project}));
  });
  try {
    await workspace.bootstrap(true);
    assert.ok(optionTexts("epic").includes("Epic A1"));

    // 1. SSE reset -> Workspace.bootstrap(true) clears #facetCache and omits facets=none.
    calls.length = 0;
    facetsA = makeFacets("AfterReset");
    send(`event: reset\ndata: {"reason":"restart"}\n\n`);
    await waitFor(() => bootCount() === 2 && optionTexts("epic").includes("Epic AfterReset"));
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));

    // 2. Workspace.recheck() clears #facetCache and omits facets=none.
    calls.length = 0;
    facetsA = makeFacets("AfterRecheck");
    workspace.recheck();
    await waitFor(() => optionTexts("epic").includes("Epic AfterRecheck"));
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));

    // 3. In-view filter change keeps cached facets and sends facets=none.
    calls.length = 0;
    await app.filter({...app.state.filters, status: "queued"});
    assert.ok(calls.some(p => p.includes("/tickets?") && p.includes("facets=none")));
    assert.ok(optionTexts("epic").includes("Epic AfterRecheck"));

    // 4. Tab switch Epics -> Tickets invalidates #facetCache and fetches fresh facets.
    facetsA = makeFacets("AfterTab");
    await app.go({surface: "project", project, tab: "epics"});
    calls.length = 0;
    await app.go({surface: "project", project, tab: "tickets"});
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));
    assert.ok(optionTexts("epic").includes("Epic AfterTab"));

    // 5. Project switch A -> B -> A invalidates #facetCache and fetches fresh facets.
    facetsA = makeFacets("AfterProject");
    await app.go({surface: "project", project: otherProject, tab: "tickets"});
    assert.ok(optionTexts("epic").includes("Epic B1"));
    calls.length = 0;
    await app.go({surface: "project", project, tab: "tickets"});
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));
    assert.ok(optionTexts("epic").includes("Epic AfterProject"));
  } finally { workspace.stop(); }
});

test("CL-694/CL-695 F1: scrolled viewport refresh after facet change or reset updates pageBuckets[0] without re-caching stale facets", {skip}, async t => {
  let facets = makeFacets("ScrollV1");
  const buildPage = (idx, path, projectId) => {
    const units = Array.from({length: 50}, (_, i) => ({kind: "ticket", ticket: makeTicket(idx * 50 + i + 1, {project_id: projectId ?? project})}));
    const pageFacets = idx === 0 && !path.includes("facets=none") ? facets : emptyFacets;
    return makeTicketPage(units, {hasMore: idx < 5, cursor: idx < 5 ? `c${idx + 2}` : null, matched: "300", facets: pageFacets, projectId});
  };
  const {app, workspace, calls, send, bootCount} = makeLiveHarness(t, path => {
    const match = path.match(/cursor=c(\d+)/);
    const idx = match ? Number(match[1]) - 1 : 0;
    return okJson(buildPage(idx, path, path.startsWith("/v1/tickets") ? null : project));
  });
  try {
    await workspace.bootstrap(true);
    for (let i = 0; i < 5; i += 1) await app.main.loadMore(true);
    assert.equal(app.main.page.pagesLoaded, 6);
    app.main.viewportOverride = {scrollTop: 8300, height: 600, rowHeight: 46, overscan: 6, threshold: 80};

    // 1. Ticket-only scrolled passive refresh skips page 0 and sends facets=none.
    calls.length = 0;
    send(`event: change\nid: s-1\ndata: ${JSON.stringify({project_id: project, projection: "tickets"})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "s-1");
    assert.ok(calls.length >= 1 && calls.length <= 2, `expected 1-2 viewport fetches, got ${calls.length}`);
    assert.ok(calls.every(p => p.includes("cursor=") && p.includes("facets=none")));

    // 2. Scrolled SSE epics change refreshes page 0 without facets=none, updating pageBuckets[0] + cache.
    calls.length = 0;
    facets = makeFacets("ScrollV2");
    send(`event: change\nid: s-2\ndata: ${JSON.stringify({project_id: project, projection: "tickets", projections: ["tickets", "epics"]})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "s-2");
    assert.ok(calls.length >= 2 && calls.length <= 3, `expected page 0 + viewport (2-3 fetches), got ${calls.length}`);
    assert.ok(calls.some(p => !p.includes("cursor=") && !p.includes("facets=none")), "refreshed page 0 with facets");
    assert.equal(app.main.page.pagesLoaded, 6);
    assert.equal(app.main.page.pageBuckets[0].tickets_page.facets.epics[0].name, "Epic ScrollV2");
    assert.equal(app.main.page.data.tickets_page.facets.epics[0].name, "Epic ScrollV2");
    assert.ok(optionTexts("epic").includes("Epic ScrollV2"));

    // 3. Subsequent ticket-only scrolled refresh skips page 0 again and keeps ScrollV2 (NOT ScrollV1).
    calls.length = 0;
    send(`event: change\nid: s-3\ndata: ${JSON.stringify({project_id: project, projection: "tickets"})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "s-3");
    assert.ok(calls.every(p => p.includes("cursor=") && p.includes("facets=none")));
    assert.equal(app.main.page.data.tickets_page.facets.epics[0].name, "Epic ScrollV2");

    // 4. Scrolled SSE reset (Workspace.bootstrap(true)) and Workspace.recheck() refresh page 0 facets too.
    calls.length = 0;
    facets = makeFacets("ScrollV3");
    send(`event: reset\ndata: {"reason":"cursor_expired"}\n\n`);
    await waitFor(() => bootCount() === 2 && app.main.page.data.tickets_page.facets.epics[0]?.name === "Epic ScrollV3");
    assert.ok(calls.some(p => !p.includes("cursor=") && !p.includes("facets=none")));
    assert.equal(app.main.page.pageBuckets[0].tickets_page.facets.epics[0].name, "Epic ScrollV3");

    calls.length = 0;
    facets = makeFacets("ScrollRecheck");
    workspace.recheck();
    await waitFor(() => app.main.page.data.tickets_page.facets.epics[0]?.name === "Epic ScrollRecheck");
    assert.ok(calls.some(p => !p.includes("cursor=") && !p.includes("facets=none")));
    assert.equal(app.main.page.pageBuckets[0].tickets_page.facets.epics[0].name, "Epic ScrollRecheck");

    // 5. All Tickets scrolled past page 1 refreshes page 0 facets on project taxonomy change.
    await app.go({surface: "all"});
    for (let i = 0; i < 5; i += 1) await app.main.loadMore(true);
    calls.length = 0;
    facets = makeFacets("AllScrollV4");
    send(`event: change\nid: s-4\ndata: ${JSON.stringify({project_id: project, projection: "taxonomy"})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "s-4");
    assert.ok(calls.some(p => p.startsWith("/v1/tickets?") && !p.includes("cursor=") && !p.includes("facets=none")));
    assert.equal(app.main.page.pageBuckets[0].tickets_page.facets.epics[0].name, "Epic AllScrollV4");
    assert.equal(app.main.page.data.tickets_page.facets.epics[0].name, "Epic AllScrollV4");
  } finally { workspace.stop(); }
});
