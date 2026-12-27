import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {scopedKey} from "./routes.js";

installDom();
const {HeldListController, RowHeightStore, classifyHeldUpdate, estimateForms, keepScroll, rowFormFor, titleLineCount} = await import("./row-heights.js");
const {activeAttempt, createTicketRow, formatAge, formatFullDate, hasSecondLine, openRowMenu, patchTicketRow, secondLineParts, stripBidi} = await import("./ticket-row.js");
const {summaryText} = await import("./ticket-groups.js");
const {TicketHost} = await import("./ticket-intents.js");
const {captureFocusedRow, deferHeightChangingRows, reattachFocusedRow, reconcilePendingPage, triageShell} = await import("./ticket-stability.js");
const {commitTicketUpdate, ticketSections, triageDisclosureKey} = await import("./tickets-view.js");

const project = "proj-demo";
const digest = "a".repeat(64);
const baseTicket = (n, over = {}) => ({
  id: `task-${n}`, project_id: project, key: `CL-${n}`, title: `Ticket ${n}`, revision: "5",
  status_id: "st-active", status_name: "Active", status_category: "active", kind: "work",
  readiness: "ready", priority: "normal", epic_id: "epic-1", triage_id: null,
  planned_assignee: null, actual_assignee: null, tags: [], archived: false, trashed: false,
  updated_at: "2026-12-26T17:00:00Z", created_at: "2026-12-26T15:00:00Z", order: String(n), ...over,
});

test("rowFormFor and titleLineCount distinguish all five height forms across Latin and Japanese text", () => {
  assert.equal(estimateForms.length, 5);
  assert.equal(rowFormFor(baseTicket(1), false, false), "wide-1");
  assert.equal(rowFormFor(baseTicket(1), true, false), "wide-2");
  assert.equal(rowFormFor(baseTicket(1, {title: "Short title"}), false, true), "narrow-1");
  assert.equal(rowFormFor(baseTicket(1, {title: "Long title that wraps comfortably onto a second line in narrow mode"}), false, true), "narrow-2");
  assert.equal(rowFormFor(baseTicket(1, {title: "日本語の長いチケットタイトルを折り返す"}), false, true), "narrow-2");
  assert.equal(titleLineCount("日本語の長いチケットタイトルを折り返す", true), 2);
  assert.equal(rowFormFor(baseTicket(1), true, true), "narrow-3");
});

test("RowHeightStore virtualizes 1,500 tickets with measured heights and pins focused row offscreen", () => {
  const store = new RowHeightStore();
  const tickets = Array.from({length: 1500}, (_, i) => baseTicket(i + 1, {status_reason: i % 3 === 0 ? "Waiting" : null}));
  const k5 = scopedKey(project, "task-5");
  assert.equal(store.record(k5, 64, 53), 11);
  assert.equal(store.heightOf(tickets[4], true, false), 64);
  const keepKey = `ticket:${scopedKey(project, "task-2")}`;
  const slice = store.virtualSlice(tickets, t => store.heightOf(t, hasSecondLine(t), false), 72, 22000, 700, 8, keepKey);
  assert.equal(slice.virtualized, true);
  assert.ok(slice.end - slice.start < 40, `bounded slice got ${slice.end - slice.start}`);
  assert.ok(slice.topPx > 15000 && slice.bottomPx > 15000);
  assert.equal(slice.pinnedIndex, 1, "focused row outside window stays pinned in document");
});

