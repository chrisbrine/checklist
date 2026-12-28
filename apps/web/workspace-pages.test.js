import assert from "node:assert/strict";
import test from "node:test";
import {passesEdge} from "./testing/edge.js";
import {installDom} from "./testing/fake-dom.js";
import {cacheable, describe, paths, projectSelector, scopedKey} from "./routes.js";

installDom();
const {WorkspacePages, canShowVersions, overviewScope, pageSwitchTarget, workspaceHost} = await import("./workspace-pages.js");
const {ui} = await import("./layout.js");

const project = "project-alpha";
const selector = projectSelector(project);

test("Activity opens on the desktop selection, keeps explicit history and limits All to active projects", async t => {
  const {host, useHost} = await import("./host.js");
  const before = host();
  t.after(() => useHost(before));
  const projects = [{id: project, name: "Example"}, {id: "old", name: "Archive", archived: true}];
  for (const [kind, initial, expected] of [["desktop", "old", "old"], ["desktop", project, project],
    ["desktop", undefined, null], ["web", "old", null]]) {
    useHost({kind, capabilities: {start: {surface: "activity", activity_project: initial}}});
    const reads = [];
    const app = {
      state: {surface: "activity", projects},
      reader: {async page(path, cursor, decoder, scope) {
        reads.push([path(cursor), scope]);
        return {data: {rows: [], total: "0", has_more: false}};
      }},
      projectName: id => id, notify() {}, run: (lane, read) => lane.run(read),
    };
    const pages = new WorkspacePages(app);
    try {
      await pages.load({clear() {}}, {kind: "activity"}, "initial");
      const path = expected ? "project_id=" + projectSelector(expected) + "&" : "";
      assert.deepEqual(reads, [["/v1/workspace/activity?" + path + "limit=50",
        expected ? {project_id: expected} : {allowed_projects: [project]}]]);
      app.state.projects = [projects[0]];
      await pages.applyGrants(app.state.projects);
      if (initial === "old") assert.deepEqual(reads.at(-1)[1], {allowed_projects: [project]});
    } finally { pages.clear(); }
  }
});

test("workspaceHost admits only advertised closed operations and strips unknown fields", async () => {
  const calls = [];
  const fakeWindow = {
    __checklistHost: {
      version: 1,
      capabilities: ["open_project", "open_ticket", "clear_digest", "native_page"],
      async request(kind, args) {
        calls.push({kind, args});
        return kind === "clear_digest" ? {since: "2026-12-26T12:00:00Z"} : {ok: true};
      },
    },
  };
  const host = workspaceHost(fakeWindow);
  assert.equal(host.active, true);
  assert.equal(host.can("open_project"), true);
  assert.equal(host.can("native_sheet"), false);

  await host.ask("open_ticket", {project_id: project, task_id: "CL-1", forged: "drop"});
  assert.deepEqual(calls[0], {kind: "open_ticket", args: {project_id: project, task_id: "CL-1"}});
  await host.ask("clear_digest", {project_id: project, visit: "v", since: "forged", timestamp: "forged"});
  assert.deepEqual(calls[1], {kind: "clear_digest", args: {project_id: project, visit: "v"}});

  await assert.rejects(() => host.ask("native_sheet", {sheet: "send_note"}), /does not offer/);
  await assert.rejects(() => host.ask("unknown_op", {}), /does not offer/);
});

