import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {DetailSegmentRegistry, DetailSegmentState, renderDetailSegments, ticketDetailSegments, ticketSegmentCounts, triageDetailSegments} = await import("./detail-segments.js");
const {glyph, ticketStateMark, ticketStates} = await import("./glyphs.js");
const {renderRail, renderTabs, ui} = await import("./layout.js");
const {Workspace} = await import("./live.js");
const {projectSelector} = await import("./routes.js");

test("DetailSegmentState remembers panel selection per detail kind and maps keys 1-4 safely", () => {
  const state = new DetailSegmentState();
  assert.equal(state.activeFor("ticket"), "ticket");
  assert.equal(state.activeFor("triage"), "tickets");
  assert.equal(state.select("ticket", "work"), true);
  assert.equal(state.select("ticket", "bogus"), false);
  assert.equal(state.activeFor("ticket"), "work");
  assert.equal(state.restore("triage", "batches"), true);
  assert.equal(state.activeFor("triage"), "batches");
  assert.equal(state.segmentFromKey("ticket", {key: "2", target: {tagName: "DIV"}}), "notes");
  assert.equal(state.segmentFromKey("triage", {key: "4", target: {tagName: "DIV"}}), "history");
  assert.equal(state.segmentFromKey("ticket", {key: "2", target: {tagName: "INPUT"}}), null);
  assert.equal(state.segmentFromKey("ticket", {key: "2", target: {tagName: "TEXTAREA"}}), null);
  assert.equal(state.segmentFromKey("ticket", {key: "2", metaKey: true, target: {tagName: "DIV"}}), null);
  assert.equal(state.segmentFromKey("ticket", {key: "2", target: {tagName: "DIV"}}, {singleKeyShortcuts: false}), null);
  assert.deepEqual(ticketDetailSegments.map(s => s.id), ["ticket", "notes", "files", "work"]);
  assert.deepEqual(triageDetailSegments.map(s => s.id), ["tickets", "notes", "batches", "history"]);
});

test("renderDetailSegments emits accessible tabs, never guesses counts, and supports keyboard navigation", () => {
  assert.deepEqual(ticketSegmentCounts({notes: "12", files: 0, work: null}), {ticket: null, notes: 12, files: 0, work: null});
  const selected = [];
  const bar = renderDetailSegments({
    kind: "ticket", active: "files", counts: {notes: 12, files: 4, work: 2},
    onSelect: id => selected.push(id),
  });
  assert.equal(bar.getAttribute("role"), "tablist");
  const tabs = bar.querySelectorAll("button");
  assert.equal(tabs.length, 4);
  assert.deepEqual(tabs.map(t => t.getAttribute("aria-selected")), ["false", "false", "true", "false"]);
  assert.match(tabs[1].textContent, /Notes12/);
  tabs[2].listeners.get("keydown")[0]({key: "ArrowRight", preventDefault() {}});
  tabs[2].listeners.get("keydown")[0]({key: "Home", preventDefault() {}});
  assert.deepEqual(selected, ["work", "ticket"]);
});

test("DetailSegmentRegistry accepts valid panel renderers and refuses unknown segments", () => {
  const registry = new DetailSegmentRegistry();
  const fn = () => [];
  registry.register("ticket", "work", fn);
  registry.register("triage", "batches", fn);
  assert.equal(registry.get("ticket", "work"), fn);
  assert.equal(registry.has("ticket", "notes"), false);
  assert.throws(() => registry.register("ticket", "unknown", fn));
  assert.throws(() => registry.register("ticket", "notes", "not-a-fn"));
});

test("glyphs provide active, ready and parked shapes and keep Done gray (--wait)", () => {
  for (const name of ["active", "ready", "parked"]) {
    const svg = glyph(name);
    assert.equal(svg.tagName, "SVG");
    assert.ok(svg.childNodes.length >= 1, name);
  }
  assert.equal(ticketStates.done.tone, "wait");
  assert.equal(ticketStates.active.tone, "accept");
  assert.equal(ticketStates.parked.tone, "stale");
  const mark = ticketStateMark("blocked");
  assert.match(mark.textContent, /Blocked/);
});