test("ticketSections virtualizes 1,500 tickets across 30 open Triages and keeps focused row mounted", () => {
  const store = new RowHeightStore();
  const units = [];
  const expanded = new Set();
  for (let g = 0; g < 30; g += 1) {
    const triage = {
      id: `tri-${g}`, project_id: project, key: `CL-T${g + 1}`, name: `Triage ${g + 1}`,
      purpose: "", revision: "1", archived: false, status_state: "mixed", member_count: "40",
      status_counts: [{category: "active", name: "Active", count: "10"}, {category: "queued", name: "Queued", count: "30"}],
      orchestrator: {label: "Painter", provider: "claude", current: true},
    };
    expanded.add(triageDisclosureKey(triage));
    units.push({kind: "triage", triage});
    for (let m = 0; m < 40; m += 1) {
      units.push({kind: "ticket", ticket: baseTicket(g * 40 + m + 1, {triage_id: triage.id, status_category: m < 10 ? "active" : "queued", status_name: m < 10 ? "Active" : "Queued"})});
    }
  }
  for (let k = 1201; k <= 1500; k += 1) units.push({kind: "ticket", ticket: baseTicket(k, {status_category: "queued", status_name: "Queued"})});
  const page = {schema_version: 1, tickets_page: {project_id: project, units, facets: {statuses: [], tags: [], epics: [], triages: []}, counts: {scoped: "1500", matched: "1500", categories: []}, has_more: false, next_cursor: null}};
  const keepKey = `ticket:${scopedKey(project, "task-1")}`;
  const nodes = ticketSections(page, {
    shared: true, selected: null, expanded, group: "status", showProject: false, projectName: () => "Demo",
    heights: store, keepKey, viewport: {scrollTop: 28000, height: 700, rowHeight: 35, overscan: 6, threshold: 80, isNarrow: false},
    onSelect() {}, onToggle() {},
  });
  const mounted = nodes[0].querySelectorAll("BUTTON").filter(b => b.dataset.key?.startsWith("ticket:"));
  assert.ok(mounted.length > 0 && mounted.length < 90, `expected bounded rows for 1500 tickets + 30 open Triages, got ${mounted.length}`);
  assert.ok(mounted.some(b => b.dataset.key === keepKey), "focused row remains mounted when scrolled offscreen");
  assert.equal(nodes[0].getAttribute("aria-rowcount"), "1500");
});

test("HeldListController holds structural/height changes and allows safe in-place DOM patching", async () => {
  const t1 = baseTicket(1, {title: "Original", status_category: "queued", status_name: "Queued"});
  const t2 = baseTicket(2, {title: "Second", status_category: "queued", status_name: "Queued"});
  const prev = [{kind: "ticket", ticket: t1}, {kind: "ticket", ticket: t2}];
  const safeNext = [{kind: "ticket", ticket: {...t1, title: "Renamed", revision: "6"}}, {kind: "ticket", ticket: t2}];
  const clsSafe = classifyHeldUpdate(prev, safeNext, {isNarrow: false, hasSubLine: hasSecondLine});
  assert.equal(clsSafe.hasStructural, false);
  assert.equal(clsSafe.inPlace.get(scopedKey(project, "task-1")).title, "Renamed");

  // Adding a second line changes row height -> must wait behind Show!
  const growNext = [{kind: "ticket", ticket: {...t1, status_reason: "Blocked on review", revision: "7"}}, {kind: "ticket", ticket: t2}];
  const clsGrow = classifyHeldUpdate(prev, growNext, {isNarrow: false, hasSubLine: hasSecondLine});
  assert.equal(clsGrow.hasStructural, true);
  assert.equal(clsGrow.waitingCount, 1);

  const held = new HeldListController();
  let flushed = null;
  held.onFlush(payload => { flushed = payload; });
  held.setReason("focus", true);
  assert.equal(held.isHeld, true);
  assert.equal(held.hold({marker: "new-page"}, 3), true);
  assert.equal(held.hold({marker: "new-page"}, 3), false, "same count does not re-announce");
  assert.equal(held.pendingCount, 3);
  assert.equal(flushed, null);
  held.setReason("focus", false);
  assert.deepEqual(flushed, {marker: "new-page"});
  assert.equal(held.pendingCount, 0);

  // Touch cooldown keeps list held after touchend.
  held.touchStart();
  held.touchEnd();
  assert.equal(held.isHeld, true);
  held.clear();
  assert.equal(held.isHeld, false);
});

