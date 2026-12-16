import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {cacheable, paths, projectSelector, scopedKey} from "./routes.js";
import {ticketSections, virtualRange} from "./tickets-view.js";

installDom();
const {App} = await import("./app.js");
const {applyTicketDeltas, mergeFacets, visiblePageIndices} = await import("./loader.js");
const {ui} = await import("./layout.js");
const {core, skip} = await loadWebCore();

const project = "project-large";
const projects = [{id: project, selector: projectSelector(project), name: "Large", tickets_readable: true}];
const wrap = data => JSON.stringify({data});
const emptyFacets = {statuses: [], tags: [], epics: [], triages: []};
const fullFacets = {
  statuses: [{id: "s-active", project_id: project, name: "In Progress", revision: "1", category: "active", color: null, sort_order: "1", retired: false}],
  tags: [{id: "tag-1", project_id: project, name: "perf", revision: "1", category: null, color: null, sort_order: "1", retired: false}],
  epics: [{id: "epic-1", project_id: project, name: "Scale"}],
  triages: [{id: "tri-1", project_id: project, name: "Pass 30"}],
};

function makeTicket(index, overrides = {}) {
  return {
    id: `t-${index}`, project_id: project, key: `LG-${index}`, title: `Ticket ${index}`,
    revision: "1", status_id: "s-queued", status_name: "Queued", status_category: "queued",
    kind: null, readiness: "ready", priority: "normal", epic_id: null, triage_id: null,
    planned_assignee: null, actual_assignee: null, tags: [], archived: false,
    updated_at: "2026-12-16T00:00:00Z", order: String(index), ...overrides,
  };
}

function makePage(units, {hasMore = false, cursor = null, matched = "1000", scoped = "1000", facets = fullFacets} = {}) {
  return {
    schema_version: 1,
    tickets_page: {
      project_id: project, has_more: hasMore, next_cursor: cursor, facets, units,
      counts: {scoped, matched, categories: [{category: "queued", count: scoped}]},
    },
  };
}

function countByClass(nodes, cls) {
  let count = 0;
  const walk = node => {
    if (!node || typeof node !== "object") return;
    if (node.classes?.has(cls) || String(node.className ?? "").split(/\s+/).includes(cls)) count += 1;
    for (const child of node.childNodes ?? node.children ?? []) walk(child);
  };
  for (const node of nodes) walk(node);
  return count;
}

test("virtualRange and ticketSections bound DOM row count to viewport on 1,000-ticket boards", () => {
  const units = Array.from({length: 1000}, (_, idx) => ({kind: "ticket", ticket: makeTicket(idx + 1)}));
  const page = makePage(units);
  const ctx = {
    group: "status", statusFilter: "all", selected: null, showProject: false,
    expanded: new Set(), projectName: () => "Large", onSelect: () => {}, onToggle: () => {},
    viewport: {scrollTop: 0, height: 600, rowHeight: 46, overscan: 8, threshold: 80},
  };
  const topNodes = ticketSections(page, ctx);
  const renderedTop = countByClass(topNodes, "ticket");
  assert.ok(renderedTop > 0 && renderedTop <= 40, `expected bounded DOM rows at top, got ${renderedTop}`);
  assert.ok(countByClass(topNodes, "virtual-spacer") >= 1, "expected bottom spacer at top");

  const midNodes = ticketSections(page, {...ctx, viewport: {...ctx.viewport, scrollTop: 23000}});
  const renderedMid = countByClass(midNodes, "ticket");
  assert.ok(renderedMid > 0 && renderedMid <= 40, `expected bounded DOM rows at mid-scroll, got ${renderedMid}`);
  assert.equal(countByClass(midNodes, "virtual-spacer"), 2, "expected both top and bottom spacers mid-scroll");

  const r = virtualRange(1000, 72, 23000, 600, 46, 8);
  assert.equal(r.virtualized, true);
  assert.ok(r.start > 450 && r.end < 560);
  assert.equal(r.topPx, r.start * 46);
  assert.equal(r.bottomPx, (1000 - r.end) * 46);
});

test("delta routes are non-cacheable and visiblePageIndices restricts passive refresh to viewport pages", () => {
  const deltaPath = paths.ticketDelta(project, ["t-1", "t-2"], {group: "status", order: "manual"});
  assert.match(deltaPath, /ids=t-1%2Ct-2/);
  assert.match(deltaPath, /facets=none/);
  assert.equal(cacheable(deltaPath), false);

  const sizes = Array(10).fill(50);
  const mid = visiblePageIndices(sizes, 10000, 700, 46, 8);
  assert.ok(mid.length >= 1 && mid.length <= 3, `expected 1-3 viewport pages, got ${mid}`);
  assert.ok(mid.every(idx => idx >= 3 && idx <= 6), `expected middle pages around row 217, got ${mid}`);
});

function makeApp(extraFilters = null) {
  const app = new App(core, () => {});
  app.loadIcon = async () => {};
  app.adopt(projects, false);
  app.state.surface = "project";
  app.state.project = project;
  if (extraFilters) app.state.filters = {...app.state.filters, ...extraFilters};
  return app;
}

