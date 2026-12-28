import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {ReadRefused} from "./read.js";
import {scopedKey} from "./routes.js";

installDom();
const {arrange, arrangePage, ticketKey, triageMatchSummary, triageStateCounts, visibleOrder} = await import("./ticket-groups.js");
const {TicketHost} = await import("./ticket-intents.js");
const {TicketSelection, adjacentTicket, handleTicketKeydown, maxBulkSelection, offerHostCommands, paneCloseDetail, paneOpenNewTicket, panePreviewTicket, paneStepTicket, paneToggleSelectMode, renderSelectionBar, routeRowClick} = await import("./ticket-select.js");
const {createTicketRow} = await import("./ticket-row.js");
const {composeHostTextScale, ensureGridTabStop} = await import("./ticket-stability.js");
const {PastTriagesController, renderPastTriages} = await import("./past-triages.js");
const {buildSharedRowContext, ticketSections, triageDisclosureKey} = await import("./tickets-view.js");

const project = "proj-demo";
const makeTicket = (n, over = {}) => ({
  id: `t-${n}`, project_id: project, key: `CL-${n}`, title: `Ticket ${n}`, revision: "1",
  status_id: "st-q", status_name: "Queued", status_category: "queued", readiness: "ready",
  epic_id: null, triage_id: null, planned_assignee: null, actual_assignee: null,
  tags: [], archived: false, trashed: false, updated_at: null, order: String(n), ...over,
});

test("read-only lists suppress selection and modifier-click opens the ticket", () => {
  const ticket = makeTicket(1), selection = new TicketSelection(), opened = [];
  selection.toggle(ticket);
  const state = {project, projects: [{id: project}], filters: {surface: "tickets"}, expanded: new Set()};
  const pane = {
    app: {state, listContext: () => ({}), select: t => opened.push(t)}, selection, host: {can: () => true},
    held: {pendingCount: 0}, currentRowFields: () => ({}),
  };
  const data = {tickets_page: {units: [{kind: "ticket", ticket}]}};
  const context = () => buildSharedRowContext(pane, data, {}, () => {}).ctx;
  assert.equal(context().selecting, true);
  for (const surface of ["trash", "tickets"]) {
    state.filters.surface = surface;
    state.projects[0].archived = surface === "tickets";
    const ctx = context();
    assert.equal(ctx.selecting, false);
    assert.equal(ctx.isSelected(ticket), false);
    ctx.onRowClick(ticket, {}, {metaKey: true});
  }
  assert.deepEqual(opened, [ticket, ticket]);
  assert.equal(selection.count, 1);
});

test("cached grouping tracks new snapshots, grouping choices and separately loaded members", () => {
  const t = makeTicket(1, {triage_id: "tri-1"}), page = {units: [{kind: "ticket", ticket: t}], facets: {triages: []}};
  const result = arrangePage(page, "status");
  assert.equal(arrangePage(page, "status", new Map()), result);
  assert.notEqual(arrangePage(page, "epic"), result);
  assert.notEqual(arrangePage({...page}, "status"), result);
  const loads = new Map([[scopedKey(project, "tri-1"), {rows: [makeTicket(2)]}]]);
  assert.equal(arrangePage(page, "status", loads).loadedTickets, 2);
  loads.clear();
  assert.equal(arrangePage(page, "status", loads).loadedTickets, 1);
  assert.equal(ticketKey(t), scopedKey(project, t.id));
  t.project_id = "other";
  assert.equal(ticketKey(t), scopedKey("other", t.id));
});