test("ticket-row strips bidi marks, orders second line and accessible name, omits IDs/hashes, and patches element in place", async () => {
  const row = baseTicket(101, {
    title: "Fix\u202E login", priority: "urgent", kind: "bug", actual_assignee: "Painter\u200F",
    request_count: "1", waits_for: {id: "task-2", project_id: project, key: "CL-102", title: "Base", status_name: "Active", status_category: "active"},
    waits_count: "2", status_reason: "Waiting on contract", waiting_for_resource: "capture window",
    active_progress: "Halfway", active_progress_truncated: false, entered_at: "2026-12-26T16:40:00Z",
    triage_id: "tri-1", sha256: digest,
  });
  const ctx = {shared: true, group: "status", selected: null, rowFields: {project: false, epic: false, tags: false, source: true}, nowMs: Date.parse("2026-12-26T17:00:00Z"), onSelect() {}};
  const li = createTicketRow(row, ctx, 4);
  const btn = li.querySelectorAll("BUTTON")[0];
  assert.equal(li.getAttribute("aria-rowindex"), "4");
  assert.doesNotMatch(li.textContent, /[\u202E\u200F]/, "bidi marks stripped");
  assert.doesNotMatch(li.textContent, new RegExp(`task-101|${digest}`), "no raw IDs or hashes in row");
  const sub = secondLineParts(row).map(p => p.text);
  assert.deepEqual(sub, ["Needs you", "Waits for CL-102 and 1 more", "Waiting on contract", "Waiting: capture window", "Halfway"]);
  assert.match(btn.getAttribute("aria-label"), /^CL-101, Fix login, Active, Urgent priority, Bug, Assigned to Painter, Needs you.*26 December 2026/);
  assert.equal(formatAge("2026-12-26T16:40:00Z", Date.parse("2026-12-26T17:00:00Z")), "20m");
  assert.equal(formatFullDate("2026-12-26T16:40:00Z"), "26 December 2026");
  assert.equal(stripBidi("a\u2066b\u2069c"), "abc");
  assert.deepEqual(activeAttempt(row), {wait: "capture window", progress: "Halfway"});

  // Normal/Low/None priorities and missing assignees print nothing ("Unassigned" / "Nobody" forbidden).
  const quietRow = createTicketRow(baseTicket(102, {priority: "normal", actual_assignee: null, planned_assignee: null}), ctx, 5);
  assert.doesNotMatch(quietRow.textContent, /Normal|Unassigned|Nobody|No tags/i);

  // Patching in place preserves the exact button DOM instance!
  patchTicketRow(li, {...row, title: "Updated login", status_reason: null}, {...ctx, selected: `ticket:${scopedKey(project, "task-101")}`}, 4);
  assert.equal(li.querySelectorAll("BUTTON")[0], btn, "same button DOM element kept across update");
  assert.equal(btn.getAttribute("aria-current"), "true");
  assert.match(btn.textContent, /Updated login/);

  // Row 62 menu: real TicketHost sends exact CL-913 row_menu with {x,y,width,height} anchor; browser returns Open + Copy key.
  const asked = [];
  const host = new TicketHost({__checklistHost: {version: 1, capabilities: ["row_menu"], request: async (k, p) => { asked.push([k, p]); return {}; }}});
  btn.getBoundingClientRect = () => ({x: 12.5, y: 40, width: 28, height: 24});
  const desktopMenu = openRowMenu(row, btn, {host});
  assert.equal(desktopMenu.mode, "host");
  await Promise.resolve();
  assert.equal(asked[0][0], "row_menu");
  assert.equal(asked[0][1].anchor, JSON.stringify({x: 12.5, y: 40, width: 28, height: 24}));
  const browserMenu = openRowMenu(row, btn, {host: new TicketHost({}), onSelect() {}});
  assert.equal(browserMenu.mode, "browser");
  assert.deepEqual(browserMenu.items.map(i => i.id), ["open", "copy_key"]);
});

