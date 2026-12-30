import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {join} from "node:path";
import {test} from "node:test";
import {pathToFileURL} from "node:url";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore, packageDirectory} from "./testing/web-core.js";
import {isUnfilteredTickets} from "./navigation.js";
import {PageHost} from "./needs-you-host.js";
import {parseRichText} from "./rich-text.js";
import {projectSelector} from "./routes.js";

installDom();
const {App} = await import("./app.js");
const {NeedsYouPage} = await import("./needs-you.js");
const {TextFileInspector} = await import("./detail-view.js");
const {ui} = await import("./layout.js");
const {Popover} = await import("./popover.js");
const {MediaShelf} = await import("./project-view.js");
const {clearTakeCanvasSurface} = await import("./take-canvas.js");
const {openRowMenu} = await import("./ticket-row.js");
const {prepareTicketsRender} = await import("./ticket-views.js");
const {renderMainPane} = await import("./main-render.js");
const {offerHostCommands} = await import("./ticket-select.js");
const {workspaceOverview} = await import("./workspace-overview.js");
const {overviewView} = await import("./workspace-overview-view.js");
const {WorkspacePages} = await import("./workspace-pages.js");
const {Workspace} = await import("./live.js");
const {AccessRequired} = await import("./read.js");

const {core} = await loadWebCore();
const {clearSharedSurface, createTakePlayer} = await import(pathToFileURL(join(packageDirectory(), "webcodecs-player.js")).href);
const flush = () => new Promise(resolve => setImmediate(resolve));
const waitFor = async (ready, label, ms = 2000) => {
  const until = Date.now() + ms;
  while (!ready() && Date.now() < until) await flush();
  assert.equal(Boolean(ready()), true, label);
};

test("CL-1000: Needs You PageHost restores previous __checklistPage and Tickets/Epics recover if overwritten", () => {
  const prev = window.__checklistPage;
  const prevHost = window.__checklistHost;
  try {
    const desk = {version: 1, capabilities: ["request_selection", "find", "tickets_list_v1"], request: () => Promise.resolve({})};
    window.__checklistHost = desk;
    const original = Object.freeze({version: 1, find: () => "tickets", setTextScale() {}});
    window.__checklistPage = original;

    const host = new PageHost(window);
    const offered = {refresh() {}, move() {}, select() {}, find: () => "needs-you", showField() {}, draft() {}};
    host.offer(offered, window);
    assert.notEqual(window.__checklistPage, original);
    assert.equal(window.__checklistPage.find(), "needs-you");
    host.restore(window);
    assert.equal(window.__checklistPage, original);

    // NeedsYouPage.clear() also invokes host.restore() once active.
    const ny = new NeedsYouPage({state: {projects: []}});
    ny.drawing.start();
    ny.host.offer(offered, window);
    assert.notEqual(window.__checklistPage, original);
    ny.clear();
    assert.equal(window.__checklistPage, original);

    // Even if overwritten externally without restore(), Tickets and Epics re-offer their desktop commands.
    let ticketsOffered = 0;
    const fakePane = {
      host: {available: true},
      _offeredPage: original,
      heights: {syncEnvironment() {}, captureAnchor: () => null},
      app: {state: {surface: "project", project: "p1", tab: "tickets", projects: []}, main: {}, detail: {view: null, close() {}, back() {}}},
    };
    window.__checklistPage = Object.freeze({version: 1, find: () => "foreign"});
    prepareTicketsRender(fakePane, "enter", {isNarrow: false}, ui.list, ui.main, p => {
      ticketsOffered += 1;
      p._offeredPage = Object.freeze({version: 1, find: () => "re-offered"});
      window.__checklistPage = p._offeredPage;
    });
    assert.equal(ticketsOffered, 1);
    assert.equal(window.__checklistPage.find(), "re-offered");

    // Epics surface via renderMainPane re-offers when __checklistPage !== pane._offeredPage.
    window.__checklistPage = Object.freeze({version: 1, find: () => "foreign-again"});
    const app = new App(core, () => {});
    app.state.projects = [{id: "p1", name: "P1", selector: projectSelector("p1"), tickets_readable: true}];
    app.state.surface = "project";
    app.state.project = "p1";
    app.state.tab = "epics";
    app.main.page = {kind: "epics", data: {rows: []}};
    renderMainPane(app.main, "enter");
    assert.ok(app.main._offeredPage);
    assert.equal(window.__checklistPage, app.main._offeredPage);
    assert.equal(typeof offerHostCommands, "function");
  } finally {
    window.__checklistPage = prev;
    window.__checklistHost = prevHost;
  }
});

