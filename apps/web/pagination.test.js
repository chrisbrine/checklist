import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {extractNav, navToHash, parseNavHash, projectSelector} from "./routes.js";
import {arrange, triageDisclosureKey} from "./tickets-view.js";

installDom();
const {App} = await import("./app.js");
const {mergeRows, mergeTickets} = await import("./loader.js");
const {ui} = await import("./layout.js");
const {core, skip} = await loadWebCore();

const project = "project-alpha";
const projectB = "project-beta";
const projects = [
  {id: project, selector: projectSelector(project), name: "Alpha", tickets_readable: true},
  {id: projectB, selector: projectSelector(projectB), name: "Beta", tickets_readable: true},
];
const wrap = data => JSON.stringify({data});
const facets = {statuses: [], tags: [], epics: [], triages: [{id: "t1", project_id: project, name: "Pass 1"}]};

function makeTicket(id, key, status, triageId = null) {
  return {
    id, project_id: project, key, title: `Ticket ${key}`, revision: "1", status_id: status,
    status_name: status[0].toUpperCase() + status.slice(1), status_category: status, kind: null,
    readiness: "ready", priority: null, epic_id: null, triage_id: triageId,
    planned_assignee: null, actual_assignee: null, tags: [], archived: false, updated_at: null, order: null,
  };
}

function makeTriage(id, key, name, count) {
  return {
    id, project_id: project, key, name, purpose: "Purpose", revision: "1", archived: false,
    status_state: "mixed", status_name: null, member_count: String(count),
    orchestrator: {label: "Claude", provider: "claude", current: true},
  };
}

function makeTicketPage(units, {hasMore = false, cursor = null, matched = "3"} = {}) {
  return {
    schema_version: 1,
    tickets_page: {
      project_id: project, has_more: hasMore, next_cursor: cursor, facets, units,
      counts: {scoped: matched, matched, categories: [{category: "active", count: "1"}, {category: "queued", count: "2"}]},
    },
  };
}

function installStorage() {
  const map = new Map();
  let currentHash = "";
  globalThis.window.localStorage = {
    getItem: key => map.get(key) ?? null,
    setItem: (key, value) => { map.set(key, String(value)); },
    removeItem: key => { map.delete(key); },
    get length() { return map.size; },
  };
  globalThis.window.location = {
    pathname: "/",
    search: "",
    get hash() { return currentHash; },
    set hash(value) { currentHash = value; },
  };
  globalThis.window.history = {
    replaceState(_state, _title, url) {
      const idx = String(url).indexOf("#");
      currentHash = idx >= 0 ? String(url).slice(idx) : "";
    },
  };
  return {map, getHash: () => currentHash, setHash: value => { currentHash = value; }};
}

test("navigation persistence saves project/tab/view across refresh and never stores secrets, cursors or search text", {skip}, () => {
  const storage = installStorage();
  const app = new App(core, () => {});
  app.main.load = async () => true;
  app.loadIcon = async () => {};
  app.adopt(projects, false);
  app.go({surface: "project", project: projectB, tab: "epics"});
  assert.equal(storage.getHash(), `#project=${projectB}&tab=epics`);

  app.go({surface: "project", project, tab: "tickets"});
  app.filter({
    ...app.state.filters,
    text: "SECRET_QUERY_TEXT",
    assignee: "Alice",
    group: "epic",
    order: "updated_desc",
    status: "active",
    archived: true,
  });
  const storedRaw = storage.map.get("checklist.nav.v1");
  assert.ok(storedRaw, "saved nav in localStorage");
  assert.doesNotMatch(storedRaw + storage.getHash(), /SECRET_QUERY_TEXT|Alice|cursor|token/i);
  assert.deepEqual(extractNav(app.state), {
    surface: "project", project, group: "epic", order: "updated_desc", status: "active", archived: true,
  });

  // Simulate full browser refresh (pagehide wipes memory, new App boots from localStorage even when PWA drops hash).
  app.wipe("Closed");
  storage.setHash("");
  const reloaded = new App(core, () => {});
  reloaded.loadIcon = async () => {};
  reloaded.adopt(projects, false);
  assert.equal(reloaded.state.surface, "project");
  assert.equal(reloaded.state.project, project);
  assert.equal(reloaded.state.tab, "tickets");
  assert.equal(reloaded.state.filters.group, "epic");
  assert.equal(reloaded.state.filters.order, "updated_desc");
  assert.equal(reloaded.state.filters.status, "active");
  assert.equal(reloaded.state.filters.archived, true);
  assert.equal(reloaded.state.filters.text, "");

  // URL hash overrides localStorage when opening a direct link.
  storage.setHash(navToHash({surface: "project", project: projectB, tab: "info"}));
  assert.equal(parseNavHash(storage.getHash()).project, projectB);
  const linked = new App(core, () => {});
  linked.loadIcon = async () => {};
  linked.adopt(projects, false);
  assert.deepEqual([linked.state.surface, linked.state.project, linked.state.tab], ["project", projectB, "info"]);

  // Ungranted project falls back safely to All Tickets.
  storage.setHash("#project=revoked-project&tab=tickets");
  const fallback = new App(core, () => {});
  fallback.adopt(projects, false);
  assert.deepEqual([fallback.state.surface, fallback.state.project], ["all", null]);

  // Explicit auth refusal erases saved nav completely.
  fallback.forgetNav();
  assert.equal(storage.map.size, 0);
  assert.equal(storage.getHash(), "");
});