function buildHeldHarness(t1, t2, onRender = () => {}) {
  const mkPage = units => ({kind: "tickets", next: null, data: {tickets_page: {project_id: project, units, facets: {statuses: [], tags: [], epics: [], triages: []}, counts: {scoped: "2", matched: "2", categories: []}, has_more: false, next_cursor: null}}});
  const ctx = {shared: true, selected: null, expanded: new Set(), group: "status", showProject: false, projectName: () => "Demo", onSelect() {}, onToggle() {}};
  const initial = mkPage([{kind: "ticket", ticket: t1}, {kind: "ticket", ticket: t2}]);
  const root = ticketSections(initial.data, ctx)[0];
  const held = new HeldListController();
  held.setReason("focus", true);
  const pane = {
    page: initial, next: null, held, heights: new RowHeightStore(), host: new TicketHost({}),
    selection: {active: false, has: () => false}, triageLoads: new Map(), pastTriages: null,
    app: {state: {filters: {group: "status"}, expanded: new Set()}, listContext: () => ctx},
    viewport: () => ({isNarrow: false}), currentRowFields: () => ({}), render: onRender, flushHeld() {},
  };
  return {mkPage, ctx, root, held, pane};
}

test("rework regressions: keepScroll preserves WebKit offset, commitTicketUpdate patches in place, and singular summary", () => {
  // F1: keepScroll pins listEl.minHeight across replacement and restores scrollTop if engine resets it to 0.
  const listEl = {offsetHeight: 80000, style: {minHeight: ""}}, box = {scrollTop: 51070};
  let pinnedDuringRun = "";
  keepScroll(listEl, box, () => { pinnedDuringRun = listEl.style.minHeight; box.scrollTop = 0; }, {scroll: true});
  assert.equal(pinnedDuringRun, "80000px");
  assert.equal(listEl.style.minHeight, "");
  assert.equal(box.scrollTop, 51070);

  // F2: commitTicketUpdate patches safe rows in place without disconnecting buttons and updates .held-slot in place.
  const t1 = baseTicket(1, {title: "Initial 1"}), t2 = baseTicket(2, {title: "Initial 2"});
  let renders = 0;
  const {mkPage, root, pane} = buildHeldHarness(t1, t2, () => { renders += 1; });
  const origBtn = root.querySelectorAll("BUTTON").find(b => b.dataset.key?.startsWith("ticket:"));
  commitTicketUpdate(pane, mkPage([{kind: "ticket", ticket: {...t1, title: "Patched 1"}}, {kind: "ticket", ticket: {...t2, status_reason: "New second line"}}]), "passive", root, () => {});
  assert.equal(renders, 0, "no full re-render while held");
  assert.equal(root.querySelectorAll("BUTTON").find(b => b.dataset.key?.startsWith("ticket:")), origBtn, "button identity preserved");
  assert.match(origBtn.textContent, /Patched 1/);
  assert.match(root.querySelectorAll("DIV").find(d => d.classes.has("held-slot")).textContent, /1 change.*Show/);

  // Advice 1: Singular "1 ticket" vs plural "3 tickets".
  assert.equal(summaryText({counts: {scoped: "1", matched: "1"}, has_more: false}, 1), "1 ticket");
  assert.equal(summaryText({counts: {scoped: "3", matched: "3"}, has_more: false}, 3), "3 tickets");
});