test("pageSwitchTarget and canShowVersions cover Media and all four CL-865 workspace pages", () => {
  assert.equal(pageSwitchTarget({surface: "overview"}), "overview");
  assert.equal(pageSwitchTarget({surface: "activity"}), "activity");
  assert.equal(pageSwitchTarget({surface: "agents"}), "agents");
  assert.equal(pageSwitchTarget({surface: "project", tab: "info"}), "project_info");
  assert.equal(pageSwitchTarget({surface: "project", tab: "media"}), "media");
  assert.equal(pageSwitchTarget({surface: "all"}), null);

  const mediaHost = {__checklistHost: {version: 1, capabilities: ["native_page"], request: async () => ({})}};
  const ticketsHost = {__checklistHost: {version: 1, capabilities: ["native_page", "ticket_selection"], request: async () => ({})}};
  const workspaceHostWin = {__checklistHost: {version: 1, capabilities: ["native_page", "open_project"], request: async () => ({})}};
  assert.equal(canShowVersions({surface: "project", tab: "media"}, mediaHost), true);
  assert.equal(canShowVersions({surface: "project", tab: "info"}, mediaHost), false);
  assert.equal(canShowVersions({surface: "overview"}, mediaHost), false);
  assert.equal(canShowVersions({surface: "project", tab: "info"}, ticketsHost), false);
  assert.equal(canShowVersions({surface: "overview"}, workspaceHostWin), true);
  assert.equal(canShowVersions({surface: "activity"}, workspaceHostWin), true);
  assert.equal(canShowVersions({surface: "agents"}, workspaceHostWin), true);
  assert.equal(canShowVersions({surface: "project", tab: "info"}, workspaceHostWin), true);
  assert.equal(canShowVersions({surface: "all"}, workspaceHostWin), false);
  assert.equal(canShowVersions({surface: "overview"}, {}), false);
});

test("routes describe and keep new workspace snapshot paths non-cacheable", () => {
  for (const path of [
    paths.activity({project_id: project, text: "claim"}),
    paths.overview({surface: "overview", project_id: project}),
    paths.overviewSummary({project_id: project, text: "smoke"}),
  ]) {
    assert.equal(cacheable(path), false, `${path} must not be ETag-cacheable`);
    const info = describe(path);
    assert.equal(info.project, selector);
    assert.ok(info.classes.length > 0);
  }
  assert.deepEqual(describe(paths.roster(null)).classes, ["agents"]);
  assert.deepEqual(describe("/v1/agents/roster?view=work").classes, ["agents", "tickets", "triages"]);
  assert.equal(paths.projectInfo(project), `/v1/projects/${selector}?view=info`);
});

test("edge matcher mirrors Fleet Caddy rules for CL-865 workspace reads", () => {
  const valid = [
    "/v1/workspace/activity",
    `/v1/workspace/activity?project_id=${selector}&text=claim&limit=25`,
    "/v1/workspace/overview?surface=overview",
    `/v1/workspace/overview?surface=overview&project_id=${selector}&since=2026-12-26T00:00:00Z`,
    paths.overview({surface: "completed_since", project_id: project, since: "2026-12-26T00:00:00.123Z", limit: 20}),
    `/v1/workspace/overview?surface=completed_since&since=2026-12-26T00:00:00Z&limit=20`,
    "/v1/workspace/overview?surface=needs_pickup&limit=5&cursor=abc_123",
    `/v1/workspace/overview/summary?project_id=${selector}&text=help&limit=25`,
    `/v1/agents/roster?project_id=${selector}&view=work&include_quiet=true`,
    `/v1/agents?project_id=${selector}&machine_id=mac-1&view=work`,
    `/v1/projects/${selector}?view=info`,
  ];
  for (const path of valid) assert.equal(passesEdge(path), true, `expected allowed: ${path}`);

  const invalid = [
    "/v1/owner/web/v1/workspace/activity",
    "/v1/workspace/overview",
    "/v1/workspace/overview?surface=overview&limit=5",
    "/v1/workspace/overview?surface=completed_since",
    "/v1/workspace/overview?surface=needs_pickup&since=2026-12-26T00:00:00Z",
    "/v1/workspace/overview?surface=completed_since&since=2026-12-26",
    "/v1/workspace/overview?surface=unknown",
    "/v1/workspace/activity?limit=51",
    "/v1/workspace/activity?limit=10&limit=20",
    `/v1/projects/${selector}?view=info&more=1`,
    `/v1/agents/roster?view=info`,
    `/v1/agents/roster?view=work&view=work`,
  ];
  for (const path of invalid) assert.equal(passesEdge(path), false, `expected refused: ${path}`);
});

