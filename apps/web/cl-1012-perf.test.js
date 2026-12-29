import assert from "node:assert/strict";
import {join} from "node:path";
import {test} from "node:test";
import {pathToFileURL} from "node:url";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore, packageDirectory} from "./testing/web-core.js";
import {ProjectionCache, maxFacetProjects, setBoundedFacet} from "./cache.js";
import {el} from "./dom.js";
import {EpicCatalogController} from "./epics-view.js";
import {projectIcon} from "./media-view.js";
import {MediaShelf} from "./project-view.js";
import {readBoundedBytes} from "./read.js";
import {projectSelector, scopedKey} from "./routes.js";
import {RowHeightStore, maxMeasuredRows} from "./row-heights.js";
import {Sounds} from "./sounds.js";
import {CanvasStage} from "./take-canvas.js";
import {TakeDeck, maxDecodedDeckBytes} from "./take-deck.js";
import {WorkerCatalog, maxWorkerProjects} from "./ticket-filter.js";
import {facetOf} from "./ticket-groups.js";
import {refreshHandles} from "./ticket-panels.js";
import {hasSecondLine} from "./ticket-row.js";
import {clearSyncedProjects, encodeScope, onListScroll, syncAllowedProjects, updateRelativeTimes} from "./web-helpers.js";
import {deepEqual, draftWithinLimits, isValidAdminSnapshot} from "./workspace-admin-controller.js";
import {redraw} from "./workspace-agents-place.js";

installDom();
const {App} = await import("./app.js");
const {renderRail, ui} = await import("./layout.js");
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

