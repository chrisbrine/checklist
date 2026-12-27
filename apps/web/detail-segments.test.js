import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {DetailSegmentRegistry, DetailSegmentState, renderDetailSegments, ticketDetailSegments, ticketSegmentCounts, triageDetailSegments} = await import("./detail-segments.js");
const {glyph, ticketStateMark, ticketStates} = await import("./glyphs.js");
const {renderTabs, ui} = await import("./layout.js");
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
    let resolveLoad;
    const loaded = new Promise(resolve => { resolveLoad = resolve; });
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
        load: async () => { detailLoads += 1; resolveLoad(); return true; },
      },
      core: {decodeBootstrap: x => x, decodeProjects: x => x, decodeChange: x => x},
      adopt() {}, status() {}, markStale() {}, notify() {}, abort() {},
    };
    const workspace = new Workspace(app);
    await workspace.bootstrap(true); // initial detail.load => 1
    if (touches({tickets: new Map([[selector, new Map([["task-A", null]])]])})) {
      await Promise.race([loaded, new Promise(resolve => setTimeout(resolve, 200))]);
      await new Promise(resolve => setTimeout(resolve, 40));
    } else {
      await new Promise(resolve => setTimeout(resolve, 80));
    }
    workspace.stop();
    t.mock.restoreAll();
    return detailLoads;
  };
  const withHook = await runCase(batch => batch.tickets?.get(selector)?.has("task-A") === true);
  const withoutHook = await runCase(() => false);
  assert.equal(withHook, 2, "initial load + live prerequisite refresh via detail.touches(batch)");
  assert.equal(withoutHook, 1, "initial load only when detail.touches(batch) returns false");
});

test("Shared | Native switch stays hidden in browser, shows on Media for Media host, and shows on Tickets/Epics for Tickets host", t => {
  const before = window.__checklistHost;
  t.after(() => { window.__checklistHost = before; });
  const makeState = (surface, tab) => ({surface, project: "p", tab, reviews: new Map([["p", {isShown: true, count: 1}]])});

  window.__checklistHost = undefined;
  renderTabs(makeState("project", "tickets"), () => {});
  assert.equal(ui.versions.hidden, true);

  window.__checklistHost = {version: 1, capabilities: ["native_page"], request: async () => {}};
  renderTabs(makeState("project", "media"), () => {});
  assert.equal(ui.versions.hidden, false);
  renderTabs(makeState("project", "tickets"), () => {});
  assert.equal(ui.versions.hidden, true);

  window.__checklistHost = {version: 1, capabilities: ["native_page", "ticket_selection"], request: async () => {}};
  renderTabs(makeState("project", "tickets"), () => {});
  assert.equal(ui.versions.hidden, false);
  renderTabs(makeState("project", "epics"), () => {});
  assert.equal(ui.versions.hidden, false);
  renderTabs(makeState("all", "tickets"), () => {});
  assert.equal(ui.versions.hidden, false);
  renderTabs(makeState("project", "info"), () => {});
  assert.equal(ui.versions.hidden, true);
});