test("Triage counts use authoritative server status_counts and matched_counts, never loaded rows", () => {
  const triage = {
    id: "tri-big", project_id: project, key: "CL-T1", name: "Release 60", purpose: "Ship cleanly",
    revision: "3", archived: false, status_state: "mixed", member_count: "60",
    orchestrator: {label: "Painter", provider: "claude", current: true},
    status_counts: [
      {category: "active", name: "In progress", count: "5"},
      {category: "review", name: "Review", count: "7"},
      {category: "ready", name: "Ready", count: "10"},
      {category: "blocked", name: "Blocked", count: "4"},
      {category: "queued", name: "Queued", count: "20"},
      {category: "parked", name: "Parked", count: "6"},
      {category: "draft", name: "Draft", count: "8"},
    ],
    matched_counts: [{category: "blocked", name: "Blocked", count: "4"}],
  };
  const counts = triageStateCounts(triage);
  assert.equal(counts.reduce((sum, c) => sum + c.count, 0), 60);
  assert.equal(counts.length, 7);
  assert.equal(triageMatchSummary(triage, true), "4 of 60 match");
  assert.equal(triageMatchSummary(triage, false), null);

  // Only 25 rows loaded in the page, yet the closed Triage header shows all 60 counts and "4 of 60 match".
  const loaded25 = Array.from({length: 25}, (_, i) => ({kind: "ticket", ticket: makeTicket(i + 1, {triage_id: triage.id, status_category: "blocked", status_name: "Blocked"})}));
  const page = {schema_version: 1, tickets_page: {project_id: project, units: [{kind: "triage", triage}, ...loaded25], facets: {statuses: [], tags: [], epics: [], triages: []}, counts: {scoped: "60", matched: "4", categories: []}, has_more: true, next_cursor: "c2"}};
  const nodes = ticketSections(page, {shared: true, selected: null, expanded: new Set(), group: "status", filtered: true, showProject: false, projectName: () => "Demo", onSelect() {}, onToggle() {}, onOpenTriage() {}});
  const triageLi = nodes[0].querySelectorAll("LI").find(li => li.classes.has("triage"));
  assert.match(triageLi.textContent, /4 of 60 match/);
  assert.match(triageLi.textContent, /5.*7.*10.*20.*4.*6.*8/);
  assert.ok(triageLi.querySelector(`[data-key="triage-open:${scopedKey(project, triage.id)}"]`), "details chevron button present");
});

test("Closed tickets render Done and Canceled as two distinct sections (including archived tickets)", () => {
  const units = [
    {kind: "ticket", ticket: makeTicket(1, {status_category: "done", status_name: "Done", archived: true})},
    {kind: "ticket", ticket: makeTicket(2, {status_category: "canceled", status_name: "Canceled", archived: true})},
  ];
  const arranged = arrange({units, facets: {statuses: [], tags: [], epics: [], triages: []}}, "status");
  assert.deepEqual(arranged.sections.map(s => [s.key, s.label]), [["done", "Done"], ["canceled", "Canceled"]]);
});

test("TicketSelection supports toggle, range across open Triages, 200-ticket cap, single-project scope and bulk_form intents", async () => {
  const triage = {id: "tr-1", project_id: project, key: "CL-T1", name: "Pass", member_count: "2"};
  const t1 = makeTicket(1, {triage_id: "tr-1", status_category: "active", status_name: "Active"});
  const t2 = makeTicket(2, {triage_id: "tr-1", status_category: "queued", status_name: "Queued"});
  const t3 = makeTicket(3, {status_category: "queued", status_name: "Queued"});
  const other = makeTicket(4, {project_id: "proj-other", key: "OT-4"});
  const arranged = arrange({units: [{kind: "triage", triage}, {kind: "ticket", ticket: t1}, {kind: "ticket", ticket: t2}, {kind: "ticket", ticket: t3}, {kind: "ticket", ticket: other}], facets: {statuses: [], tags: [], epics: [], triages: []}}, "status");
  const ordered = visibleOrder(arranged, new Set([triageDisclosureKey(triage)]));
  assert.deepEqual(ordered.map(t => t.key), ["CL-1", "CL-2", "CL-3", "OT-4"]);

  const sel = new TicketSelection();
  routeRowClick(t1, {}, {metaKey: true}, {canSelect: true, selection: sel, ordered, onSelect() {}, onSelectionChange() {}});
  assert.equal(sel.active, true);
  assert.equal(sel.has(t1), true);
  routeRowClick(t3, {}, {shiftKey: true}, {canSelect: true, selection: sel, ordered, onSelect() {}, onSelectionChange() {}});
  assert.equal(sel.count, 3);
  assert.equal(sel.has(t2), true);

  // Cross-project selection reports single-project eligible count.
  sel.toggle(other);
  const cross = sel.eligible(project);
  assert.equal(cross.totalSelected, 4);
  assert.equal(cross.eligibleCount, 3);
  assert.equal(cross.crossProject, true);

  // 200-ticket cap enforced on Select shown.
  sel.clear();
  const many = Array.from({length: 250}, (_, i) => makeTicket(i + 1));
  sel.selectShown(many, project);
  assert.equal(sel.eligible(project).eligibleCount, maxBulkSelection);

  // Bulk bar sends real TicketHost `bulk_form` intent (without preview!), and deselect / new_ticket match CL-913 wire shapes.
  const sent = [];
  const host = new TicketHost({__checklistHost: {version: 1, capabilities: ["bulk_form", "deselect", "new_ticket"], request: async (k, p) => { sent.push([k, p]); return {}; }}});
  const bar = renderSelectionBar(sel, many, {projectId: project, host});
  bar.querySelector('[data-key="bulk:status"]').listeners.get("click")[0]();
  paneCloseDetail({host, app: {state: {project, expanded: new Set()}, detail: {clear() {}}}, render() {}});
  paneCloseDetail({host, app: {state: {project: null, expanded: new Set()}, detail: {clear() {}}}, render() {}});
  paneOpenNewTicket({host, app: {state: {project, filters: {epic: scopedKey(project, "ep-1")}}}});
  paneOpenNewTicket({host, app: {state: {project, filters: {epic: "none"}}}});
  await Promise.resolve();
  assert.equal(sent.length, 5);
  assert.equal(sent[0][0], "bulk_form");
  assert.equal(sent[0][1].change, "status");
  assert.equal(JSON.parse(sent[0][1].task_ids).length, 200);
  assert.deepEqual(sent[1], ["deselect", {project_id: project}]);
  assert.deepEqual(sent[2], ["deselect", {}]);
  assert.deepEqual(sent[3], ["new_ticket", {project_id: project, epic_id: "ep-1"}]);
  assert.deepEqual(sent[4], ["new_ticket", {project_id: project}]);
});

