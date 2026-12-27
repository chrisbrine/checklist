import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {defaultFilters, encodeFilter, scopedKey} from "./routes.js";

installDom();
const {renderSearchBox, renderStatePills, renderSurfaceSegments, ticketMatchesFilters, ticketToolbar} = await import("./filters-view.js");
const {WorkerCatalog, activeFilterCount, buildFilterPopover, checkFilterBudget, renderActiveChips} = await import("./ticket-filter.js");
const {SavedViewsStore, ViewPopoverController, buildViewPopoverArgs, defaultRowFields, loadProjectDefaultView, maxSavedViews, reportDesktopView, sanitizeSavedFilters} = await import("./ticket-views.js");
const {paneApplyFilter} = await import("./ticket-select.js");
const {resolveDeltaUpdates} = await import("./cache.js");
const {applyTicketDeltas} = await import("./loader.js");
const {TicketHost} = await import("./ticket-intents.js");

const project = "proj-demo";
const makeTicket = (over = {}) => ({
  id: "t1", project_id: project, key: "CL-1", title: "Sample", revision: "1",
  status_id: "st-q", status_name: "Queued", status_category: "queued", readiness: "ready",
  epic_id: "ep-1", triage_id: "tr-1", planned_assignee: "Painter", actual_assignee: "Robin",
  tags: [{id: "tag-a", name: "Audio"}, {id: "tag-b", name: "Art"}], archived: false, trashed: false, ...over,
});

const facets = {
  statuses: [{id: "st-custom", project_id: project, name: "Needs art", category: "blocked"}],
  tags: [{id: "tag-a", project_id: project, name: "Audio"}, {id: "tag-b", project_id: project, name: "Art"}],
  epics: [{id: "ep-1", project_id: project, name: "Shared UI"}],
  triages: [{id: "tr-1", project_id: project, name: "Pass 42"}],
  sources: [{id: "github", name: "GitHub", count: 3}],
};

function installLocalStorage() {
  const map = new Map();
  globalThis.window.localStorage = {
    getItem: k => map.get(k) ?? null,
    setItem: (k, v) => { map.set(k, String(v)); },
    removeItem: k => { map.delete(k); },
  };
  return map;
}

test("ticketMatchesFilters handles Trash, Closed, Parked, multi-tag Any/All/None, planned/actual assignees and CL-757 sources", () => {
  const open = makeTicket();
  const trashed = makeTicket({trashed: true});
  const done = makeTicket({status_category: "done", status_name: "Done"});
  const canceled = makeTicket({status_category: "canceled", status_name: "Canceled"});
  const parked = makeTicket({status_category: "parked", status_name: "Parked"});

  assert.equal(ticketMatchesFilters(trashed, {surface: "trash"}), true);
  assert.equal(ticketMatchesFilters(open, {surface: "trash"}), false);
  assert.equal(ticketMatchesFilters(trashed, {surface: "tickets", archived: false}), false);
  assert.equal(ticketMatchesFilters(done, {archived: true, status: "done"}), true);
  assert.equal(ticketMatchesFilters(canceled, {archived: true, status: "done"}), false);
  assert.equal(ticketMatchesFilters(parked, {archived: false, status: "parked"}), true);

  assert.equal(ticketMatchesFilters(open, {tag_ids: [scopedKey(project, "tag-a"), scopedKey(project, "tag-b")], tag_mode: "all"}), true);
  assert.equal(ticketMatchesFilters(open, {tag_ids: [scopedKey(project, "tag-a"), scopedKey(project, "tag-z")], tag_mode: "all"}), false);
  assert.equal(ticketMatchesFilters(open, {tag_ids: [scopedKey(project, "tag-a"), scopedKey(project, "tag-z")], tag_mode: "any"}), true);
  assert.equal(ticketMatchesFilters(open, {tag_ids: [scopedKey(project, "tag-z")], tag_mode: "none"}), true);
  assert.equal(ticketMatchesFilters(open, {tag_ids: [scopedKey(project, "tag-a")], tag_mode: "none"}), false);

  assert.equal(ticketMatchesFilters(open, {planned_assignee: "Painter"}), true);
  assert.equal(ticketMatchesFilters(open, {planned_assignee: "unassigned"}), false);
  assert.equal(ticketMatchesFilters(open, {actual_assignee: "Robin"}), true);
  assert.equal(ticketMatchesFilters(open, {actual_assignee: "Other"}), false);
  assert.equal(ticketMatchesFilters(makeTicket({source: {provider_id: "github", normalized_state: "open"}}), {source_provider: "github", external_state: "open"}), true);
});

