import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {openRequestInInbox} from "./detail-links.js";
import {Workspace} from "./live.js";
import {CapabilityRefused, ReadRefused} from "./read.js";
import {projectSelector} from "./routes.js";

installDom();
const {App} = await import("./app.js");
const {loadIntegrations} = await import("./integrations-view.js");
const {ui} = await import("./layout.js");
const {workspaceInfo} = await import("./workspace-info.js");
const {WorkspacePages} = await import("./workspace-pages.js");
const {OwnerWrites} = await import("./write-view.js");
const {startAdmin} = await import("./workspace-admin.js");
const {useHost} = await import("./host.js");

const {core} = await loadWebCore();
const flush = () => new Promise(resolve => setImmediate(resolve));
const sseResponse = text => new Response(new ReadableStream({
  start(ctrl) { ctrl.enqueue(new TextEncoder().encode(text)); ctrl.close(); },
}), {status: 200, headers: {"Content-Type": "text/event-stream"}});

test("CL-1000: workspace-admin reconnects on clean 60s SSE EOF and fails on AccessRequired", async t => {
  const prevHost = window.__checklistHost;
  const prevHead = document.head;
  const prevAddListener = window.addEventListener;
  let sseCalls = 0;
  let adminFailed = false;
  document.head = {append: node => { node.onload?.(); }};
  window.addEventListener = () => {};
  window.__checklistHost = {
    version: 1,
    capabilities: ["admin_v1", "admin_read", "admin_draft", "admin_propose"],
    request: async kind => {
      if (kind !== "admin_read") return {};
      return {
        area: "settings", schema: "1", snapshot: "A251FFDE-35BE-4F0C-A922-DAA70AA11288",
        payload: JSON.stringify({display: {title: "P", section: "identity", sections: [], groups: []}, drafts: {}, proposals: [], status: "ready", message: ""}),
      };
    },
  };
  let resolveThird;
  const thirdSeen = new Promise(resolve => { resolveThird = resolve; });
  useHost({
    kind: "desktop",
    capabilities: {version: "1", start: {surface: "administration", area: "settings"}, requests: ["admin_read", "admin_draft", "admin_propose"]},
    request: async kind => { if (kind === "failed") adminFailed = true; },
    fetch: async () => {
      sseCalls += 1;
      if (sseCalls === 1) return sseResponse("event: ready\nid: c1\ndata: {}\n\n");
      if (sseCalls === 2) return sseResponse("event: ready\nid: c2\ndata: {}\n\n");
      resolveThird();
      return new Response(null, {status: 401});
    },
  });
  t.mock.timers.enable({apis: ["setTimeout"]});
  try {
    const started = await startAdmin();
    assert.equal(started, true);
    await flush();
    await flush();
    assert.equal(adminFailed, false, "clean SSE EOF must not fail admin page");
    t.mock.timers.tick(1300);
    await flush();
    await flush();
    assert.equal(sseCalls, 2, "reconnected after clean SSE EOF");
    assert.equal(adminFailed, false);
    t.mock.timers.tick(5000);
    await thirdSeen;
    await flush();
    await flush();
    assert.equal(adminFailed, true, "AccessRequired (401) still fails the admin page");
  } finally {
    document.head = prevHead;
    window.addEventListener = prevAddListener;
    window.__checklistHost = prevHost;
    useHost(null);
  }
});

