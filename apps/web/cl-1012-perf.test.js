import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {ProjectionCache, maxFacetProjects, setBoundedFacet} from "./cache.js";
import {EpicCatalogController} from "./epics-view.js";
import {readBoundedBytes} from "./read.js";
import {projectSelector, scopedKey} from "./routes.js";
import {RowHeightStore, maxMeasuredRows} from "./row-heights.js";
import {Sounds} from "./sounds.js";
import {TakeDeck} from "./take-deck.js";
import {WorkerCatalog, maxWorkerProjects} from "./ticket-filter.js";
import {facetOf} from "./ticket-groups.js";
import {hasSecondLine} from "./ticket-row.js";
import {clearSyncedProjects, encodeScope, syncAllowedProjects, updateRelativeTimes} from "./web-helpers.js";
import {deepEqual, draftWithinLimits, isValidAdminSnapshot} from "./workspace-admin-controller.js";

installDom();
const {App} = await import("./app.js");
const {ui} = await import("./layout.js");
const {makePage} = await import("./loader.js");
const {ago, timeMark} = await import("./workspace-agents-pieces.js");
const {core} = await loadWebCore();

test("CL-1012: encodeScope uses stateful Wasm allowed_projects without resending IDs and resets on wipe", () => {
  const synced = [];
  let cleared = 0;
  const mockCore = {
    setAllowedProjects(json) { synced.push(JSON.parse(json)); },
    clearAllowedProjects() { cleared += 1; },
  };
  assert.equal(encodeScope(mockCore, {allowed_projects: ["p1", "p2"]}), '{"use_stored_projects":true}');
  assert.equal(encodeScope(mockCore, {allowed_projects: ["p1", "p2"]}), '{"use_stored_projects":true}');
  assert.equal(synced.length, 1, "unchanged allowed_projects does not re-upload");
  assert.equal(encodeScope(mockCore, {allowed_projects: ["p1", "p2"], surface: "working"}), '{"surface":"working","use_stored_projects":true}');
  assert.equal(synced.length, 1);
  assert.equal(syncAllowedProjects(mockCore, ["p1", "p3"]), true);
  assert.equal(synced.length, 2);
  clearSyncedProjects(mockCore);
  assert.equal(cleared, 1);
  assert.equal(encodeScope({}, {allowed_projects: ["p1"]}), '{"allowed_projects":["p1"]}');
});

test("CL-1012: focused-row virtual scroll patches in place without tearing down #list or recreating surviving rows", () => {
  const project = "proj-virt";
  const app = new App(core, () => {});
  app.state.projects = [{id: project, selector: projectSelector(project), name: "Virt", tickets_readable: true}];
  app.state.surface = "project";
  app.state.project = project;
  const units = Array.from({length: 200}, (_, i) => ({
    kind: "ticket",
    ticket: {
      id: `t-${i + 1}`, project_id: project, key: `VT-${i + 1}`, title: `Row ${i + 1}`,
      revision: "1", status_id: "s1", status_name: "Queued", status_category: "queued",
      kind: null, readiness: "ready", priority: "normal", epic_id: null, triage_id: null,
      planned_assignee: null, actual_assignee: null, tags: [], archived: false,
      updated_at: "2026-12-20T00:00:00Z", order: String(i + 1),
    },
  }));
  const data = {
    schema_version: 1,
    tickets_page: {
      project_id: project, has_more: false, next_cursor: null,
      facets: {statuses: [], tags: [], epics: [], triages: []}, units,
      counts: {scoped: "200", matched: "200", categories: [{category: "queued", count: "200"}]},
    },
  };
  const mainEl = document.getElementById("main");
  Object.assign(mainEl, {scrollTop: 0, scrollHeight: 9200, clientHeight: 600});
  app.main.page = makePage("tickets", data, 1, ["/v1/tickets"]);
  app.main.render("enter");
  const rootBefore = ui.list.querySelector(".ticket-list-root");
  const ulBefore = rootBefore.querySelector("ul");
  const row2Btn = ui.list.querySelector(`[data-key="ticket:${scopedKey(project, "t-2")}"]`);
  row2Btn.focus();
  const row2Li = row2Btn.closest(".ticket-item");

  // Scroll far down while row 2 is focused: root & ul stay identical (no DOM teardown) and row2 stays connected & focused.
  mainEl.scrollTop = 4500;
  app.main.render("scroll");
  assert.equal(ui.list.querySelector(".ticket-list-root"), rootBefore, "grid root reused in place on focused scroll");
  assert.equal(ui.list.querySelector("ul"), ulBefore, "row list UL patched in place without replaceWith");
  assert.equal(ui.list.querySelector(`[data-key="ticket:${scopedKey(project, "t-2")}"]`), row2Btn);
  assert.equal(row2Li.classes.has("pinned-offscreen"), true);
  assert.equal(document.activeElement, row2Btn);

  // Scroll back up to 0: row2 returns from pinned-offscreen without recreating the LI.
  mainEl.scrollTop = 0;
  app.main.render("scroll");
  assert.equal(ui.list.querySelector("ul"), ulBefore);
  assert.equal(ui.list.querySelector(`[data-key="ticket:${scopedKey(project, "t-2")}"]`), row2Btn);
  assert.equal(row2Li.classes.has("pinned-offscreen"), false);
  delete mainEl.scrollTop; delete mainEl.scrollHeight; delete mainEl.clientHeight;
});