test("keyboard navigation steps through visible order, respects Escape stack and singleKeyShortcuts toggle", () => {
  const ordered = [makeTicket(1), makeTicket(2), makeTicket(3)];
  assert.equal(adjacentTicket(ordered, `ticket:${scopedKey(project, "t-1")}`, 1).ticket.id, "t-2");
  assert.equal(adjacentTicket(ordered, `ticket:${scopedKey(project, "t-2")}`, -1).ticket.id, "t-1");

  const log = [];
  const makeEv = (key, target = {tagName: "BUTTON"}) => ({key, target, metaKey: false, ctrlKey: false, altKey: false, preventDefault() { log.push(`pd:${key}`); }});
  const baseCtx = {
    inList: true, focusedTicket: ordered[0], selection: {active: false}, canSelect: true, singleKeyShortcuts: true,
    modifier: "⌘", hasDetail: true, hasSearch: true,
    closePopovers: () => false,
    onMove: d => log.push(`move:${d}`), onToggleSelect: t => log.push(`sel:${t.id}`), onExitSelect: () => log.push("exit-sel"),
    onCloseDetail: () => log.push("close-detail"), onClearSearch: () => log.push("clear-search"),
    onFind: () => log.push("find"), onOpenFilter: () => log.push("filter"), onOpenView: () => log.push("view"),
    onToggleSelectMode: () => log.push("toggle-sel"), onPreview: t => log.push(`preview:${t.id}`),
  };

  handleTicketKeydown(makeEv("ArrowDown"), baseCtx);
  handleTicketKeydown(makeEv(" "), baseCtx);
  handleTicketKeydown(makeEv("/"), baseCtx);
  handleTicketKeydown(makeEv("f"), baseCtx);
  handleTicketKeydown(makeEv("v"), baseCtx);
  handleTicketKeydown(makeEv("s"), baseCtx);
  assert.deepEqual(log.filter(x => !x.startsWith("pd:")), ["move:1", "preview:t-1", "find", "filter", "view", "toggle-sel"]);

  // Single-key shortcuts off disables F/V/S, and typing in an INPUT disables single keys too.
  log.length = 0;
  handleTicketKeydown(makeEv("f"), {...baseCtx, singleKeyShortcuts: false});
  handleTicketKeydown(makeEv("f", {tagName: "INPUT"}), baseCtx);
  handleTicketKeydown(makeEv("/"), {...baseCtx, singleKeyShortcuts: false});
  handleTicketKeydown({...makeEv(" "), defaultPrevented: true}, baseCtx);
  handleTicketKeydown({...makeEv("s"), isComposing: true}, baseCtx);
  assert.deepEqual(log, []);

  handleTicketKeydown(makeEv(" "), {...baseCtx, selection: {active: true}});
  assert.deepEqual(log, ["pd: ", "sel:t-1"]);

  // Escape priority: popover -> Select -> details -> search.
  const escLog = [];
  let pop = true, sel = true, det = true, srch = true;
  const escCtx = {
    ...baseCtx,
    get selection() { return {active: sel}; },
    get hasDetail() { return det; },
    get hasSearch() { return srch; },
    closePopovers: () => { if (!pop) return false; pop = false; escLog.push("pop"); return true; },
    onExitSelect: () => { sel = false; escLog.push("sel"); },
    onCloseDetail: () => { det = false; escLog.push("det"); },
    onClearSearch: () => { srch = false; escLog.push("srch"); },
  };
  for (let i = 0; i < 4; i += 1) handleTicketKeydown(makeEv("Escape"), escCtx);
  assert.deepEqual(escLog, ["pop", "sel", "det", "srch"]);
});