test("CL-1000: TextFileInspector.teardown zeroes protected bytes and aborts late loads", async () => {
  const prevCreate = document.createElement;
  document.createElement = tag => {
    const node = prevCreate.call(document, tag);
    if (tag === "dialog") { node.showModal = () => { node.open = true; }; node.close = () => { node.open = false; }; }
    return node;
  };
  try {
    const secret = new TextEncoder().encode("top-secret-ticket-body");
    const digest = createHash("sha256").update(secret).digest("hex");
    const copy = new Uint8Array(secret);
    const inspector = new TextFileInspector();
    inspector.show({label: "notes.txt", path: "/v1/files/1", sha256: digest, size: secret.byteLength}, null, {
      fetcher: async () => ({ok: true, status: 200, arrayBuffer: async () => copy.buffer}),
    });
    await waitFor(() => document.body.querySelector(".inspector-text-stage") !== null, "text inspector must finish verifying file");
    assert.equal(inspector.open, true);
    assert.ok(copy.some(b => b !== 0));
    inspector.teardown();
    assert.equal(inspector.open, false);
    assert.equal(copy.every(b => b === 0), true, "teardown must zero protected byte buffer in place");

    // 1. Aborting before fetch resolves cancels before reading the response body.
    let releaseFetch, arrayBufferRead = false;
    const pending = new Promise(resolve => { releaseFetch = resolve; });
    inspector.show({label: "late.txt", path: "/v1/files/2", sha256: digest, size: secret.byteLength}, null, {
      fetcher: () => pending,
    });
    inspector.teardown();
    releaseFetch({ok: true, status: 200, arrayBuffer: async () => { arrayBufferRead = true; return new Uint8Array(secret).buffer; }});
    await flush();
    await flush();
    assert.equal(inspector.open, false);
    assert.equal(arrayBufferRead, false, "aborted fetch must not read response body");

    // 2. Aborting while arrayBuffer() is in flight zeroes the returned bytes deterministically (no timer sleep).
    let releaseBody, resolveBodyDone;
    const bodyDone = new Promise(resolve => { resolveBodyDone = resolve; });
    const lateCopy = new Uint8Array(secret);
    inspector.show({label: "late-body.txt", path: "/v1/files/3", sha256: digest, size: secret.byteLength}, null, {
      fetcher: async () => ({
        ok: true, status: 200,
        arrayBuffer: () => new Promise(resolve => { releaseBody = () => { resolve(lateCopy.buffer); resolveBodyDone(); }; }),
      }),
    });
    await waitFor(() => typeof releaseBody === "function", "in-flight arrayBuffer must start before teardown");
    inspector.teardown();
    releaseBody();
    await bodyDone;
    await waitFor(() => lateCopy.every(b => b === 0), "late aborted load must zero protected byte buffer");
    assert.equal(inspector.open, false);
  } finally {
    document.createElement = prevCreate;
  }
});

async function withPopoverDom(run) {
  const prevCreate = document.createElement;
  document.createElement = tag => {
    const node = prevCreate.call(document, tag);
    const origMatches = node.matches.bind(node);
    node.matches = sel => (sel === ":popover-open" ? Boolean(node._popOpen) : origMatches(sel));
    node.showPopover = () => {
      node._popOpen = true;
      for (const fn of node.listeners.get("beforetoggle") ?? []) fn({newState: "open"});
      for (const fn of node.listeners.get("toggle") ?? []) fn({newState: "open"});
    };
    node.hidePopover = () => {
      node._popOpen = false;
      for (const fn of node.listeners.get("toggle") ?? []) fn({newState: "closed"});
    };
    return node;
  };
  try { return await run(); } finally { document.createElement = prevCreate; }
}