test("live.js consults detail.touches(batch) so prerequisite changes refresh an open ticket", async t => {
  const project = "proj-demo";
  const selector = projectSelector(project);
  const runCase = async touches => {
    let detailLoads = 0;
    t.mock.method(globalThis, "fetch", async path => {
      if (path === "/v1/events") {
        const frame = `event: change\nid: c1\ndata: {"project_id":"${project}","projection":"tickets","tickets":["task-A"]}\n\n`;
        return new Response(new ReadableStream({
          start(controller) { controller.enqueue(new TextEncoder().encode(frame)); controller.close(); },
        }), {status: 200, headers: {"Content-Type": "text/event-stream"}});
      }
      return new Response("{}", {status: 200, headers: {"Content-Type": "application/json"}});
    });
    const app = {
      state: {surface: "project", project, projects: [{id: project, selector}]},
      session: {
        active: true,
        bootstrap: async () => ({projects: [{id: project, selector}], events_covered: true, event_cursor: "c0"}),
        protect: async (_signal, fn) => fn(),
      },
      cache: {clear() {}, invalidate() {}},
      main: {paths: () => [], load: async () => true, invalidateFacets() {}, page: null},
      detail: {
        view: {kind: "ticket", project, id: "task-B"},
        paths: () => [`/v1/projects/${selector}/tickets/task-B`],
        touches,
        clear() {},
        load: async () => { detailLoads += 1; return true; },
      },
      core: {decodeBootstrap: x => x, decodeProjects: x => x, decodeChange: x => x},
      adopt() {}, status() {}, markStale() {}, notify() {}, abort() {},
    };
    const workspace = new Workspace(app);
    await workspace.bootstrap(true); // initial detail.load => 1
    for (let attempt = 0; attempt < 100 && workspace.frontier.applied !== "c1"; attempt++) {
      await new Promise(resolve => setTimeout(resolve, 10));
    }
    assert.equal(workspace.frontier.applied, "c1", "both cases wait for live reconciliation");
    workspace.stop();
    t.mock.restoreAll();
    return detailLoads;
  };
  const withHook = await runCase(batch => batch.tickets?.get(selector)?.has("task-A") === true);
  const withoutHook = await runCase(() => false);
  assert.equal(withHook, 2, "initial load + live prerequisite refresh via detail.touches(batch)");
  assert.equal(withoutHook, 1, "initial load only when detail.touches(batch) returns false");
});

test("the browser and desktop navigate directly even when an old host offers a page switch", t => {
  const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
  assert.doesNotMatch(html, /id="(?:versions|native-page)"|aria-label="Page version"/);
  const before = window.__checklistHost;
  t.after(() => { window.__checklistHost = before; });
  const calls = [], visits = [], go = next => visits.push(next);
  const state = {projects: [{id: "p", name: "Alpha"}], project: "p", reviews: new Map([["p", {isShown: true, count: 1}]])};
  const tabs = ["tickets", "epics", "media", "info"];
  for (const capabilities of [null, ["ticket_selection", "open_project"], ["native_page"], ["ticket_selection", "open_project", "native_page"]]) {
    window.__checklistHost = capabilities && {version: 1, capabilities, request: async kind => calls.push(kind)};
    for (const tab of tabs) {
      renderTabs({...state, surface: "project", tab}, go);
      assert.equal(ui.tabs.hidden, false);
      assert.deepEqual(ui.tabs.querySelectorAll("button").map(node => node.dataset.key), tabs.map(id => "tab:" + id));
      const current = ui.tabs.querySelector("[aria-current]");
      assert.equal(current.dataset.key, "tab:" + tab);
      current.listeners.get("click")[0]();
      assert.deepEqual(visits.pop(), {surface: "project", project: "p", tab});
    }
    for (const surface of ["overview", "activity", "agents", "all", "inbox"]) {
      renderTabs({...state, surface}, go);
      renderRail({...state, surface}, go);
      assert.equal(ui.tabs.hidden, true);
      assert.equal(ui.tabs.childNodes.length, 0);
      const current = ui.workspaceNav.querySelector("[aria-current]");
      assert.equal(current.dataset.key, "nav:" + surface);
      current.listeners.get("click")[0]();
      assert.deepEqual(visits.pop(), {surface});
    }
  }
  assert.deepEqual(calls, []);
});