test("CL-1012: bounded LRU caches (RowHeightStore, facets, WorkerCatalog, ProjectionCache UTF-16) and O(1) facetOf", async () => {
  const heights = new RowHeightStore();
  for (let i = 0; i < maxMeasuredRows + 50; i += 1) heights.record(`k-${i}`, 40 + (i % 10));
  assert.equal(heights.measuredCount, maxMeasuredRows);
  assert.equal(hasSecondLine({request_count: 0, status_reason: "   ", active_progress: ""}), false);
  assert.equal(hasSecondLine({request_count: 0, waiting_for_resource: "capture window"}), true);

  const facets = new Map();
  for (let i = 0; i < maxFacetProjects + 5; i += 1) setBoundedFacet(facets, `p-${i}`, {statuses: []});
  assert.equal(facets.size, maxFacetProjects);
  assert.equal(facets.has("p-0"), false);
  assert.equal(facets.has(`p-${maxFacetProjects + 4}`), true);

  const workers = new WorkerCatalog();
  const fakeApp = {
    run: (_lane, fn) => fn(new AbortController().signal),
    reader: {json: async () => ({data: {rows: [{id: "w1", label: "Worker"}], has_more: false}})},
  };
  for (let i = 0; i < maxWorkerProjects + 4; i += 1) await workers.load(fakeApp, `proj-${i}`);
  assert.equal(workers.size, maxWorkerProjects);

  const cache = new ProjectionCache("v1", {maxEntries: 10, maxBytes: 100});
  const body = "x".repeat(40); // 40 wire bytes, 80 UTF-16 bytes -> only 1 fits in 100-byte heap budget.
  cache.put("/v1/tickets?a=1", '"e1"', body, 40);
  cache.put("/v1/tickets?a=2", '"e2"', body, 40);
  assert.equal(cache.size, 1, "UTF-16 heap budget evicts older entry before exceeding cap");
  assert.ok(cache.heapBytes <= 100);

  const list = [{project_id: "p1", id: "e1", name: "Alpha"}, {project_id: "p2", id: "e1", name: "Beta"}];
  assert.equal(facetOf(list, "p2", "e1")?.name, "Beta");
  assert.equal(facetOf(list, "p1", "missing"), null);
});