test("PastTriagesController fetches only when opened, asks for project in All Tickets, and handles older servers", async () => {
  const ctrl = new PastTriagesController();
  const asked = [];
  const app = {
    state: {surface: "all", project: null, projects: [{id: project, name: "Demo"}]},
    run: async (_lane, fn) => fn(new AbortController().signal),
    reader: {
      json: async path => {
        asked.push(path);
        return {data: {rows: [{id: "old-1", project_id: project, key: "CL-T0", name: "Past pass", archived: true, status_counts: []}], has_more: false, next_cursor: null}};
      },
    },
  };
  // Folded -> 0 reads!
  const closedNode = renderPastTriages(ctrl, {app});
  assert.equal(closedNode.querySelector('[data-key="past-triages:toggle"]').getAttribute("aria-expanded"), "false");
  assert.equal(asked.length, 0);

  // Open in All Tickets -> still 0 reads until a project is picked!
  await ctrl.toggle(app);
  assert.equal(asked.length, 0);
  const pickNode = renderPastTriages(ctrl, {app});
  assert.match(pickNode.textContent, /Choose a project to see its past and empty Triages/);

  // Pick project -> fetches `?state=past`!
  await ctrl.chooseProject(app, project);
  assert.equal(asked.length, 1);
  assert.match(asked[0], /\/triages\?.*state=past/);
  assert.equal(ctrl.rows[0].key, "CL-T0");

  // Older server 404/400 degrades gracefully.
  const oldCtrl = new PastTriagesController();
  app.state.surface = "project"; app.state.project = project;
  app.reader.json = async () => { throw new ReadRefused(404, "NOT_FOUND"); };
  await oldCtrl.toggle(app);
  assert.equal(oldCtrl.status, "unsupported");
});

test("a late preview cannot change a reopened copy of the same ticket to Files", async () => {
  const ticket = makeTicket(1), pending = Promise.withResolvers();
  const detail = {view: null, data: null, selectSegment: assert.fail};
  const open = () => ({kind: "ticket", project, id: ticket.id});
  const pane = {app: {detail, select() { detail.view = open(); return pending.promise; }}};
  const preview = panePreviewTicket(pane, ticket);
  detail.view = open();
  detail.data = {summary: ticket};
  pending.resolve();
  await preview;
});