test("CL-1000: App.wipe clears rail search/archived hosts, browser row menu, Popover anchor, and shared OffscreenCanvas", async () => {
  const prevOffscreen = globalThis.OffscreenCanvas, prevImageData = globalThis.ImageData, created = [];
  globalThis.ImageData = class { constructor(w, h) { this.width = w; this.height = h; } };
  globalThis.OffscreenCanvas = class {
    constructor(width, height) { this.width = width; this.height = height; created.push(this); }
    getContext() { return {clearRect() {}, drawImage() {}, putImageData() {}}; }
    transferToImageBitmap() { return {width: this.width, height: this.height, close() {}}; }
  };
  try {
    await withPopoverDom(async () => {
      const app = new App(core, () => {});
      app.state.projects = Array.from({length: 12}, (_, i) => ({id: `p${i}`, selector: projectSelector(`p${i}`), name: `Project ${i}`, tickets_readable: true}));
      app.main.rail.mount(app);
      app.paintRail();
      const rail = document.getElementById("rail");
      const searchHost = rail.querySelector(".rail-search-host"), archivedHost = rail.querySelector(".rail-archived-host");
      assert.ok(searchHost && searchHost.childNodes.length > 0 && !searchHost.hidden);
      assert.ok(archivedHost && archivedHost.childNodes.length > 0);

      const anchor = document.createElement("button");
      document.body.append(anchor);
      const pop = new Popover({name: "test-pop", label: "Test"}, () => []);
      pop.bind(anchor); pop.clear(); pop.open();
      assert.equal(pop.isOpen, false);

      openRowMenu({id: "t1", project_id: "p0", key: "CL-1", title: "Secret"}, anchor, {host: null, onSelect() {}, announce() {}});
      const rowMenu = document.body.querySelector(".row-menu-pop");
      assert.ok(rowMenu && rowMenu.matches(":popover-open"), "browser row menu opened");
      assert.match(rowMenu.textContent, /Open.*Copy key.*CL-1/);

      const canvas = {width: 4, height: 4};
      canvas.getContext = () => ({canvas, clearRect() {}, drawImage() {}});
      const player = await createTakePlayer(
        [{canvas, bytes: new Uint8Array([1]), filename: "a.mp4", target: "t1"}],
        {rate: 24, hostFrameFallback: async () => [new ImageData(4, 4), new ImageData(4, 4)]},
      );
      player.seek(0);
      assert.ok(created.length >= 1 && created[0].width > 0);
      app.wipe("Signed out");
      assert.deepEqual([ui.projects.childNodes.length, archivedHost.childNodes.length, searchHost.childNodes.length, searchHost.hidden], [0, 0, 0, true]);
      assert.equal(rowMenu.matches(":popover-open"), false, "app.wipe() closes browser row menu");
      assert.equal(rowMenu.childNodes.length, 0, "app.wipe() empties browser row menu DOM");
      assert.deepEqual([created[0].width, created[0].height], [0, 0]);
      anchor.remove(); rowMenu.remove();
      clearTakeCanvasSurface(); clearSharedSurface(); player.dispose();
    });
  } finally {
    globalThis.OffscreenCanvas = prevOffscreen;
    globalThis.ImageData = prevImageData;
  }
});

test("CL-1000: webcodecs-player seek wraps unequal clip frame counts without RangeError", async () => {
  const prevOffscreen = globalThis.OffscreenCanvas;
  const prevImageData = globalThis.ImageData;
  globalThis.ImageData = class { constructor(w, h, idx) { this.width = w; this.height = h; this.idx = idx; } };
  globalThis.OffscreenCanvas = class {
    constructor(width, height) { this.width = width; this.height = height; this.last = null; }
    getContext() { return {clearRect() {}, drawImage() {}, putImageData: img => { this.last = img; }}; }
    transferToImageBitmap() { const idx = this.last?.idx; return {idx, width: this.width, height: this.height, close() {}}; }
  };
  try {
    const drawn = [];
    const makeCanvas = id => {
      const c = {width: 8, height: 8};
      c.getContext = () => ({canvas: c, clearRect() {}, drawImage: img => drawn.push([id, img.idx])});
      return c;
    };
    const makeFrames = n => Array.from({length: n}, (_, idx) => new ImageData(8, 8, idx));
    const player = await createTakePlayer([
      {canvas: makeCanvas("short"), bytes: new Uint8Array([1]), filename: "s.mp4", target: "s"},
      {canvas: makeCanvas("long"), bytes: new Uint8Array([2]), filename: "l.mp4", target: "l"},
    ], {rate: 24, hostFrameFallback: async ({target}) => makeFrames(target === "s" ? 3 : 10)});
    assert.equal(player.count, 10);
    player.seek(7);
    assert.deepEqual(drawn.slice(-2), [["short", 1], ["long", 7]]);
    assert.throws(() => player.seek(-1), RangeError);
    player.dispose();
    clearSharedSurface();
  } finally {
    globalThis.OffscreenCanvas = prevOffscreen;
    globalThis.ImageData = prevImageData;
  }
});