function createProjectApp() {
  installStorage();
  const app = new App(core, () => {});
  app.loadIcon = async () => {};
  app.adopt(projects, false);
  app.state.surface = "project";
  app.state.project = project;
  return app;
}

test("accumulated loadMore appends pages, merges split Triages, and passive refresh keeps all loaded pages", {skip}, async t => {
  const app = createProjectApp();

  const triage = makeTriage("t1", "AL-T1", "Pass 1", 2);
  const tk1 = makeTicket("k1", "AL-1", "active", "t1");
  const tk2 = makeTicket("k2", "AL-2", "queued", "t1");
  const loose = makeTicket("k3", "AL-3", "queued", null);
  const page1 = makeTicketPage([{kind: "triage", triage}, {kind: "ticket", ticket: tk1}], {hasMore: true, cursor: "c2", matched: "3"});
  const page2 = makeTicketPage([{kind: "ticket", ticket: tk2}, {kind: "ticket", ticket: loose}], {hasMore: false, cursor: null, matched: "3"});

  const seen = [];
  t.mock.method(globalThis, "fetch", async path => {
    seen.push(path);
    const body = path.includes("cursor=c2") ? page2 : page1;
    return new Response(wrap(body), {status: 200, headers: {"Content-Type": "application/json"}});
  });

  await app.main.load("enter");
  assert.equal(app.main.page.pagesLoaded, 1);
  assert.equal(app.main.next, "c2");
  assert.equal(ui.loadMore.hidden, false);

  await app.main.loadMore(true);
  assert.equal(app.main.page.pagesLoaded, 2);
  assert.equal(app.main.next, null);
  assert.equal(ui.loadMore.hidden, true);
  const arranged = arrange(app.main.page.data.tickets_page, "status");
  assert.equal(arranged.triages.length, 1);
  assert.deepEqual(arranged.triages[0].members.map(m => m.id), ["k1", "k2"]);
  assert.deepEqual(arranged.sections.map(s => [s.key, s.entries.map(e => e.id)]), [["queued", ["k3"]]]);

  // A passive refresh reads the first page. It leads to the known cursor, so both loaded pages stay.
  seen.length = 0;
  await app.main.load("passive");
  assert.equal(seen.length, 1);
  assert.equal(app.main.page.pagesLoaded, 2);
  assert.equal(arrange(app.main.page.data.tickets_page, "status").triages[0].members.length, 2);

  // Merge helpers deduplicate overlapping rows across pages.
  const dupMerged = mergeTickets(page1, page1);
  assert.equal(dupMerged.tickets_page.units.length, 2);
  const rowMerged = mergeRows(
    {rows: [{project_id: project, id: "e1"}], has_more: true, next_cursor: "x"},
    {rows: [{project_id: project, id: "e1"}, {project_id: project, id: "e2"}], has_more: false, next_cursor: null},
  );
  assert.deepEqual(rowMerged.rows.map(r => r.id), ["e1", "e2"]);
});

test("expanding a partially loaded unfiltered Triage automatically fetches its remaining members", {skip}, async t => {
  const app = createProjectApp();

  const triage = makeTriage("t1", "AL-T1", "Big Triage", 2);
  const tk1 = makeTicket("k1", "AL-1", "active", "t1");
  const tk2 = makeTicket("k2", "AL-2", "queued", "t1");
  const page1 = makeTicketPage([{kind: "triage", triage}, {kind: "ticket", ticket: tk1}], {hasMore: true, cursor: "c2", matched: "2"});
  const triageResp = {
    schema_version: 1, project_id: project, parent_id: "t1", triage,
    rows: [tk1, tk2], has_more: false, next_cursor: null,
  };

  const calls = [];
  t.mock.method(globalThis, "fetch", async path => {
    calls.push(path);
    if (path.includes("/triages?")) return new Response(wrap(triageResp), {status: 200, headers: {"Content-Type": "application/json"}});
    return new Response(wrap(page1), {status: 200, headers: {"Content-Type": "application/json"}});
  });

  await app.main.load("enter");
  assert.equal(arrange(app.main.page.data.tickets_page, "status", app.main.triageLoads).triages[0].members.length, 1);

  app.toggle(triageDisclosureKey(triage), true, triage);
  for (let i = 0; i < 10; i += 1) await new Promise(resolve => setImmediate(resolve));
  assert.ok(calls.some(path => path.includes("/triages?")), "fetched remaining Triage members on expand");
  const after = arrange(app.main.page.data.tickets_page, "status", app.main.triageLoads);
  assert.deepEqual(after.triages[0].members.map(m => m.id), ["k1", "k2"]);
});