test("checkFilterBudget refuses choices past 16,384 bytes with the exact user message", () => {
  assert.equal(checkFilterBudget(project, defaultFilters()).ok, true);
  const giantTags = Array.from({length: 100}, (_, i) => `tag-${i}-${"x".repeat(130)}`);
  const over = checkFilterBudget("p".repeat(512), {...defaultFilters(), tag_ids: giantTags, text: "a".repeat(4000)});
  assert.equal(over.ok, false);
  assert.equal(over.message, "Too many filters for this list. Remove one first.");
});

test("shared toolbar omits Assignee text field, renders Open|Closed|Trash, state pills, removable chips and Clear all", () => {
  const filters = {
    ...defaultFilters(), status: "blocked", tag_ids: [scopedKey(project, "tag-a"), scopedKey(project, "tag-b")],
    tag_mode: "any", planned_assignee: "Painter", actual_assignee: "Robin",
    epic: scopedKey(project, "ep-1"), triage: scopedKey(project, "tr-1"), source_provider: "github", external_state: "open",
  };
  let nextFilters = null;
  const counts = {scoped: "12", matched: "4", categories: [{category: "active", count: "2"}, {category: "blocked", count: "2"}]};
  const bar = ticketToolbar(filters, facets, f => { nextFilters = f; }, null, {
    shared: true, projectId: project, counts, workers: {rows: [{id: "Robin", label: "Robin"}]},
  });
  const inputs = bar.querySelectorAll("INPUT");
  assert.equal(inputs.some(i => i.getAttribute("name") === "assignee"), false, "raw Assignee text field removed");
  assert.equal(inputs.some(i => i.getAttribute("name") === "text"), true, "search input present");
  assert.equal(activeFilterCount(filters), 7);

  const chips = renderActiveChips(filters, facets, {workers: {rows: [{id: "Robin", label: "Robin"}]}, onFilter: f => { nextFilters = f; }, onClearAll: () => { nextFilters = defaultFilters(); }});
  assert.match(chips.textContent, /Status: Blocked/);
  assert.match(chips.textContent, /Tag: Audio or Art/);
  assert.match(chips.textContent, /Planned: Painter/);
  assert.match(chips.textContent, /Handler: Robin/);
  assert.match(chips.textContent, /Epic: Shared UI/);
  assert.match(chips.textContent, /Triage: Pass 42/);
  assert.match(chips.textContent, /Source: GitHub · Open/);
  assert.match(chips.textContent, /Clear all/);
  chips.querySelector('[data-key="chip:rm:status"]').listeners.get("click")[0]();
  assert.equal(nextFilters.status, "all");

  // Trash hides state pills; Closed shows Done, Canceled, Archived.
  assert.equal(renderStatePills(counts, {...filters, surface: "trash"}, () => {}), null);
  const closedPills = renderStatePills(counts, {...filters, archived: true}, () => {});
  assert.match(closedPills.textContent, /Done.*Canceled.*Archived/);

  // Surface switch switches cleanly to Trash.
  const switcher = renderSurfaceSegments(defaultFilters(), f => { nextFilters = f; });
  switcher.querySelector('[data-key="surface:trash"]').listeners.get("click")[0]();
  assert.equal(nextFilters.surface, "trash");
  assert.equal(nextFilters.archived, false);

  // Filter popover includes CL-757 source controls and All Tickets hint when projectName is set.
  const popNodes = buildFilterPopover({filters: defaultFilters(), facets, projectName: () => "Demo", workers: {rows: [{id: "w1", label: "Painter"}], next: "c2"}, searchMap: new Map(), onFilter: () => {}, onRefresh: () => {}, onLoadMoreWorkers: () => {}});
  const popText = popNodes.map(n => n.textContent).join(" ");
  assert.match(popText, /Choosing an item from one project opens that project/);
  assert.match(popText, /Load more workers/);
  assert.match(popText, /GitHub/);
});

test("WorkerCatalog pages 50 workers at a time from /v1/agents", async () => {
  const catalog = new WorkerCatalog();
  const seen = [];
  const app = {
    run: async (_lane, fn) => fn(new AbortController().signal),
    reader: {
      json: async path => {
        seen.push(path);
        const page2 = path.includes("cursor=c2");
        return {data: {rows: [{id: page2 ? "w2" : "w1", label: page2 ? "Robin" : "Painter"}], has_more: !page2, next_cursor: page2 ? null : "c2"}};
      },
    },
  };
  await catalog.load(app, project, null);
  assert.deepEqual(catalog.stateFor(project).rows.map(w => w.label), ["Painter"]);
  assert.equal(catalog.stateFor(project).next, "c2");
  await catalog.load(app, project, "c2");
  assert.deepEqual(catalog.stateFor(project).rows.map(w => w.label), ["Painter", "Robin"]);
  assert.equal(seen.length, 2);
});