test("CL-1000: live.js halts on terminal errors, recheck cancels pending retry, and applyProjects reloads icon and clears Reader.#missing", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const app = new App({...core, decodeProjects: text => text}, () => {});
  const ws = new Workspace(app);
  app.session = {active: true, csrfToken: null, generation: 1, protect: async (_signal, fn) => fn()};
  const sel = projectSelector("p1");
  const proj = {id: "p1", selector: sel, name: "P1", tickets_readable: true};
  app.state.projects = [proj];
  const projectsJson = JSON.stringify({projects: [proj], has_more: false, next_cursor: null});
  t.mock.method(globalThis, "fetch", async () => new Response(projectsJson, {status: 200, headers: {"Content-Type": "application/json"}}));

  // Terminal error (CapabilityRefused) must NOT schedule infinite retries.
  let mainCalls = 0;
  app.main.paths = () => [`/v1/projects/${sel}/tickets`];
  app.main.load = async () => { mainCalls += 1; throw new CapabilityRefused("tickets_read", `/v1/projects/${sel}/tickets`); };
  ws.recheck();
  await flush();
  await flush();
  assert.equal(mainCalls, 1);
  t.mock.timers.tick(60000);
  await flush();
  assert.equal(mainCalls, 1, "terminal error halted without retrying");

  // Transient error schedules #retry, and recheck() cancels it and reconciles immediately.
  let failOnce = true;
  app.main.load = async () => {
    mainCalls += 1;
    if (failOnce) { failOnce = false; throw new TypeError("network down"); }
    return true;
  };
  ws.recheck();
  await flush();
  await flush();
  assert.equal(mainCalls, 2);
  // Before backoff timer fires, recheck() immediately runs reconciliation.
  ws.recheck();
  await flush();
  await flush();
  assert.equal(mainCalls, 3);
  t.mock.timers.tick(60000);
  await flush();
  assert.equal(mainCalls, 3, "old retry timer was canceled by recheck()");

  // applyProjects clears Reader.#missing and reloads the active project's icon.
  let iconReloaded = null;
  let readerCleared = 0;
  app.reader.clear = () => { readerCleared += 1; };
  app.loadIcon = id => { iconReloaded = id; };
  app.state.surface = "project";
  app.state.project = "p1";
  app.applyProjects([proj]);
  assert.equal(readerCleared, 1);
  assert.equal(iconReloaded, "p1");
});

test("CL-1000: live.js unhalts on navigation/filter/detail close and ignores unrelated SSE frames while halted", async t => {
  t.mock.timers.enable({apis: ["setTimeout"]});
  const sel1 = projectSelector("p1"), sel2 = projectSelector("p2");
  const projects = [
    {id: "p1", selector: sel1, name: "P1", tickets_readable: true},
    {id: "p2", selector: sel2, name: "P2", tickets_readable: true},
  ];
  const app = new App({...core, decodeProjects: text => text, decodeChange: text => text}, () => {});
  const ws = new Workspace(app);
  app.session = {active: true, csrfToken: null, generation: 1, protect: async (_signal, fn) => fn()};
  app.state.projects = projects;
  app.state.surface = "project";
  app.state.project = "p1";
  const projectsJson = JSON.stringify({projects, has_more: false, next_cursor: null});
  t.mock.method(globalThis, "fetch", async () => new Response(projectsJson, {status: 200, headers: {"Content-Type": "application/json"}}));

  const seen = [];
  app.main.paths = () => [`/v1/projects/${app.state.project === "p1" ? sel1 : sel2}/tickets`];
  app.main.load = async mode => {
    seen.push([app.state.project, mode]);
    if (app.state.project === "p1") throw new ReadRefused(400, "INVALID_INPUT", `/v1/projects/${sel1}/tickets`);
    return true;
  };

  // 1. Terminal 400 on p1 halts SSE reconciliation.
  ws.receive({type: "change", cursor: "c1"}, JSON.stringify({project_id: "p1", projection: "tickets"}));
  t.mock.timers.tick(500);
  await flush();
  assert.deepEqual(seen, [["p1", "passive"]]);
  ws.receive({type: "change", cursor: "c2"}, JSON.stringify({project_id: "p1", projection: "tickets"}));
  t.mock.timers.tick(5000);
  await flush();
  assert.equal(seen.length, 1, "still halted on broken p1");

  // 2. Navigating to healthy p2 via app.go() unhalts and SSE tickets changes on p2 reconcile cleanly.
  await app.go({surface: "project", project: "p2", tab: "tickets"});
  await flush();
  const afterGo = seen.length;
  ws.receive({type: "change", cursor: "c3"}, JSON.stringify({project_id: "p2", projection: "tickets"}));
  t.mock.timers.tick(500);
  await flush();
  assert.equal(seen.length, afterGo + 1, "SSE change on healthy p2 reconciled after app.go()");
  assert.deepEqual(seen.at(-1), ["p2", "passive"]);

  // 3. A failure that is no definite refusal gets bounded quick retries. After them the list is read once a minute (CL-1026), and unrelated SSE frames must NOT retrigger it.
  app.state.project = "p1";
  let p1Loads = 0;
  app.main.load = async () => { p1Loads += 1; throw new ReadRefused(413, "RESULT_TOO_LARGE", `/v1/projects/${sel1}/tickets`); };
  app.onFailed(new ReadRefused(413, "RESULT_TOO_LARGE", `/v1/projects/${sel1}/tickets`));
  for (let step = 0; step < 4; step += 1) { t.mock.timers.tick(10000); await flush(); await flush(); }
  assert.equal(p1Loads, 4, "bounded retries (<= 3 retries after initial) before the long pause");
  ws.receive({type: "change", cursor: "c4"}, JSON.stringify({project_id: "p2", projection: "tickets"}));
  t.mock.timers.tick(59000);
  await flush();
  assert.equal(p1Loads, 4, "an unrelated SSE frame does not end the pause");

  // 4. Explicit projects SSE frame DOES unhalt, and app.filter() / detail.close() also unhalt.
  ws.receive({type: "change", cursor: "c5"}, JSON.stringify({project_id: "p1", projection: "projects"}));
  t.mock.timers.tick(500);
  await flush();
  assert.equal(p1Loads, 5, "explicit projects SSE frame unhalted reconciliation");

  // Halt again with terminal 400, then verify detail.close() unhalts for healthy p2.
  app.main.load = async () => {
    if (app.state.project === "p1") throw new ReadRefused(400, "INVALID_INPUT", `/v1/projects/${sel1}/tickets`);
    p1Loads += 1;
    return true;
  };
  ws.recheck();
  await flush();
  await flush();
  app.state.project = "p2";
  app.detail.close();
  ws.receive({type: "change", cursor: "c6"}, JSON.stringify({project_id: "p2", projection: "tickets"}));
  t.mock.timers.tick(500);
  await flush();
  assert.equal(p1Loads, 6, "detail.close() unhalted reconciliation");
});