test("overviewScope includes surface for focused Overview groups only", () => {
  const fakeApp = {state: {projects: [{id: project}, {id: "project-beta"}]}};
  assert.deepEqual(overviewScope(fakeApp, {surface: "overview"}), {allowed_projects: [project, "project-beta"]});
  assert.deepEqual(overviewScope(fakeApp, {surface: "summary", project_id: project}), {project_id: project});
  assert.deepEqual(overviewScope(fakeApp, {surface: "needs_pickup"}), {
    allowed_projects: [project, "project-beta"],
    surface: "needs_pickup",
  });
  assert.deepEqual(overviewScope(fakeApp, {surface: "completed_since", project_id: project}), {
    project_id: project,
    surface: "completed_since",
  });
  assert.deepEqual(overviewScope(fakeApp, {surface: "request", project_id: project, id: "req-1"}), {
    project_id: project,
    parent_id: "req-1",
  });
});

const initial = {since: "2026-12-20T12:00:00.123456Z", first: "true", visit: "window_1"};
const recorded = {since: "2026-12-21T12:00:00Z", first: "false", visit: "window_2"};
const cleared = {since: "2026-12-21T12:01:00Z", first: "false", visit: "clear-1"};
const control = key => ui.list.querySelector('[data-key="' + key + '"]');
const click = key => control(key).listeners.get("click")[0]();
const tick = () => new Promise(resolve => setImmediate(resolve));

test("desktop Agents sends native sheets the exact project, computer, session and optional Received ticket", async t => {
  const calls = [];
  const host = workspaceHost({__checklistHost: {
    version: 1, capabilities: ["native_sheet"],
    request(kind, args) { calls.push([kind, args]); },
  }});
  const projects = [{id: "alpha", name: "Alpha"}, {id: project, name: "Beta"}];
  const roster = projects.map(({id: project_id}) => ({
    project_id, id: "mac", label: "Mac", name_source: "reported", session_count: "1",
    sessions: [{project_id, id: "worker", machine_id: "mac", label: "Agent", provider: "codex",
      lifecycle: "current", activity: "active", role: "worker", observation: "observed", work: []}],
  }));
  const notes = [{project_id: project, id: "one", session_id: "worker", task_id: "task", task_key: "B-1",
    status_category: "active", message_id: "msg", sender: "Agent", origin: "agent", kind: "note",
    created_at: "2026-12-20T12:00:00Z", text_preview: "Ready", delivery_state: "queued"}];
  const reader = {async page(build, next, decoder) {
    return {data: {rows: decoder === "decodeAgentsRoster" ? roster : notes, has_more: false}};
  }};
  const pages = new WorkspacePages({
    state: {surface: "agents", projects}, reader, core: {decodeWorkspaceActivity: true},
    projectName: id => id, notify() {}, run: (lane, read) => lane.run(read),
  }, {host});
  t.after(() => pages.clear());
  await pages.load({clear() {}}, {kind: "agents"}, "enter");
  await click("session:" + scopedKey(project, "worker"));
  const press = key => ui.detailBody.querySelector('[data-key="' + key + '"]').listeners.get("click")[0]();
  await press("session:send");
  await press("group:" + scopedKey(project, "task") + ":send");
  await press("session:details");
  const controls = ["grant", "rename", "revoke"];
  for (const kind of controls) await press("computer:" + kind + ":" + scopedKey(project, "mac"));
  assert.deepEqual(calls, [
    ["native_sheet", {sheet: "send_note", project_id: project, session_id: "worker"}],
    ["native_sheet", {sheet: "send_note", project_id: project, session_id: "worker", task_id: "task"}],
    ...controls.map(sheet => ["native_sheet", {sheet, project_id: project, machine_id: "mac", session_id: "worker"}]),
  ]);
});

test("the desktop Activity display identifies only the first visible event and never the search or event text", async t => {
  const calls = [], host = workspaceHost({__checklistHost: {
    version: 1, capabilities: ["place"],
    request(kind, args) { calls.push([kind, JSON.parse(args.place)]); },
  }});
  const rows = [{id: "first", project_id: project, kind: "ticket_created", created_at: "2026-12-27T01:00:00Z", data: {reason: "private"}}];
  const pages = new WorkspacePages({
    state: {surface: "activity", projects: [{id: project, name: "Example"}]},
    reader: {async page() { return {data: {rows, total: "1", has_more: false}}; }},
    projectName: id => id, notify() {}, run: (lane, read) => lane.run(read),
  }, {host});
  t.after(() => pages.clear());
  await pages.load({clear() {}}, {kind: "activity"}, "enter");
  assert.deepEqual(calls, [["place", {project: "", isExact: false, activity: {latest: true, project, id: "first"}}]]);
});

