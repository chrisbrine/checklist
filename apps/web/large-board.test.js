import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {cacheable, paths, projectSelector, scopedKey} from "./routes.js";
import {estimateTriageHeight, ticketSections, triageDisclosureKey, virtualRange} from "./tickets-view.js";

installDom();
const {App} = await import("./app.js");
const {
  appendPageBucket, applyTicketDeltas, fetchLoadedPages, makePage: makeLoaderPage,
  mergeFacets, patchPageBuckets, ticketMatchesFilters,
} = await import("./loader.js");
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

test("a continuation preserves first ticket order, latest Triage and facets across all loaded pages", async () => {
  const tri = name => ({kind: "triage", triage: {id: "tri-1", project_id: project, name}});
  const row = id => ({kind: "ticket", ticket: makeTicket(id)});
  const p1 = makePage([tri("old"), row(1)], {hasMore: true, cursor: "p2"});
  const p2 = makePage([row(2), row(1)], {hasMore: true, cursor: "p3", facets: emptyFacets});
  const p3 = makePage([tri("new"), row(3)], {facets: emptyFacets});
  const current = {kind: "tickets", build: c => c ?? "/list"};
  const page = appendPageBucket(makeLoaderPage("tickets", p1, 1, ["/list"]), "tickets", "p2", "p2", p2);
  const reader = {async page(_build, cursor) { assert.equal(cursor, "p3"); return {data: p3}; }};
  const loaded = await fetchLoadedPages(reader, current, page, new AbortController().signal, true);
  assert.deepEqual(loaded.data.tickets_page.units, [tri("new"), row(1), row(2), row(3)]);
  assert.deepEqual(loaded.data.tickets_page.facets, fullFacets);
  assert.deepEqual(loaded.pageBuckets, [p1, p2, p3]);
  assert.equal(loaded.next, null);
});

test("delta routes are non-cacheable", () => {
  const deltaPath = paths.ticketDelta(project, ["t-1", "t-2"], {group: "status", order: "manual"});
  assert.match(deltaPath, /ids=t-1%2Ct-2/);
  assert.match(deltaPath, /facets=none/);
  assert.equal(cacheable(deltaPath), false);
});

function makeApp(extraFilters = null) {
  const app = new App(core, () => {});
  app.loadIcon = async () => {};
  app.adopt(projects, false);
  Object.assign(app.state, {surface: "project", project});
  if (extraFilters) app.state.filters = {...app.state.filters, ...extraFilters};
  return app;
}