test("CL-1000: MediaShelf unblocks when in-flight image detaches and deduplicates waiting queue", async () => {
  const shelf = new MediaShelf();
  const s1 = shelf.image("k1", "/img/1", {}, () => null);
  const s2 = shelf.image("k2", "/img/2", {}, () => null);
  const img1 = s1.querySelector("img");
  const img2 = s2.querySelector("img");
  await flush();
  assert.equal(img1.getAttribute("src"), "/img/1");
  assert.equal(img2.getAttribute("src"), null);
  // Detach img1 while still in flight, then queue a revisit of k2 and a new image k3.
  Object.defineProperty(img1, "isConnected", {value: false, configurable: true});
  shelf.image("k2", "/img/2", {}, () => null);
  const s3 = shelf.image("k3", "/img/3", {}, () => null);
  const img3 = s3.querySelector("img");
  await flush();
  assert.equal(img1.dataset.pending, "/img/1", "detached in-flight image restores data-pending for revisit");
  assert.equal(img1.getAttribute("src"), null);
  assert.equal(img2.getAttribute("src"), "/img/2", "waiting image advances without permanent stall");
  for (const fn of img2.listeners.get("load") ?? []) fn();
  await flush();
  assert.equal(img3.getAttribute("src"), "/img/3");
  shelf.clear();
});

test("CL-1000: WorkspacePages onAccessLost triggers forgetNav and workspace.revoke on Overview and Info", async () => {
  const app = new App(core, () => {});
  const workspace = new Workspace(app);
  let revoked = 0;
  let forgot = 0;
  workspace.revoke = () => { revoked += 1; };
  app.forgetNav = () => { forgot += 1; };
  app.state.projects = [{id: "p1", selector: projectSelector("p1"), name: "P1", tickets_readable: true}];
  app.reader.json = async () => { throw new AccessRequired("Session ended"); };

  const pages = new WorkspacePages(app, {active: false, can: () => false});
  const fakePane = {clear() {}, lane: {abort() {}}};
  app.state.surface = "overview";
  await pages.load(fakePane, {kind: "overview"}, "enter");
  assert.equal(revoked, 1);
  assert.equal(forgot, 1);

  app.state.surface = "project";
  app.state.project = "p1";
  app.state.tab = "info";
  await pages.load(fakePane, {kind: "info"}, "enter");
  assert.equal(revoked, 2);
  assert.equal(forgot, 2);
  pages.clear();
});