function overviewFixture(t, respond, rows = 1, digest = ["begin_digest", "advance_digest", "clear_digest"]) {
  const calls = [], reads = [], paths = [];
  const state = {surface: "overview", projects: [{id: project, name: "Alpha"}]};
  const host = workspaceHost({__checklistHost: {
    version: 1, capabilities: ["chrome", "open_project", ...digest],
    request(kind, args) {
      calls.push([kind, args]);
      return respond(kind, args);
    },
  }});
  const reader = {async json(path, decoder) {
    paths.push(path);
    if (decoder === "decodeWorkspaceSummary") return {data: {schema_version: 1, tickets_page: {
      tickets_available: false, requests_available: true, overview_requests: [], overview_request_count: "0",
    }}};
    const query = Object.fromEntries(new URL(path, "https://fixture.invalid").searchParams);
    reads.push(query);
    const items = Array.from({length: rows}, (_, i) => ({
      id: "task-" + i, project_id: project, title: "Done " + i, completed_at: "2026-12-21T11:00:00Z",
    })).filter(row => Date.parse(row.completed_at) > Date.parse(query.since));
    const page = {rows: items, total: String(items.length), has_more: false};
    const base = {schema_version: 1, workspace_version: 1, surface: query.surface};
    return {data: query.surface === "overview" ? {...base, groups: {completed_since: page}} : {...base, ...page}};
  }};
  const pages = new WorkspacePages({state, reader, session: {}}, {host});
  const load = mode => pages.load({clear() {}}, {kind: "overview"}, mode);
  t.after(() => pages.clear());
  return {calls, reads, paths, pages, load, reader};
}

test("summary and completed work wait for one desktop visit and only completed work sends its cutoff", async t => {
  const held = Promise.withResolvers();
  const f = overviewFixture(t, kind => kind === "begin_digest" ? held.promise : {});
  const load = f.load("enter");
  await tick();
  assert.deepEqual(f.calls, [["begin_digest", {}]]);
  assert.deepEqual(f.paths, []);
  held.resolve(initial);
  assert.equal(await load, true);
  assert.equal(f.paths.length, 2);
  const summary = f.paths.find(path => path.includes("/summary"));
  assert.ok(summary);
  assert.doesNotMatch(summary, /since=/);
  assert.equal(f.reads[0].since, initial.since);
});

test("a cancelled accessible Clear keeps the current visit, and confirmation uses the returned cutoff", async t => {
  let clear = Promise.withResolvers();
  const f = overviewFixture(t, kind => kind === "clear_digest" ? clear.promise : initial);
  await f.load("enter");
  const first = click("clear");
  clear.reject(new Error("Cancelled"));
  await first;
  assert.match(ui.list.textContent, /Done 0/);
  assert.match(ui.list.textContent, /couldn’t be cleared/);
  clear = Promise.withResolvers();
  const accepted = click("clear");
  assert.equal(f.reads.length, 1);
  clear.resolve(cleared);
  await accepted;
  assert.equal(f.reads.at(-1).since, cleared.since);
  assert.equal(f.calls.filter(([kind]) => kind === "begin_digest").length, 1);
});

for (const timing of ["during", "after"]) {
  test(`a Clear cancelled ${timing} the Back reload leaves that view and its announcement alone`, async t => {
    const clear = Promise.withResolvers(), reload = Promise.withResolvers();
    const f = overviewFixture(t, kind => kind === "clear_digest" ? clear.promise : initial, 4);
    await f.load("enter");
    click("completed_since");
    await tick();
    const pending = click("clear");
    const read = f.reader.json;
    f.reader.json = async (...args) => { await reload.promise; return read(...args); };
    const back = click("back");
    assert.match(ui.list.textContent, /Loading/);
    if (timing === "after") { reload.resolve(); await back; }
    const before = ui.list.textContent;
    clear.reject(new Error("Cancelled"));
    await pending;
    assert.equal(ui.list.textContent, before);
    if (timing === "during") { reload.resolve(); await back; }
    assert.match(ui.list.textContent, /Show all 4/);
    assert.equal(f.reads.at(-1).since, initial.since);
  });
}