test("a passive refresh without a change reads one page and preserves cached facets", {skip}, async t => {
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

  // The first page leads to the known cursor, so the other five are current.
  app.main.viewportOverride = {scrollTop: 8300, height: 600, rowHeight: 46, overscan: 6, threshold: 80};
  fetched.length = 0;
  await app.main.load("passive");
  assert.equal(fetched.length, 1);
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

  // 4. Unloaded ticket that DOES match filter -> returns false (membership_entered) to trigger a list refresh!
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

test("narrow viewport uses window scroll instead of pinned #main scrollTop=0 and avoids scroll focus theft", () => {
  const app = makeApp();
  const mainEl = document.getElementById("main");
  const prevScrollY = window.scrollY, prevInnerHeight = window.innerHeight;
  try {
    // Narrow (< 1100px): #main is unclipped (scrollHeight === clientHeight, scrollTop === 0), window scrolls.
    Object.assign(mainEl, {scrollTop: 0, scrollHeight: 5000, clientHeight: 5000});
    window.scrollY = 2300;
    window.innerHeight = 600;
    const narrowVp = app.main.viewport();
    assert.equal(narrowVp.scrollTop, 2300);
    assert.equal(narrowVp.height, 600);

    // Wide (>= 1100px): #main scrolls independently (scrollHeight > clientHeight).
    Object.assign(mainEl, {scrollTop: 1800, scrollHeight: 46000, clientHeight: 700});
    const wideVp = app.main.viewport();
    assert.equal(wideVp.scrollTop, 1800);
    assert.equal(wideVp.height, 700);

    // Scroll-only virtual render must NOT steal focus or announce "no longer listed" when focused row scrolls offscreen.
    const units = Array.from({length: 200}, (_, idx) => ({kind: "ticket", ticket: makeTicket(idx + 1)}));
    app.main.page = makeLoaderPage("tickets", makePage(units, {matched: "200", scoped: "200"}), 1, ["/v1/tickets"]);
    Object.assign(mainEl, {scrollTop: 0, scrollHeight: 9200, clientHeight: 600});
    app.main.render("enter");
    const row2 = ui.list.querySelector(`[data-key="ticket:${scopedKey(project, "t-2")}"]`);
    assert.ok(row2, "t-2 should be mounted at scrollTop=0");
    row2.focus();
    ui.announcer.textContent = "";

    // Scroll far away so t-2/t-3 leave the virtual window: t-3 unmounts while focused t-2 stays pinned offscreen.
    mainEl.scrollTop = 6000;
    app.main.render("scroll");
    const pinnedRow2 = ui.list.querySelector(`[data-key="ticket:${scopedKey(project, "t-2")}"]`);
    assert.equal(ui.announcer.textContent, "");
    assert.equal(ui.list.querySelector(`[data-key="ticket:${scopedKey(project, "t-3")}"]`), null);
    assert.ok(pinnedRow2 === row2 && pinnedRow2.isConnected && document.activeElement === row2, "same connected button stays focused");

    // Verify genuine passive removal still announces (proves fake-dom [data-key] focus tracking is live).
    const visibleBtn = ui.list.querySelectorAll("[data-key]").find(node => node.dataset.key.startsWith("ticket:"));
    assert.ok(visibleBtn, "a visible ticket button should be mounted after scroll");
    visibleBtn.focus();
    const removedKey = visibleBtn.dataset.key;
    app.main.page = makeLoaderPage("tickets", makePage([], {matched: "0", scoped: "0"}), 1, ["/v1/tickets"]);
    app.main.render("passive");
    assert.match(ui.announcer.textContent, /no longer listed/);
    assert.notEqual(document.activeElement?.dataset?.key, removedKey);
  } finally {
    window.scrollY = prevScrollY;
    window.innerHeight = prevInnerHeight;
    delete mainEl.scrollTop; delete mainEl.scrollHeight; delete mainEl.clientHeight;
  }
});

test("expanded Triage heights offset ordinary sections accurately during virtualization", () => {
  const triage = {id: "tri-1", project_id: project, key: "LG-T1", name: "Big Triage", member_count: "40", status_state: "mixed"};
  const members = Array.from({length: 40}, (_, i) => ({
    kind: "ticket",
    ticket: makeTicket(i + 1, {triage_id: "tri-1", status_category: i < 20 ? "active" : "queued", status_name: i < 20 ? "Active" : "Queued"}),
  }));
  const ordinary = Array.from({length: 120}, (_, i) => ({kind: "ticket", ticket: makeTicket(100 + i + 1)}));
  const page = makePage([{kind: "triage", triage}, ...members, ...ordinary], {matched: "160", scoped: "160"});
  const expandedKey = triageDisclosureKey(triage);
  const ctx = {
    group: "status", statusFilter: "all", selected: null, showProject: false,
    expanded: new Set([expandedKey]), projectName: () => "Large", onSelect: () => {}, onToggle: () => {},
    viewport: {scrollTop: 2000, height: 600, rowHeight: 46, overscan: 4, threshold: 80},
  };
  const nodes = ticketSections(page, ctx);
  const ordinarySection = nodes.find(node => node.dataset?.section === "queued");
  assert.ok(ordinarySection, "ordinary queued section should render");
  const listEl = ordinarySection.querySelector("ul");
  assert.equal(listEl.dataset.windowStart, "0", "first ordinary row must stay mounted right below an expanded 40-member Triage");
  const entry = {triage, statusGroups: [{tickets: members.slice(0, 20)}, {tickets: members.slice(20)}]};
  assert.ok(estimateTriageHeight(entry, ctx, 46) > 1900);
  assert.equal(estimateTriageHeight(entry, {...ctx, expanded: new Set()}, 46), 56);
});

test("loader filter semantics, multi-bucket delta patching, and stale trailing bucket truncation", async () => {
  // 1. ticketMatchesFilters matches server semantics for ready, queued, draft, active, and assignee fallback.
  const readyQueued = makeTicket(1, {status_category: "queued", readiness: "ready"});
  const draftServer = makeTicket(2, {status_category: "draft", readiness: "draft"});
  const draftActive = makeTicket(3, {status_id: "active", status_category: "active", readiness: "draft"});
  const triageMember = makeTicket(4, {triage_id: "tri-1", status_category: "queued", status_name: "Queued"});
  assert.equal(ticketMatchesFilters(readyQueued, {status: "ready", archived: false}), true);
  assert.equal(ticketMatchesFilters(draftServer, {status: "ready", archived: false}), false);
  assert.equal(ticketMatchesFilters(draftServer, {status: "queued", archived: false}), true);
  assert.equal(ticketMatchesFilters(draftActive, {status: "draft", archived: false}), true);
  assert.equal(ticketMatchesFilters(makeTicket(5, {status_id: "active", status_category: "queued"}), {status: "active", archived: false}), false);
  assert.equal(ticketMatchesFilters(readyQueued, {epic: "none", triage: "none", archived: false}), true);
  assert.equal(ticketMatchesFilters(triageMember, {triage: "none", archived: false}), false);

  const single = makePage([{kind: "ticket", ticket: triageMember}], {matched: "1", scoped: "1"});
  assert.equal(applyTicketDeltas(single, single, [scopedKey(project, "t-4")], {assignee: "session-42", archived: false}).applied, false);
  const movedMember = makePage([{kind: "ticket", ticket: makeTicket(4, {triage_id: "tri-1", status_category: "active", status_name: "Active"})}], {matched: "1", scoped: "1"});
  assert.equal(applyTicketDeltas(single, movedMember, [scopedKey(project, "t-4")], {group: "none", order: "manual", archived: false}).applied, false);
  const exitedMember = makePage([{kind: "ticket", ticket: makeTicket(4, {triage_id: "tri-1", archived: true})}], {matched: "0", scoped: "0"});
  assert.equal(applyTicketDeltas(single, exitedMember, [scopedKey(project, "t-4")], {group: "none", order: "manual", archived: false}).applied, false);

  // 2. patchPageBuckets patches multi-bucket coalesced deltas without spurious membership_entered.
  const b0 = makePage([{kind: "ticket", ticket: makeTicket(1, {title: "Old 1"})}], {hasMore: true, cursor: "c2", matched: "2", scoped: "2"});
  const b1 = makePage([{kind: "ticket", ticket: makeTicket(2, {title: "Old 2"})}], {hasMore: false, cursor: null, matched: "2", scoped: "2"});
  const acc = appendPageBucket(makeLoaderPage("tickets", b0, 1, ["/p1"], {pageCursors: [null], pageBuckets: [b0]}), "tickets", "/p2", "c2", b1);
  const delta = makePage([
    {kind: "ticket", ticket: makeTicket(1, {title: "New 1"})},
    {kind: "ticket", ticket: makeTicket(2, {title: "New 2"})},
  ], {matched: "2", scoped: "2", facets: emptyFacets});
  const patched = patchPageBuckets(acc, delta, [scopedKey(project, "t-1"), scopedKey(project, "t-2")], {status: "all", group: "status", order: "manual", archived: false});
  assert.ok(patched, "coalesced multi-bucket delta should apply");
  assert.deepEqual(patched.data.tickets_page.units.map(u => u.ticket.title), ["New 1", "New 2"]);
  assert.equal(patched.pageBuckets[0].tickets_page.units[0].ticket.title, "New 1");
  assert.equal(patched.pageBuckets[1].tickets_page.units[0].ticket.title, "New 2");

  // 3. fetchLoadedPages drops the loaded pages after the end of a shorter list.
  const b2 = makePage([{kind: "ticket", ticket: makeTicket(3, {title: "Old 3"})}], {hasMore: false, cursor: null, matched: "3", scoped: "3"});
  const b1More = makePage([{kind: "ticket", ticket: makeTicket(2, {title: "Old 2"})}], {hasMore: true, cursor: "c3", matched: "3", scoped: "3"});
  const threePages = appendPageBucket(
    appendPageBucket(makeLoaderPage("tickets", b0, 1, ["/p1"], {pageCursors: [null], pageBuckets: [b0]}), "tickets", "/p2", "c2", b1More),
    "tickets", "/p3", "c3", b2,
  );
  const current = {kind: "tickets", build: c => c ? `/p?c=${c}` : "/p", decoder: "decodeRichTickets", scope: {project_id: project}};
  const shrunkReader = {
    async page() {
      return {data: makePage([{kind: "ticket", ticket: makeTicket(1, {title: "Only Remaining"})}], {hasMore: false, cursor: null, matched: "1", scoped: "1"}), reset: false};
    },
  };
  const afterShrink = await fetchLoadedPages(shrunkReader, current, threePages, new AbortController().signal);
  assert.equal(afterShrink.pagesLoaded, 1);
  assert.equal(afterShrink.next, null);
  assert.deepEqual(afterShrink.data.tickets_page.units.map(u => u.ticket.title), ["Only Remaining"]);

  const shifted = [{hasMore: true, cursor: "c2-v2"}, {hasMore: false, cursor: null}];
  const shiftedReader = {
    async page(_build, cursor) {
      const at = cursor ? 1 : 0;
      return {data: makePage([{kind: "ticket", ticket: makeTicket(at + 1, {title: `Shifted ${at + 1}`})}], {...shifted[at], matched: "2", scoped: "2"}), reset: false};
    },
  };
  const afterShift = await fetchLoadedPages(shiftedReader, current, threePages, new AbortController().signal);
  assert.equal(afterShift.next, null);
  assert.equal(afterShift.pageBuckets.length, 2, "the page after the shorter list is gone");
  assert.deepEqual(afterShift.data.tickets_page.units.map(u => u.ticket.title), ["Shifted 1", "Shifted 2"]);
});

test("buildDeltaCounts guards cross-project All Tickets totals from single-project delta counts", () => {
  const otherProject = "project-other";
  const allCounts = {
    scoped: "25", matched: "25",
    categories: [{category: "queued", count: "20"}, {category: "active", count: "5"}],
  };
  const allPage = {
    schema_version: 1,
    tickets_page: {
      project_id: null, has_more: false, next_cursor: null, facets: fullFacets,
      units: [
        {kind: "ticket", ticket: makeTicket(1, {title: "Old 1"})},
        {kind: "ticket", ticket: makeTicket(2, {project_id: otherProject, key: "OT-2", title: "Other"})},
      ],
      counts: allCounts,
    },
  };
  const singleDelta = makePage(
    [{kind: "ticket", ticket: makeTicket(1, {title: "Updated 1", revision: "2"})}],
    {matched: "1", scoped: "2", facets: emptyFacets},
  );
  const filters = {status: "queued", group: "status", order: "manual", archived: false};
  const patched = applyTicketDeltas(allPage, singleDelta, [scopedKey(project, "t-1")], filters, {crossProject: true});
  assert.equal(patched.applied, true);
  assert.equal(patched.data.tickets_page.units[0].ticket.title, "Updated 1");
  assert.deepEqual(patched.data.tickets_page.counts, allCounts, "single-project delta must not overwrite All Tickets scoped/categories");

  const exitedDelta = makePage(
    [{kind: "ticket", ticket: makeTicket(1, {status_category: "active", status_name: "Active"})}],
    {matched: "1", scoped: "2", facets: emptyFacets},
  );
  const afterExit = applyTicketDeltas(allPage, exitedDelta, [scopedKey(project, "t-1")], filters);
  assert.equal(afterExit.applied, true);
  assert.equal(afterExit.data.tickets_page.counts.matched, "24");
  assert.equal(afterExit.data.tickets_page.counts.scoped, "25", "inferred cross-project mismatch preserves multi-project scoped");
  assert.deepEqual(afterExit.data.tickets_page.counts.categories, allCounts.categories, "preserves multi-project categories");
});