test("CL-1000: DetailPane aborts openMessage on closeMessage, guards stale section/received completions, and handles null data", async () => {
  const app = new App(core, () => {});
  const pane = app.detail;
  const viewA = {kind: "session", project: "p1", id: "s1", title: "S1", row: {id: "s1", project_id: "p1", label: "Agent"}};
  pane.view = viewA;
  pane.received = {rows: [], next: "c2", status: "ready"};

  // 1. closeMessage() aborts in-flight openMessage() so late text never overwrites null.
  let releaseText;
  let capturedSignal = null;
  app.reader.text = (_path, signal) => {
    capturedSignal = signal;
    return new Promise(resolve => { releaseText = resolve; });
  };
  const opening = pane.openMessage({message_id: "m1"});
  assert.equal(capturedSignal.aborted, false);
  pane.closeMessage();
  assert.equal(capturedSignal.aborted, true);
  releaseText("late secret message");
  await opening;
  assert.equal(pane.message, null);

  // 2. Stale moreReceived() resolving after view switch does not mutate the new view.
  let releasePage;
  app.reader.page = () => new Promise(resolve => { releasePage = resolve; });
  const more = pane.moreReceived();
  pane.view = {kind: "ticket", project: "p1", id: "t1", title: "T1"};
  pane.received = null;
  releasePage({reset: false, data: {rows: [{id: "stale"}], has_more: false, next_cursor: null}});
  await more;
  assert.equal(pane.received, null);

  // 3. loadSection with null this.data does not crash while loading or on completion.
  pane.data = null;
  app.reader.page = async () => ({reset: false, data: {rows: [], has_more: false, next_cursor: null}});
  await assert.doesNotReject(() => pane.loadSection("relations", false));
});