test("viewport-only passive refresh avoids cascading 1..k reloads and preserves cached facets", {skip}, async t => {
  const app = makeApp();

  const pages = Array.from({length: 6}, (_, p) => {
    const units = Array.from({length: 50}, (_, i) => ({kind: "ticket", ticket: makeTicket(p * 50 + i + 1)}));
    return makePage(units, {
      hasMore: p < 5,
      cursor: p < 5 ? `c${p + 2}` : null,
      matched: "300",
      scoped: "300",
      facets: p === 0 ? fullFacets : emptyFacets,
    });
  });

  const fetched = [];
  t.mock.method(globalThis, "fetch", async path => {
    fetched.push(path);
    const match = String(path).match(/cursor=c(\d+)/);
    const idx = match ? Number(match[1]) - 1 : 0;
    return new Response(wrap(pages[idx]), {status: 200, headers: {"Content-Type": "application/json"}});
  });

  await app.main.load("enter");
  for (let i = 0; i < 5; i += 1) await app.main.loadMore(true);
  assert.equal(app.main.page.pagesLoaded, 6);
  assert.equal(app.main.page.data.tickets_page.units.length, 300);
  assert.equal(app.main.page.data.tickets_page.facets.epics.length, 1, "continuation pages kept page-1 facets");

  // Scroll to page 4 (row ~180) and trigger passive refresh: only viewport pages should be fetched, NOT all 6.
  app.main.viewportOverride = {scrollTop: 8300, height: 600, rowHeight: 46, overscan: 6, threshold: 80};
  fetched.length = 0;
  await app.main.load("passive");
  assert.ok(fetched.length >= 1 && fetched.length <= 2, `expected viewport-only refresh (1-2 fetches), got ${fetched.length}`);
  assert.ok(fetched.every(url => url.includes("facets=none")), "cached facets requested facets=none");
  assert.equal(app.main.page.pagesLoaded, 6, "retained all 6 loaded pages");
  assert.equal(app.main.page.data.tickets_page.facets.epics.length, 1, "preserved cached facets across facets=none refresh");
  assert.ok((ui.list.childNodes ?? []).length > 0);
});

test("applyTicketDelta patches rows in place via ?ids=, handles filter exits, and signals fallback on order/entry changes", {skip}, async t => {
  const app = makeApp({status: "queued"});

  const t1 = makeTicket(1, {title: "Initial 1"});
  const t2 = makeTicket(2, {title: "Initial 2"});
  const initial = makePage([{kind: "ticket", ticket: t1}, {kind: "ticket", ticket: t2}], {matched: "2", scoped: "5"});

  let deltaPayload = null;
  const calls = [];
  t.mock.method(globalThis, "fetch", async path => {
    calls.push(path);
    if (String(path).includes("ids=")) {
      return new Response(wrap(deltaPayload), {status: 200, headers: {"Content-Type": "application/json"}});
    }
    return new Response(wrap(initial), {status: 200, headers: {"Content-Type": "application/json"}});
  });

  await app.main.load("enter");
  calls.length = 0;

  // 1. In-place title update on filtered view -> applied without full list reload!
  deltaPayload = makePage([{kind: "ticket", ticket: makeTicket(1, {title: "Updated 1", revision: "2"})}], {matched: "1", scoped: "5", facets: emptyFacets});
  const ok1 = await app.main.applyTicketDelta(project, [{id: "t-1", revision: "2"}], new AbortController().signal);
  assert.equal(ok1, true);
  assert.equal(calls.length, 1);
  assert.match(calls[0], /ids=t-1/);
  assert.equal(app.main.page.data.tickets_page.units[0].ticket.title, "Updated 1");

  // 2. Ticket leaves filtered view (moved to active while status=queued) -> removed in place!
  deltaPayload = makePage([{kind: "ticket", ticket: makeTicket(2, {status_category: "active", status_name: "Active"})}], {matched: "1", scoped: "5", facets: emptyFacets});
  const ok2 = await app.main.applyTicketDelta(project, [{id: "t-2"}], new AbortController().signal);
  assert.equal(ok2, true);
  assert.equal(app.main.page.data.tickets_page.units.length, 1);
  assert.equal(app.main.page.data.tickets_page.counts.matched, "1");

  // 3. Unloaded ticket that does NOT match filter -> no-op!
  deltaPayload = makePage([{kind: "ticket", ticket: makeTicket(99, {status_category: "active", status_name: "Active"})}], {matched: "1", scoped: "5", facets: emptyFacets});
  assert.equal(await app.main.applyTicketDelta(project, [{id: "t-99"}], new AbortController().signal), true);

  // 4. Unloaded ticket that DOES match filter -> returns false (membership_entered) to trigger viewport refresh!
  deltaPayload = makePage([{kind: "ticket", ticket: makeTicket(100, {status_category: "queued"})}], {matched: "1", scoped: "6", facets: emptyFacets});
  assert.equal(await app.main.applyTicketDelta(project, [{id: "t-100"}], new AbortController().signal), false);

  // 5. Sort order change on existing ticket -> returns false (order_or_group_changed)!
  const res = applyTicketDeltas(
    app.main.page.data,
    makePage([{kind: "ticket", ticket: makeTicket(1, {order: "999"})}], {matched: "1", scoped: "5", facets: emptyFacets}),
    [scopedKey(project, "t-1")],
    app.state.filters,
  );
  assert.deepEqual(res, {applied: false, reason: "order_or_group_changed"});
  assert.deepEqual(mergeFacets(fullFacets, emptyFacets).epics, fullFacets.epics);
});