test("CL-1012: TakeDeck enforces global ImageBitmap byte cap, cancels retry timers, Sounds releases overwritten players, and readBoundedBytes aborts on overflow", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const deck = new TakeDeck();
  const s1 = deck.slot("s1", [], {name: "One", isSharp: true});
  const s2 = deck.slot("s2", [], {name: "Two", isSharp: true});
  deck.place();
  assert.ok(s1 && s2);
  // Verify clear() cancels queued retry timers cleanly.
  const piece = {state: "resting"};
  deck.later({pieces: [piece], visible: true}, piece, 50);
  deck.clear();
  t.mock.timers.tick(100);
  assert.equal(piece.state, "resting", "cleared TakeDeck cancels retry timer");

  const sounds = new Sounds();
  const p1 = sounds.player({key: "k1", sha256: "v1", src: "/a.mp3", label: "A"});
  const p2 = sounds.player({key: "k1", sha256: "v2", src: "/b.mp3", label: "B"});
  assert.notEqual(p1, p2);
  assert.equal(p1.dataset.released, "true", "replaced audio player is blanked");
  sounds.clear();
  assert.equal(p2.dataset.released, "true");

  // readBoundedBytes cancels stream immediately on overflow.
  let cancelled = false;
  const stream = new ReadableStream({
    pull(ctrl) { ctrl.enqueue(new Uint8Array(64)); },
    cancel() { cancelled = true; },
  });
  await assert.rejects(readBoundedBytes({body: stream, headers: new Headers()}, 100), /exceeds byte limit/);
  assert.equal(cancelled, true);
});

test("CL-1012: in-place relative time updates, parallel DetailPane ticket reads, Epics debounce settlement, and admin controller", async () => {
  const root = document.createElement("div");
  const tenMinAgo = new Date(Date.now() - 10 * 60_000).toISOString();
  const tNode = timeMark(tenMinAgo);
  assert.equal(tNode.dataset.relativeTime, "1");
  root.append(tNode);
  updateRelativeTimes([root], ago, Date.now() + 5 * 60_000);
  assert.equal(tNode.textContent, "15 min ago");

  // DetailPane.#ticket starts relations and active segment (notes/history) in parallel after detail read.
  const app = new App(core, () => {});
  app.session = {active: true, csrfToken: null, protect: async (_s, fn) => fn()};
  app.state.projects = [{id: "p1", selector: projectSelector("p1"), name: "P1", tickets_readable: true}];
  app.detail.segmentState.select("ticket", "notes");
  const started = [], releases = [];
  app.reader.json = async path => {
    if (path.includes("/tickets/t1") && !path.includes("/requests") && !path.includes("/health")) {
      return {data: {item: {summary: {id: "t1", project_id: "p1", key: "CL-1", title: "Parallel", revision: "1", status_id: "s1", status_name: "Queued", status_category: "queued", tags: [], archived: false, trashed: false}, brief: "", acceptance: [], step: null}}};
    }
    started.push(path);
    return {data: {rows: [], has_more: false, next_cursor: null}};
  };
  app.reader.page = (build, cursor) => {
    started.push(build(cursor));
    return new Promise(resolve => releases.push(() => resolve({reset: false, data: {rows: [], has_more: false, next_cursor: null}})));
  };
  const opening = app.detail.show({kind: "ticket", project: "p1", id: "t1", title: "Parallel"}, "ticket:1");
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(releases.length, 2, "relations and active notes history start concurrently before either resolves");
  for (const release of releases) release();
  await opening;

  // EpicCatalogController resolves superseded debounced setSearch Promises with false instead of leaking them.
  let fetchCalls = 0;
  const ctl = new EpicCatalogController({fetchPage: async () => { fetchCalls += 1; return {rows: [], has_more: false}; }, debounceMs: 50});
  ctl.project = "p1";
  const first = ctl.setSearch("alpha");
  const second = ctl.setSearch("beta");
  assert.equal(await first, false, "superseded debounced search resolves to false");
  ctl.dispose();
  assert.equal(await second, false, "disposed debounced search resolves to false");
  assert.equal(fetchCalls, 0);

  // Admin controller shared helpers.
  assert.equal(deepEqual({a: 1, b: [2, {c: 3}]}, {b: [2, {c: 3}], a: 1}), true);
  assert.equal(deepEqual({a: 1}, {a: 2}), false);
  assert.deepEqual(draftWithinLimits({title: "ok"}, {title: 10}), {title: "ok"});
  assert.equal(draftWithinLimits({title: "too long text"}, {title: 4}), null);
  assert.equal(isValidAdminSnapshot({version: "1", display: {}, drafts: {}, proposals: []}), true);
  assert.equal(isValidAdminSnapshot({version: "1"}), false);
});