test("rework #2 regressions: stale Show cancellation, delta reconciliation, live wrap deferral, and focused node identity", () => {
  const t1 = baseTicket(1, {title: "Mixed update", revision: "1"}), t2 = baseTicket(2, {title: "Row 2", active_progress: "Old progress", active_progress_truncated: false, revision: "1"});
  const {mkPage, ctx, root, held, pane} = buildHeldHarness(t1, t2);
  let flushed = null;
  held.onFlush(p => { flushed = p; });
  // R2-1a: Structural removal held -> newer full refresh restores progress & updates title -> cancels stale Show!
  commitTicketUpdate(pane, mkPage([{kind: "ticket", ticket: t1}, {kind: "ticket", ticket: {...t2, active_progress: null, revision: "2"}}]), "passive", root, () => {}, false);
  assert.equal(held.hasPending, true);
  commitTicketUpdate(pane, mkPage([{kind: "ticket", ticket: {...t1, title: "Newest update", revision: "3"}}, {kind: "ticket", ticket: {...t2, active_progress: "Restored progress", revision: "3"}}]), "passive", root, () => {}, false);
  assert.equal(held.hasPending, false, "newer safe full refresh drops stale pending page");
  assert.equal(root.querySelectorAll("DIV").find(d => d.classes.has("held-slot")).textContent, "");
  held.setReason("focus", false);
  assert.equal(flushed, null, "releasing hold never rolls back to stale pending page");

  // R2-1b: reconcilePendingPage forward-merges newer delta revisions into pending page.
  const stalePending = mkPage([{kind: "ticket", ticket: t1}, {kind: "ticket", ticket: {...t2, active_progress: null, revision: "4"}}]);
  const deltaNewer = mkPage([{kind: "ticket", ticket: {...t1, title: "Delta newer", revision: "5"}}, {kind: "ticket", ticket: t2}]);
  const merged = reconcilePendingPage(stalePending, deltaNewer);
  assert.equal(merged.data.tickets_page.units[0].ticket.title, "Delta newer");
  assert.equal(merged.data.tickets_page.units[1].ticket.revision, "4", "older revision never overwrites newer pending revision");

  // R2-2: deferHeightChangingRows defers a narrow title whose measured DOM height grows (>= 0.5 px).
  const fakeLi = {dataset: {ticketKey: scopedKey(project, "task-1")}, getBoundingClientRect: () => ({width: 280, height: 51})};
  const cls = {inPlace: new Map([[scopedKey(project, "task-1"), {...t1, title: "Wide WWWWW WWWWW WWWWW W"}]]), waitingCount: 0, hasStructural: false};
  const listMock = {querySelector: () => ({getBoundingClientRect: () => ({width: 280}), append() {}}), querySelectorAll: () => [fakeLi]};
  deferHeightChangingRows(listMock, cls, ctx, () => ({getBoundingClientRect: () => ({width: 280, height: 71.25}), remove() {}}));
  assert.equal(cls.inPlace.size, 0);
  assert.equal(cls.waitingCount, 1);
  assert.equal(cls.hasStructural, true);

  // R2-4b: captureFocusedRow + reattachFocusedRow preserves exact focused <li> and <button> DOM nodes.
  const listEl = document.getElementById("list");
  listEl.replaceChildren(root);
  const origBtn = root.querySelectorAll("BUTTON").find(b => b.dataset.key?.startsWith("ticket:"));
  origBtn.focus();
  captureFocusedRow(pane, listEl, "scroll");
  listEl.replaceChildren(ticketSections(mkPage([{kind: "ticket", ticket: t1}, {kind: "ticket", ticket: t2}]).data, ctx)[0]);
  reattachFocusedRow(pane, listEl);
  assert.equal(listEl.querySelectorAll("BUTTON").find(b => b.dataset.key === origBtn.dataset.key), origBtn);
  assert.equal(document.activeElement, origBtn);
});

test("only detached Triage shells without visible or pinned tickets are reused", () => {
  const ctx = {shared: true, app: {}, triageLoads: new Map()}, entry = {};
  const render = (overrides = {}) => triageShell(entry, ctx, "Pass", true, [{
    range: {start: 0, end: 0, pinnedIndex: -1, bottomPx: 1600, topPx: 0, ...overrides},
  }], () => ({isConnected: false}));
  const first = render(), second = render();
  assert.notEqual(first, second);
  assert.equal(render(), first);
  second.isConnected = true;
  assert.notEqual(render(), second);
  assert.notEqual(render({pinnedIndex: 0}), first);
  assert.notEqual(render({end: 1}), first);
  ctx.triageLoads.set("triage", {status: "loading"});
  assert.notEqual(render(), first);
  ctx.triageLoads.clear();
  assert.notEqual(render({bottomPx: 1700}), first);
});