test("desktop uses the host cutoff, keeps it through refresh and reopens at the saved visit", async t => {
  let saved = initial;
  const f = overviewFixture(t, kind => {
    if (kind === "begin_digest") return saved;
    if (kind === "advance_digest") saved = recorded;
    return {};
  });
  assert.equal(await f.load("enter"), true);
  assert.match(ui.list.textContent, /Done 0/);
  await f.load("passive");
  assert.deepEqual(f.calls, [["begin_digest", {}], ["advance_digest", {visit: initial.visit}]]);
  f.pages.clear();
  await f.load("enter");
  assert.deepEqual(f.reads.map(q => q.since), [initial.since, initial.since, recorded.since]);
  assert.doesNotMatch(ui.list.textContent, /Done 0|Last 24 hours/);
});

test("a clipped digest survives reopen, then Clear uses a fresh visit after all rows are shown", async t => {
  let saved = initial;
  const f = overviewFixture(t, kind => {
    if (kind === "clear_digest") saved = cleared;
    return saved;
  }, 4);
  await f.load("enter");
  assert.equal(control("clear"), null);
  f.pages.clear();
  await f.load("enter");
  assert.match(ui.list.textContent, /Show all 4/);
  click("completed_since");
  await tick();
  assert.match(ui.list.textContent, /Done 3/);
  assert.deepEqual(f.calls, [["begin_digest", {}], ["begin_digest", {}]]);
  assert.equal(f.reads.at(-1).since, initial.since);
  await click("clear");
  assert.deepEqual(f.calls[2], ["clear_digest", {visit: initial.visit}]);
  assert.equal(f.reads.at(-1).since, cleared.since);
  assert.doesNotMatch(ui.list.textContent, /Done 0/);
  f.pages.clear();
  await f.load("enter");
  assert.equal(f.reads.at(-1).since, cleared.since);
});

test("a project change discards a late All projects cutoff and scopes both visit operations", async t => {
  const held = Promise.withResolvers();
  const f = overviewFixture(t, (kind, args) => args.project_id ? recorded : held.promise);
  const old = f.load("enter");
  const select = ui.list.querySelector("select");
  await select.listeners.get("change")[0]({target: {value: project}});
  held.resolve(initial);
  await old;
  await tick();
  assert.deepEqual(f.calls, [
    ["begin_digest", {}], ["begin_digest", {project_id: project}],
    ["advance_digest", {project_id: project, visit: recorded.visit}],
  ]);
  assert.deepEqual(f.reads, [{surface: "overview", project_id: selector, since: recorded.since}]);
});

test("a late Clear for All projects cannot replace the selected project visit", async t => {
  const held = Promise.withResolvers();
  const f = overviewFixture(t, (kind, args) => {
    if (kind === "clear_digest") return held.promise;
    return args.project_id ? recorded : initial;
  });
  await f.load("enter");
  const clear = click("clear");
  await ui.list.querySelector("select").listeners.get("change")[0]({target: {value: project}});
  held.resolve(cleared);
  await clear;
  await f.load("passive");
  assert.deepEqual(f.reads.map(q => [q.project_id, q.since]), [
    [undefined, initial.since], [selector, recorded.since], [selector, recorded.since],
  ]);
});

test("a desktop without begin_digest cannot use a browser cutoff", async t => {
  const f = overviewFixture(t, () => initial, 1, ["clear_digest"]);
  assert.equal(await f.load("enter"), false);
  assert.deepEqual(f.calls, []);
  assert.deepEqual(f.reads, []);
});

test("malformed host visits and an unconfirmed native Clear never substitute the page clock", async t => {
  let reply;
  const f = overviewFixture(t, () => reply);
  for (reply of [{}, {...initial, first: "yes"}, {...initial, since: "2026-02-31T12:00:00Z"}, {...initial, visit: ""}]) {
    assert.equal(await f.load("enter"), false);
    assert.equal(f.reads.length, 0);
  }
  reply = initial;
  await f.load("enter");
  for (reply of [{offered: "native"}, {...cleared, visit: initial.visit}, {...cleared, first: "true"}]) {
    await click("clear");
    assert.match(ui.list.textContent, /Done 0/);
    assert.equal(f.reads.length, 1);
  }
});