test("CL-1012: TakeDeck enforces 96 MiB ImageBitmap cap via enforceBitmapBudget, cancels retry timers, Sounds blanks overwritten players, and readBoundedBytes aborts", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const MiB = 1024 * 1024, sizes = new Map([["One", 60 * MiB], ["Two", 50 * MiB], ["Three", 40 * MiB]]), evicted = [];
  const bytesDesc = Object.getOwnPropertyDescriptor(CanvasStage.prototype, "decodedBytes");
  const origEvict = CanvasStage.prototype.evictDecoded;
  Object.defineProperty(CanvasStage.prototype, "decodedBytes", {configurable: true, get() { return sizes.get(this.name) ?? bytesDesc.get.call(this); }});
  CanvasStage.prototype.evictDecoded = function () { evicted.push(this.name); sizes.set(this.name, 0); origEvict.call(this); };
  t.after(() => { Object.defineProperty(CanvasStage.prototype, "decodedBytes", bytesDesc); CanvasStage.prototype.evictDecoded = origEvict; });
  const deck = new TakeDeck();
  deck.slot("s1", [], {name: "One", isSharp: true});
  deck.slot("s2", [], {name: "Two", isSharp: true});
  deck.slot("s3", [], {name: "Three", isSharp: true});
  deck.place();
  assert.equal(maxDecodedDeckBytes, 96 * MiB);
  deck.enforceBitmapBudget();
  assert.deepEqual(evicted, ["One"], "evicts oldest stage once total exceeds 96 MiB cap");
  sizes.set("Two", 70 * MiB);
  deck.enforceBitmapBudget();
  assert.deepEqual(evicted, ["One", "Two"], "continues evicting until total <= 96 MiB");
  const piece = {state: "resting"};
  deck.later({pieces: [piece], visible: true}, piece, 50);
  deck.clear();
  t.mock.timers.tick(100);
  assert.equal(piece.state, "resting", "cleared TakeDeck cancels retry timer");

  const sounds = new Sounds();
  const p1 = sounds.player({key: "k1", sha256: "v1", src: "/a.mp3", label: "A"});
  const p2 = sounds.player({key: "k1", sha256: "v2", src: "/b.mp3", label: "B"});
  assert.notEqual(p1, p2);
  assert.equal(p1.dataset.released, "true");
  sounds.clear();
  assert.equal(p2.dataset.released, "true");

  let cancelled = false;
  const stream = new ReadableStream({pull(c) { c.enqueue(new Uint8Array(64)); }, cancel() { cancelled = true; }});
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

test("CL-1012 rework f-1: rail recovers evicted MediaShelf icons, tracks object_id/version, and supports custom icon callbacks", () => {
  const shelf = new MediaShelf(), pid = "proj-icon", sha = "a".repeat(64);
  const proj = {id: pid, selector: projectSelector(pid), name: "Iconic"};
  const state = {surface: "all", project: null, projects: [proj], icons: new Map([[pid, {object_id: "obj-1", version: "1", sha256: sha}]])};
  let calls = 0;
  const makeIcon = id => { calls += 1; return projectIcon(shelf, "rail", proj, state.icons.get(id)); };
  ui.projects.replaceChildren();
  renderRail(state, () => {}, makeIcon);
  const btn = ui.projects.querySelector(`[data-key="project:${pid}"]`);
  const firstSlot = btn._iconNode;
  assert.ok(firstSlot, "rail icon slot mounted");
  assert.equal(calls, 1);
  renderRail(state, () => {}, makeIcon);
  assert.equal(calls, 1, "live rail icon reused without calling makeIcon or allocating a slot");
  for (let i = 0; i < 65; i += 1) shelf.image(`thumb:${i}`, `/t/${i}`, {className: "media-thumb"}, () => el("span"));
  assert.equal(firstSlot.querySelector("img").dataset.released, "true");
  renderRail(state, () => {}, makeIcon);
  assert.equal(calls, 2, "evicted rail icon triggers replacement");
  assert.notEqual(btn._iconNode, firstSlot);
  assert.notEqual(btn._iconNode.querySelector("img").dataset.released, "true");
  state.icons.set(pid, {object_id: "obj-2", version: "1", sha256: sha});
  renderRail(state, () => {}, makeIcon);
  assert.equal(calls, 3, "object_id change replaces icon even with identical sha256");
  state.icons.set(pid, {object_id: "obj-2", version: "2", sha256: sha});
  renderRail(state, () => {}, makeIcon);
  assert.equal(calls, 4, "version change replaces icon");
  const custom = el("span", {className: "custom-badge", text: "X"});
  renderRail({...state, icons: new Map()}, () => {}, () => custom);
  assert.equal(btn._iconNode, custom, "custom icon callback without state.icons updates in place");
});

test("CL-1012 rework f-2: ticket open coalesces refreshHandles to 1 IPC call and serializes concurrent handle refreshes", async () => {
  const app = new App(core, () => {});
  app.session = {active: true, csrfToken: null, protect: async (_s, fn) => fn()};
  app.state.projects = [{id: "p1", selector: projectSelector("p1"), name: "P1", tickets_readable: true}];
  app.detail.segmentState.select("ticket", "files");
  let askCount = 0;
  app.detail.host = {
    can: k => k === "handles", deselect() {}, selectTicket() {},
    ask: async () => { askCount += 1; return {files: [{id: "a1", handle: "h-a1"}], earlier_files: [{id: "e1", handle: "h-e1"}], links: []}; },
  };
  app.reader.json = async path => path.includes("/tickets/t1") && !path.includes("/requests") && !path.includes("/earlier-files")
    ? {data: {item: {summary: {id: "t1", project_id: "p1", key: "CL-1", title: "Files", revision: "1", status_id: "s1", status_name: "Queued", status_category: "queued", tags: [], archived: false, trashed: false}, brief: "", acceptance: [], step: null}}}
    : {data: {rows: [], has_more: false, next_cursor: null}};
  app.reader.page = async () => ({reset: false, data: {rows: [], has_more: false, next_cursor: null}});
  await app.detail.show({kind: "ticket", project: "p1", id: "t1", title: "Files"}, "ticket:1");
  assert.equal(askCount, 1, "opening ticket on files segment sends exactly one handles IPC call");

  let active = 0, maxActive = 0, step = 0, releaseFirst;
  const pane = {
    view: {project: "p1", id: "t1"}, extras: {},
    host: {
      can: () => true,
      async ask() {
        active += 1; maxActive = Math.max(maxActive, active);
        const turn = ++step;
        if (turn === 1) await new Promise(r => { releaseFirst = r; });
        active -= 1;
        return turn === 1 ? {files: [], earlier_files: [], links: []}
          : {files: [{id: "f1", handle: "h1"}], earlier_files: [{id: "e2", handle: "h2"}], links: []};
      },
    },
  };
  const sig = new AbortController().signal;
  const first = refreshHandles(pane, sig), second = refreshHandles(pane, sig);
  releaseFirst();
  await Promise.all([first, second]);
  assert.equal(maxActive, 1, "concurrent refreshHandles calls are strictly serialized");
  assert.equal(pane.extras.fileHandles.get("f1"), "h1");
  assert.equal(pane.extras.earlierHandles.get("e2"), "h2");
});

test("CL-1012 rework f-3, f-4, f-6: settle updates listeners in place, parseMp4Meta rejects corrupt/oversized without Wasm fallback, and scroll bus tears down cleanly", async () => {
  // f-3: passive redraw updates el()-registered click handler on reused node without replacing node.
  const host = el("div"), seen = [];
  const draw = tag => redraw(host, [el("button", {text: "Go", data: {key: "b1"}, on: {click: () => seen.push(tag)}})], {isPassive: true, announce: () => {}});
  draw("r1");
  const btn = host.querySelector('[data-key="b1"]');
  btn.listeners.get("click")[0]({});
  draw("r2");
  assert.equal(host.querySelector('[data-key="b1"]'), btn);
  btn.listeners.get("click")[0]({});
  assert.deepEqual(seen, ["r1", "r2"]);

  // f-4: parseMp4Meta rejects invalid/oversized/corrupt/box-limit without calling full parse_mp4_h264; only >4 MiB headers fall back.
  const {parseMp4Meta} = await import(pathToFileURL(join(packageDirectory(), "webcodecs-player.js")).href);
  let fullCalls = 0;
  const hooks = {parseFull: () => { fullCalls += 1; return '{"ok":true}'; }, parseHeaders: () => '{"hdr":true}'};
  assert.throws(() => parseMp4Meta(new Uint8Array(64 * 1024 * 1024 + 1), hooks), /file_limit/);
  assert.throws(() => parseMp4Meta(new Uint8Array([0, 0, 0, 2, 0x66, 0x74, 0x79, 0x70]), hooks), /invalid_box/);
  assert.throws(() => parseMp4Meta(new Uint8Array(8 * 4097).fill(0).map((_, i) => (i % 8 === 3 ? 8 : 0)), hooks), /box_limit/);
  assert.equal(fullCalls, 0, "oversized/corrupt/box-limit MP4 never invokes full parse_mp4_h264");
  const bigMeta = new Uint8Array(4 * 1024 * 1024 + 16);
  new DataView(bigMeta.buffer).setUint32(0, bigMeta.byteLength);
  bigMeta.set([0x66, 0x72, 0x65, 0x65], 4);
  assert.deepEqual(parseMp4Meta(bigMeta, hooks), {ok: true});
  assert.equal(fullCalls, 1, "only >4 MiB header metadata falls back to full parse_mp4_h264");

  // f-6: scroll bus cancels pending rAF and removes window/#main listeners on last unsubscribe; MainPane.observeScroll guards observePager.
  let rafCancelled = 0, removed = 0;
  const origWin = globalThis.window;
  const fakeMain = document.getElementById("main");
  const origMainRemove = fakeMain.removeEventListener;
  fakeMain.removeEventListener = () => { removed += 1; };
  globalThis.window = {
    ...origWin,
    addEventListener(type, fn) { (this._l ??= new Map()).set(type, fn); },
    removeEventListener() { removed += 1; },
    requestAnimationFrame: () => 42,
    cancelAnimationFrame(id) { if (id === 42) rafCancelled += 1; },
  };
  try {
    const unsub = onListScroll(() => {});
    globalThis.window._l.get("scroll")();
    unsub();
    assert.equal(rafCancelled, 1, "last unsubscribe cancels pending rAF");
    assert.equal(removed, 3, "last unsubscribe removes window scroll, #main scroll, and resize listeners");
  } finally {
    globalThis.window = origWin;
    fakeMain.removeEventListener = origMainRemove;
  }
  const app = new App(core, () => {});
  let scrollAdds = 0;
  const origWinAdd = globalThis.window.addEventListener;
  globalThis.window.addEventListener = () => { scrollAdds += 1; };
  try {
    app.main.observeScroll();
    const firstAdds = scrollAdds;
    app.main.observeScroll();
    assert.equal(scrollAdds, firstAdds, "MainPane.observeScroll guards observePager against duplicate registration");
  } finally {
    globalThis.window.addEventListener = origWinAdd;
  }
});