test("SavedViewsStore never persists search text in browser, enforces 10-view cap, and supports project defaults", async () => {
  const storage = installLocalStorage();
  const store = new SavedViewsStore(null);
  const saved = await store.save(project, "Blocked work", {...defaultFilters(), status: "blocked", text: "SECRET_QUERY"}, defaultRowFields(false));
  assert.equal(saved.ok, true);
  assert.equal(saved.notice, "The search text is not saved in this browser.");
  const raw = storage.get(store.storageKey(project));
  assert.doesNotMatch(raw, /SECRET_QUERY/);
  assert.equal(sanitizeSavedFilters({text: "secret", status: "ready"}).text, undefined);
  assert.equal(store.list(project)[0].filters.status, "blocked");

  for (let i = 1; i < maxSavedViews; i += 1) assert.equal((await store.save(project, `View ${i}`, defaultFilters())).ok, true);
  const overflow = await store.save(project, "View 11", defaultFilters());
  assert.equal(overflow.ok, false);

  await store.remove(project, saved.view.id);
  assert.equal(store.list(project).length, maxSavedViews - 1);

  // Desktop mode delegates saved views through real TicketHost (including Swift JSON-string views and optional project_id in All Tickets).
  const asked = [];
  const realHost = new TicketHost({__checklistHost: {
    version: 1, capabilities: ["saved_view", "view"],
    request: async (k, p) => { asked.push([k, p]); return {views: JSON.stringify([{id: "mac-1", name: "Mac preset", active: false}])}; },
  }});
  const hostStore = new SavedViewsStore(realHost);
  const listed = await hostStore.syncHost(project);
  assert.equal(listed[0].name, "Mac preset");
  const allListed = await hostStore.syncHost(null);
  assert.equal(allListed[0].id, "mac-1");
  await hostStore.applyHost(project, "mac-1");
  await hostStore.applyDefaultsHost(project);
  assert.deepEqual(asked.map(([, p]) => [p.form, p.project_id ?? null]), [["list", project], ["list", null], ["apply", project], ["defaults", project]]);

  // reportDesktopView emits canonical CL-913 view.{project_id, query, open} wire payloads.
  asked.length = 0;
  reportDesktopView({
    host: realHost,
    app: {state: {surface: "project", project, filters: {...defaultFilters(), status: "blocked", epic: scopedKey(project, "ep-1")}}, detail: {view: {kind: "ticket", project, id: "t1"}}},
  });
  reportDesktopView({
    host: realHost,
    app: {state: {surface: "all", project: null, filters: {...defaultFilters(), surface: "trash"}}, detail: {view: null}},
  });
  await Promise.resolve();
  assert.equal(asked.length, 2);
  assert.equal(asked[0][1].project_id, project);
  assert.deepEqual(JSON.parse(asked[0][1].open), [{id: "t1", kind: "ticket", project}]);
  assert.equal(JSON.parse(asked[0][1].query).epic, "ep-1");
  assert.equal("project_id" in asked[1][1], false);
  assert.equal(JSON.parse(asked[1][1].query).surface, "trash");

  // Project default view (?more=1) succeeds on new servers and returns null cleanly on older servers.
  const dv = await loadProjectDefaultView({json: async () => ({data: {item: {default_view: {group_by: "epic", order_by: "priority"}}}})}, project, new AbortController().signal);
  assert.deepEqual(dv, {group_by: "epic", order_by: "priority"});
  const oldDv = await loadProjectDefaultView({json: async () => { throw new Error("404"); }}, project, new AbortController().signal);
  assert.equal(oldDv, null);
});