test("CL-1000: openRequestInInbox awaits async app.go and OwnerWrites forwards signal to writeText", async () => {
  const events = [];
  let releaseGo;
  const pane = {
    app: {
      state: {surface: "project"},
      go: () => new Promise(resolve => {
        events.push("go:start");
        releaseGo = () => { pane.app.state.surface = "inbox"; events.push("go:done"); resolve(); };
      }),
      open: view => events.push(`open:${view.project}:${view.id}`),
    },
  };
  const promise = openRequestInInbox(pane, {project_id: "p1", id: "req-1", status: "open"});
  assert.deepEqual(events, ["go:start"]);
  releaseGo();
  await promise;
  assert.deepEqual(events, ["go:start", "go:done", "open:p1:req-1"]);

  // OwnerWrites passes signal through to writeText: aborting mid-body cancels reading.
  const app = new App(core, () => {});
  const writes = new OwnerWrites(app);
  app.session = {active: true, csrfToken: "csrf", generation: 1};
  app.state.projects = [{id: "p1", selector: projectSelector("p1"), name: "P1", writable_actions: ["message_send"]}];
  useHost({
    kind: "browser",
    write: async ({signal}) => ({
      ok: true, status: 200,
      headers: new Headers({"Content-Type": "application/json"}),
      text: () => new Promise((_res, rej) => { signal.addEventListener("abort", () => rej(new DOMException("Aborted", "AbortError"))); }),
    }),
    decodeReceipt: () => ({}),
  });
  try {
    const submitting = writes.submit("k1", "message_send", "p1", {task_id: "t1", body: "hi"}, () => {});
    await flush();
    writes.clear();
    const res = await submitting;
    assert.equal(res, null);
  } finally {
    useHost(null);
  }
});

test("CL-1000: passive refreshes skip pane.clear on WorkspacePages and Integrations, and workspaceInfo wires MediaShelf onError", async t => {
  const app = new App(core, () => {});
  app.state.projects = [{id: "p1", selector: projectSelector("p1"), name: "P1", tickets_readable: true}];
  app.state.surface = "overview";
  app.reader.json = async () => ({data: {groups: {}, projects: [], working: [], results: [], completed: []}});

  let clears = 0;
  const fakePane = {app, page: null, lane: {abort() {}}, clear() { clears += 1; }};
  const pages = new WorkspacePages(app, {active: false, can: () => false});
  await pages.load(fakePane, {kind: "overview"}, "enter");
  assert.equal(clears, 1);
  await pages.load(fakePane, {kind: "overview"}, "passive");
  assert.equal(clears, 1, "passive refresh of same workspace page skips pane.clear()");
  pages.clear();

  // Integrations passive refresh skips pane.clear() when already showing integrations.
  app.state.surface = "integrations";
  const intBody = JSON.stringify({schema_version: 1, accounts: [], links: [], providers: [], has_more: false, next_cursor: null});
  t.mock.method(globalThis, "fetch", async () => new Response(intBody, {status: 200, headers: {"Content-Type": "application/json"}}));
  const ac = new AbortController();
  await loadIntegrations(fakePane, ac.signal, "enter");
  assert.equal(clears, 2);
  await loadIntegrations(fakePane, ac.signal, "passive");
  assert.equal(clears, 2, "passive refresh of integrations skips pane.clear()");

  // workspaceInfo wires onMediaError to its MediaShelf.
  let mediaErrors = 0;
  const infoRoot = document.createElement("div");
  const info = workspaceInfo(infoRoot, {
    project: "p1",
    reader: {
      json: async path => {
        if (path.includes("/policy")) return {data: {item: {revision: "1", text: "", rules: [], roles: [], allowed_providers: []}}};
        if (path.includes("/taxonomy")) return {data: {item: {revision: "1", statuses: [], tags: []}}};
        return {data: {item: {
          id: "p1", selector: projectSelector("p1"), name: "P1", revision: "1", archived: false, pinned_decisions: [],
          icon: {object_id: "i", version: "1", sha256: "a".repeat(64), media_type: "image/png", size: "12"},
        }}};
      },
    },
    desktop: null, openProject() {}, onAccessLost() {}, onMediaError: () => { mediaErrors += 1; },
  });
  await info.ready;
  const img = infoRoot.querySelector("img");
  assert.ok(img, "project icon rendered");
  img.setAttribute("src", "/v1/web/projects/p1/icon/i?object_version=1");
  for (const fn of img.listeners.get("error") ?? []) fn();
  assert.equal(mediaErrors, 1);
  info.dispose();
  assert.ok(new ReadRefused(400, "INVALID_INPUT", "/x") instanceof Error);
});
