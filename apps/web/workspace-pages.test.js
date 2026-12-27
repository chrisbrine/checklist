import assert from "node:assert/strict";
import test from "node:test";
import {passesEdge} from "./testing/edge.js";
import {cacheable, describe, paths, projectSelector} from "./routes.js";

globalThis.document ??= {getElementById: () => null};
const {canShowVersions, overviewScope, pageSwitchTarget, workspaceHost} = await import("./workspace-pages.js");

const project = "project-alpha";
const selector = projectSelector(project);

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