test("rework regressions: No Epic/No Triage sentinels, Any worker, search+Trash timer cancel, and live View popover", async () => {
  const storage = installLocalStorage();
  let picked = defaultFilters();
  const pop = buildFilterPopover({
    filters: picked, facets, projectName: null, workers: {rows: [], next: null},
    searchMap: new Map(), onFilter: f => { picked = f; }, onRefresh: () => {}, onLoadMoreWorkers: () => {},
  });
  // F3: No Epic & No Triage preserve native "none" sentinel through encodeFilter and ticketMatchesFilters.
  const findBtn = key => pop.flatMap(s => s.querySelectorAll("BUTTON")).find(b => b.dataset.key === key);
  findBtn("f:epic:none").listeners.get("click")[0]();
  const pop2 = buildFilterPopover({filters: picked, facets, projectName: null, workers: {rows: [], next: null}, searchMap: new Map(), onFilter: f => { picked = f; }, onRefresh: () => {}, onLoadMoreWorkers: () => {}});
  pop2.flatMap(s => s.querySelectorAll("BUTTON")).find(b => b.dataset.key === "f:triage:none").listeners.get("click")[0]();
  const decoded = JSON.parse(Buffer.from(encodeFilter(picked), "base64url").toString("utf8"));
  assert.equal(decoded.view.epic_id, "none");
  assert.equal(decoded.view.triage_id, "none");
  assert.equal(ticketMatchesFilters(makeTicket({epic_id: "ep-1", triage_id: null}), picked), false);
  assert.equal(ticketMatchesFilters(makeTicket({epic_id: null, triage_id: null}), picked), true);
  assert.equal(sanitizeSavedFilters(picked).epic_id, "none");

  // F4: Native "Any worker" (agent) choice present & matches assigned tickets only.
  assert.ok(findBtn("f:planned_assignee:agent"), "Any worker choice present");
  assert.equal(ticketMatchesFilters(makeTicket({planned_assignee: "Painter"}), {planned_assignee: "agent"}), true);
  assert.equal(ticketMatchesFilters(makeTicket({planned_assignee: null}), {planned_assignee: "agent"}), false);

  // F5: Pending 300ms search timer is canceled when switching to Trash so Open never overwrites Trash.
  const debounce = {timer: null}, applied = [];
  const searchForm = renderSearchBox(defaultFilters(), {onSearch: t => applied.push({surface: "tickets", text: t}), onClear: () => {}, debounceState: debounce});
  const searchInput = searchForm.querySelector("INPUT");
  searchInput.value = "late";
  searchInput.listeners.get("input")[0]({currentTarget: searchInput});
  const segs = renderSurfaceSegments(defaultFilters(), f => applied.push(f), debounce);
  segs.querySelector('[data-key="surface:trash"]').listeners.get("click")[0]();
  await new Promise(r => setTimeout(r, 340));
  assert.equal(applied.length, 1);
  assert.equal(applied[0].surface, "trash");

  // F6: Saved view shows immediately via live getViews() and retains activeViewId after apply.
  const store = new SavedViewsStore(null), viewPop = new ViewPopoverController();
  let lastOpts = null;
  const pane = {
    app: {state: {surface: "project", project, filters: {...defaultFilters(), status: "active"}}},
    viewsStore: store, viewPop, singleKeyShortcuts: true, rowFieldsOverride: null,
    currentRowFields: () => defaultRowFields(false),
    applyTicketFilter: (_f, opts) => { lastOpts = opts; },
    render() {},
  };
  const args = buildViewPopoverArgs(pane, project, () => {});
  const res = await args.onSave("Immediate view");
  assert.equal(res.ok, true);
  assert.equal(args.getViews().some(v => v.name === "Immediate view"), true);
  await args.onApply(res.view);
  assert.equal(lastOpts?.keepActiveView, true);
  assert.equal(viewPop.activeViewId, res.view.id);
  assert.ok(storage.size >= 1);
});

test("rework #2 regressions: saved-view edits preserve activeViewId and assignee filters bypass delta patch like Swift", async () => {
  installLocalStorage();
  const store = new SavedViewsStore(null), viewPop = new ViewPopoverController();
  let filteredTo = null;
  const editPane = {
    app: {state: {surface: "project", project, filters: {...defaultFilters(), order: "manual"}}, detail: {}, filter: f => { filteredTo = f; }},
    filterPop: {debounce: {timer: null}}, viewPop, viewsStore: store, host: new TicketHost({}),
    singleKeyShortcuts: true, rowFieldsOverride: null, budgetError: null,
    currentRowFields: () => defaultRowFields(false), applyTicketFilter() {}, render() {},
  };
  const args = buildViewPopoverArgs(editPane, project, () => {});
  const res = await args.onSave("Edited view");
  paneApplyFilter(editPane, {...defaultFilters(), order: "priority"});
  assert.equal(viewPop.activeViewId, res.view.id, "editing sort keeps active saved-view identity");
  assert.equal(filteredTo.order, "priority");
  await store.update(project, res.view.id, filteredTo, defaultRowFields(false));
  assert.equal(store.list(project).find(v => v.id === res.view.id).filters.order, "priority");
  await args.onUseDefaults();
  assert.equal(viewPop.activeViewId, null, "Use project defaults clears active saved view");

  const pageObj = {kind: "tickets", data: {tickets_page: {project_id: project, units: [{kind: "ticket", ticket: makeTicket()}], counts: {scoped: "1", matched: "1", categories: []}, facets, has_more: false, next_cursor: null}}};
  const deltas = new Map([[project, new Map([["t1", "2"]])]]);
  for (const f of [{planned_assignee: "unassigned"}, {actual_assignee: "human"}, {actual_assignee: "agent"}]) {
    assert.equal(resolveDeltaUpdates(deltas, pageObj, {projects: [{id: project}], surface: "project", project, expanded: new Set(), filters: f}), null);
    assert.equal(applyTicketDeltas(pageObj.data, pageObj.data, [scopedKey(project, "t1")], f).reason, "unsupported_filter");
  }
});