test("CL-1000: workspace-overview render() while result is null and overview-view missing projects do not throw", async () => {
  const root = document.createElement("div");
  let hang = false;
  const reqRow = {id: "r1", kind: "request", project_id: "p1", key: "CL-1", task_key: "CL-1", title: "Req", state: "open"};
  const initialRead = async query => {
    if (hang) return new Promise(() => {});
    if (query.surface === "summary") {
      return {schema_version: 1, tickets_page: {
        requests_available: true, tickets_available: true, overview_requests: [reqRow],
        overview_request_count: "1", overview_snoozed_count: "0", tasks: [], matched_count: "0", has_more: false, next_cursor: null,
      }};
    }
    return {schema_version: 1, workspace_version: 1, surface: "overview", groups: {
      project_counts: {rows: [{id: "p1", project_id: "p1", ticket_count: "2"}], total: "2", has_more: true, next_cursor: "c2", previous_cursor: null},
      needs_active: {rows: [], total: "0", has_more: false, next_cursor: null, previous_cursor: null},
    }};
  };
  const ov = workspaceOverview(root, {
    read: initialRead,
    openTicket() {}, openProject() {}, openInbox() {}, onAccessLost() {},
    projects: [{id: "p1", name: "P1"}],
  });
  await ov.ready;
  const showAllBtn = root.querySelector('[data-key="project_counts"]');
  const reqBtn = root.querySelector(".ov-request");
  const aside = root.querySelector("aside");
  assert.ok(showAllBtn && reqBtn && aside, "initial overview rendered request and Show all buttons");
  // Trigger focus() -> go(null) which sets result = null while leaving rendered DOM in place during pending load.
  hang = true;
  for (const fn of showAllBtn.listeners.get("click") ?? []) fn();
  // Clicking the request button calls preview() -> render() while result === null; clicking again calls closePreview(true) -> render().
  assert.doesNotThrow(() => { for (const fn of reqBtn.listeners.get("click") ?? []) fn(); });
  assert.equal(aside.hidden, false, "preview opened cleanly while result === null");
  assert.doesNotThrow(() => { for (const fn of reqBtn.listeners.get("click") ?? []) fn(); });
  assert.equal(aside.hidden, true, "closePreview(true) ran render() cleanly while result === null");
  ov.dispose();

  const ctx = {projects: new Map(), selected: null, text: "", visit: null, canClear: false,
    preview() {}, inbox() {}, focus() {}, openProject() {}, openTicket() {}, clear() {}, retry() {}};
  assert.deepEqual(overviewView(ctx, null), []);
  const nodes = overviewView(ctx, {
    summary: {requests: {rows: [{id: "r1", kind: "request", project_id: "missing-p", task_key: "CL-1", title: "Req", state: "open"}], total: "1"}},
    overview: {
      groups: {
        project_counts: {rows: [{project_id: "missing-p", ticket_count: "2"}], total: "1"},
        needs_active: {rows: [{id: "t1", project_id: "missing-p", key: "CL-1", title: "Work", group: "needs_active"}], total: "1"},
      },
      projects: [{project_id: "missing-p", ticket_count: "2"}],
      working: [{id: "t1", project_id: "missing-p", key: "CL-1", title: "Work", group: "needs_active"}],
      results: [], completed: [],
    },
  });
  assert.equal(nodes.some(n => n.classes?.has("ov-error") || n.querySelector?.(".ov-error")), false, "no error fallback nodes");
  const text = nodes.map(n => n.textContent).join(" | ");
  assert.match(text, /Owner requests.*CL-1.*Req/);
  assert.match(text, /Working now.*CL-1.*Work/);
  assert.match(text, /Projects.*Project.*2/);
});

test("CL-1000: isUnfilteredTickets checks all T2 filter fields and parseRichText ignores tables inside fences", () => {
  assert.equal(isUnfilteredTickets({status: "all", tag_ids: [], surface: "tickets"}), true);
  for (const patch of [
    {planned_assignee: "alice"}, {actual_assignee: "bob"}, {tag_ids: ["tag-1"]},
    {epic_id: "e1"}, {triage_id: "t1"}, {trash: true}, {surface: "trash"}, {surface: "archived"},
  ]) {
    assert.equal(isUnfilteredTickets({status: "all", ...patch}), false, JSON.stringify(patch));
  }

  const md = "```markdown\n| A | B |\n| --- | --- |\n| 1 | 2 |\n```\n\n| X | Y |\n| --- | --- |\n| 3 | 4 |";
  const {blocks} = parseRichText(md);
  assert.equal(blocks[0].type, "code");
  assert.match(blocks[0].source, /\| A \| B \|/);
  assert.equal(blocks[1].type, "table");
  assert.deepEqual(blocks[1].headers, ["X", "Y"]);
  assert.deepEqual(blocks[1].rows, [["3", "4"]]);

  const tilde = "~~~\n| C | D |\n| --- | --- |\n| 5 | 6 |\n~~~";
  const tildeParsed = parseRichText(tilde);
  assert.equal(tildeParsed.blocks.length, 1);
  assert.equal(tildeParsed.blocks[0].type, "code");
});
