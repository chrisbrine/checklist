import assert from "node:assert/strict";
import {test} from "node:test";
import {deleteFacetEntries, rowDeltaPayload} from "./cache.js";
import {LiveFrontier, facetChanged, mergeBatch} from "./live-frontier.js";
import {paths} from "./routes.js";
import {emptyFacets, makeFacets, makeLiveHarness, makeTicket, makeTicketPage, okJson, otherProject, otherSelector, project, selector, skip, ticketSection, ui, waitFor} from "./testing/facets-fixture.js";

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
    const section = ticketSection(path, tickets[0]);
    if (section) return section;
    if (path.includes("/tickets/t-1")) return okJson({schema_version: 1, item: {summary: tickets[0], brief: "", acceptance: [], evidence: null}});
    if (path.includes("ids=t-1")) return okJson(makeTicketPage([makeTicket(1, {title: "Delta 1", revision: "2", triage_id: "tr-1"})].map(ticket => ({kind: "ticket", ticket}))));
    if (path.includes("ids=t-2")) return okJson(makeTicketPage([makeTicket(2, {title: "Entered 2"})].map(ticket => ({kind: "ticket", ticket}))));
    const pageFacets = path.includes("facets=none") ? emptyFacets : facets;
    return okJson(makeTicketPage(tickets.map(ticket => ({kind: "ticket", ticket})), {facets: pageFacets}));
  });
  try {
    await workspace.bootstrap(true);
    await app.detail.show({kind: "ticket", project, id: "t-1", title: "FC-1", row: tickets[0]}, "ticket:t-1");
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic v1"));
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
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic v1"));

    // 3. SSE taxonomy change invalidates #facetCache, omits facets=none, and refreshes toolbar + detail pane.
    calls.length = 0;
    facets = makeFacets("v2");
    send(`event: change\nid: c-3\ndata: ${JSON.stringify({project_id: project, projection: "tickets", projections: ["tickets", "taxonomy"]})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "c-3");
    const taxUrl = calls.find(p => p.includes("/tickets?"));
    assert.ok(taxUrl && !taxUrl.includes("facets=none"), `expected fresh facets read on taxonomy change, got ${taxUrl}`);
    assert.ok(app.main.filterPop.choiceLabels("status").includes("Status v2") && app.main.filterPop.choiceLabels("epic").includes("Epic v2"));
    assert.match(ui.detailBody.textContent, /Epic v2/, "open ticket detail reflects refreshed facet name");

    // 4. SSE epics change clearing the last Epic must not re-merge stale Epic from cache.
    calls.length = 0;
    facets = makeFacets("v3", {withEpic: false});
    send(`event: change\nid: c-4\ndata: ${JSON.stringify({project_id: project, projection: "epics"})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "c-4");
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));
    assert.deepEqual(app.main.page.data.tickets_page.facets.epics, []);
    assert.equal(app.main.filterPop.choiceLabels("epic").includes("Epic v2"), false);

    // 5. SSE triages change refreshes triages without facets=none.
    calls.length = 0;
    facets = makeFacets("v4");
    send(`event: change\nid: c-5\ndata: ${JSON.stringify({project_id: project, projection: "tickets", projections: ["tickets", "triages"]})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "c-5");
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));
    assert.ok(app.main.filterPop.choiceLabels("triage").includes("Triage v4"));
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
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic A1"));

    // 1. SSE reset -> Workspace.bootstrap(true) clears #facetCache and omits facets=none.
    calls.length = 0;
    facetsA = makeFacets("AfterReset");
    send(`event: reset\ndata: {"reason":"restart"}\n\n`);
    await waitFor(() => bootCount() === 2 && app.main.filterPop.choiceLabels("epic").includes("Epic AfterReset"));
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));

    // 2. Workspace.recheck() clears #facetCache and omits facets=none.
    calls.length = 0;
    facetsA = makeFacets("AfterRecheck");
    workspace.recheck();
    await waitFor(() => app.main.filterPop.choiceLabels("epic").includes("Epic AfterRecheck"));
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));

    // 3. In-view filter change keeps cached facets and sends facets=none.
    calls.length = 0;
    await app.filter({...app.state.filters, status: "queued"});
    assert.ok(calls.some(p => p.includes("/tickets?") && p.includes("facets=none")));
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic AfterRecheck"));

    // 4. Tab switch Epics -> Tickets invalidates #facetCache and fetches fresh facets.
    facetsA = makeFacets("AfterTab");
    await app.go({surface: "project", project, tab: "epics"});
    calls.length = 0;
    await app.go({surface: "project", project, tab: "tickets"});
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic AfterTab"));

    // 5. Project switch A -> B -> A invalidates #facetCache and fetches fresh facets.
    facetsA = makeFacets("AfterProject");
    await app.go({surface: "project", project: otherProject, tab: "tickets"});
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic B1"));
    calls.length = 0;
    await app.go({surface: "project", project, tab: "tickets"});
    assert.ok(calls.some(p => p.includes("/tickets?") && !p.includes("facets=none")));
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic AfterProject"));
  } finally { workspace.stop(); }
});

test("CL-694/CL-695 F1: refresh of a long list after facet change or reset updates pageBuckets[0] without re-caching stale facets", {skip}, async t => {
  let facets = makeFacets("ScrollV1");
  const buildPage = (idx, path, projectId) => {
    const units = Array.from({length: 50}, (_, i) => ({kind: "ticket", ticket: makeTicket(idx * 50 + i + 1, {project_id: projectId ?? project})}));
    const pageFacets = idx === 0 && !path.includes("facets=none") ? facets : emptyFacets;
    return makeTicketPage(units, {hasMore: idx < 5, cursor: idx < 5 ? `c${idx + 2}` : null, matched: "300", facets: pageFacets, projectId});
  };
  const {app, workspace, calls, send, bootCount} = makeLiveHarness(t, path => {
    if (!path.includes("/tickets?")) return new Response("", {status: 404});
    const match = path.match(/cursor=c(\d+)/);
    const idx = match ? Number(match[1]) - 1 : 0;
    return okJson(buildPage(idx, path, path.startsWith("/v1/tickets") ? null : project));
  });
  try {
    await workspace.bootstrap(true);
    for (let i = 0; i < 5; i += 1) await app.main.loadMore(true);
    assert.equal(app.main.page.pagesLoaded, 6);

    // 1. A ticket-only passive refresh without a change reads page 0 alone and sends facets=none.
    calls.length = 0;
    send(`event: change\nid: s-1\ndata: ${JSON.stringify({project_id: project, projection: "tickets"})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "s-1");
    assert.equal(calls.length, 1);
    assert.ok(!calls[0].includes("cursor=") && calls[0].includes("facets=none"));
    assert.equal(app.main.page.data.tickets_page.facets.epics[0].name, "Epic ScrollV1");

    // 2. SSE epics change refreshes page 0 without facets=none, updating pageBuckets[0] + cache.
    calls.length = 0;
    facets = makeFacets("ScrollV2");
    send(`event: change\nid: s-2\ndata: ${JSON.stringify({project_id: project, projection: "tickets", projections: ["tickets", "epics"]})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "s-2");
    assert.ok(calls.length <= 2, `${calls.length} pages asked`);
    assert.ok(calls.some(p => !p.includes("cursor=") && !p.includes("facets=none")), "refreshed page 0 with facets");
    assert.equal(app.main.page.pagesLoaded, 6);
    assert.equal(app.main.page.pageBuckets[0].tickets_page.facets.epics[0].name, "Epic ScrollV2");
    assert.equal(app.main.page.data.tickets_page.facets.epics[0].name, "Epic ScrollV2");
    assert.ok(app.main.filterPop.choiceLabels("epic").includes("Epic ScrollV2"));

    // 3. The next ticket-only refresh keeps ScrollV2 (NOT ScrollV1).
    calls.length = 0;
    send(`event: change\nid: s-3\ndata: ${JSON.stringify({project_id: project, projection: "tickets"})}\n\n`);
    await waitFor(() => workspace.frontier.applied === "s-3");
    assert.ok(calls.every(p => p.includes("facets=none")));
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