test("rework regressions: roving tabindex, multi-step arrow nav, safe Space preview, composed host commands and Select toolbar", async () => {
  // F7: Single grid tab stop via roving tabindex on createTicketRow.
  const t1 = makeTicket(1), t2 = makeTicket(2), t3 = makeTicket(3);
  const k1 = `ticket:${scopedKey(project, "t-1")}`;
  const r1 = createTicketRow(t1, {shared: true, group: "status", activeRowKey: k1, onSelect() {}}, 1);
  const r2 = createTicketRow(t2, {shared: true, group: "status", activeRowKey: k1, onSelect() {}}, 2);
  assert.equal(r1.querySelectorAll("BUTTON")[0].getAttribute("tabindex"), "0");
  assert.equal(r2.querySelectorAll("BUTTON")[0].getAttribute("tabindex"), "-1");

  // F7: Multi-step ArrowDown advances through visible rows without stealing focus via app.select, and Space opens Files after detail loads.
  const listEl = document.getElementById("list");
  listEl.replaceChildren(r1, r2, createTicketRow(t3, {shared: true, group: "status", activeRowKey: k1, onSelect() {}}, 3));
  let selectedCalls = 0, segChosen = null, renders = [];
  const detail = {view: null, data: null, selectSegment: id => { segChosen = id; }, clear() {}};
  const pane = {
    page: {kind: "tickets"}, orderedTickets: [t1, t2, t3], activeRowKey: k1, lastFocusedTicketKey: k1,
    selection: new TicketSelection(), held: {setReason() {}},
    heights: {estimateOffset: () => 0}, viewport: () => ({height: 600, isNarrow: false}),
    app: {state: {selected: null}, detail, select: async t => { selectedCalls += 1; detail.view = {kind: "ticket", id: t.id}; detail.data = {summary: t}; }},
    render: m => renders.push(m),
  };
  paneStepTicket(pane, 1);
  paneStepTicket(pane, 1);
  assert.equal(selectedCalls, 0, "arrow stepping keeps focus in list without calling app.select");
  assert.equal(pane.activeRowKey, `ticket:${scopedKey(project, "t-3")}`);
  panePreviewTicket(pane, t3);
  await Promise.resolve();
  assert.equal(segChosen, "files", "Space preview switches to files after detail data loads");

  // F8: offerHostCommands composes over media offerPage so find, back, close, preview, move & playAll all exist.
  const prevPage = globalThis.window.__checklistPage;
  let mediaPlayed = false;
  globalThis.window.__checklistPage = Object.freeze({version: 1, refresh() {}, move() {}, select() {}, playAll() { mediaPlayed = true; }});
  const host = new TicketHost({__checklistHost: {version: 1, capabilities: ["bulk_form"], request: async () => ({})}});
  offerHostCommands({...pane, host, _mediaPage: null, stepTicket() {}, closeDetail() {}});
  for (const fn of ["refresh", "move", "select", "find", "back", "close", "preview", "playAll"]) {
    assert.equal(typeof globalThis.window.__checklistPage[fn], "function", `missing desktop command ${fn}`);
  }
  globalThis.window.__checklistPage.playAll();
  assert.equal(mediaPlayed, true);
  globalThis.window.__checklistPage = prevPage;

  // F9: Clicking Select explicitly re-renders the toolbar immediately even while focus is inside the toolbar.
  renders = [];
  paneToggleSelectMode(pane);
  assert.equal(pane.selection.active, true);
  assert.deepEqual(renders, ["toolbar"]);
});

test("rework #2 regressions: 1 grid tab stop, ArrowRight/Left row menu, ensureGridTabStop, text-scale anchor, and .triage-fold-press", () => {
  const t1 = makeTicket(1), t2 = makeTicket(2), k1 = `ticket:${scopedKey(project, "t-1")}`;
  const r1 = createTicketRow(t1, {shared: true, group: "status", activeRowKey: k1, onSelect() {}}, 1);
  const r2 = createTicketRow(t2, {shared: true, group: "status", activeRowKey: k1, onSelect() {}}, 2);
  const listEl = document.getElementById("list");
  listEl.replaceChildren(r1, r2);
  const more1 = r1.querySelectorAll("BUTTON").find(b => b.classes.has("row-more")), btn1 = r1.querySelectorAll("BUTTON")[0];
  assert.equal(more1.getAttribute("tabindex"), "-1", "row menu button is never a second Tab stop");
  let focusedKey = null;
  more1.focus = () => { focusedKey = "more"; };
  btn1.focus = () => { focusedKey = "ticket"; };
  const rowCellMock = {closest: () => ({querySelector: sel => (sel === ".row-more" ? more1 : btn1)})};
  btn1.listeners.get("keydown")[0]({key: "ArrowRight", currentTarget: rowCellMock, preventDefault() {}});
  assert.equal(focusedKey, "more", "ArrowRight moves keyboard focus from row to row menu");
  more1.listeners.get("keydown")[0]({key: "ArrowLeft", currentTarget: rowCellMock, preventDefault() {}});
  assert.equal(focusedKey, "ticket", "ArrowLeft returns focus from row menu to row");
  btn1.setAttribute("tabindex", "-1");
  r2.querySelectorAll("BUTTON")[0].setAttribute("tabindex", "-1");
  ensureGridTabStop(listEl);
  assert.equal(listEl.querySelectorAll("BUTTON").filter(b => b.getAttribute("tabindex") === "0").length, 1);

  let scaledTo = null;
  const wrapped = composeHostTextScale(
    {page: {kind: "tickets"}, orderedTickets: [t1], heights: {captureAnchor: () => ({key: scopedKey(project, "t-1"), top: 20}), syncEnvironment: () => false}, viewport: () => ({isNarrow: false}), render() {}},
    {setTextScale: v => { scaledTo = v; return v; }},
    {version: 1, find() {}},
  );
  assert.equal(wrapped.setTextScale(1.8), 1.8);
  assert.equal(scaledTo, 1.8);

  const foldEl = renderPastTriages(new PastTriagesController(), {app: {state: {surface: "project", project, projects: []}}});
  assert.equal(foldEl.querySelectorAll("BUTTON").some(b => b.classes.has("fold-press")), false);
});
