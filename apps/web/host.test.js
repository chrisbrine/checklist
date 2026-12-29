import assert from "node:assert/strict";
import {test} from "node:test";
import {WebHost, createHost, host, useHost} from "./host.js";
import {loadWebCore} from "./testing/web-core.js";
import {readPage} from "./read.js";
import {projectSelector} from "./routes.js";

const csrf = `${"B".repeat(42)}w`;
const command = "10000000-0000-4000-8000-000000000001";

test("createHost returns WebHost and useHost installs a custom transport", () => {
  assert.ok(createHost() instanceof WebHost);
  const custom = {kind: "desktop"};
  useHost(custom);
  assert.equal(host(), custom);
  useHost(null);
  assert.ok(host() instanceof WebHost);
});

test("WebHost posts owner commands with the exact gateway fetch contract", async t => {
  const calls = [];
  t.mock.method(globalThis, "fetch", async (path, init) => {
    calls.push({path, init});
    return Response.json({});
  });
  const signal = new AbortController().signal;
  const args = {request_id: "r", expected_revision: 3, form_revision: 1, snoozed: true};
  await new WebHost().write({method: "human_request_snooze", projectId: "p", args, commandId: command, csrf, signal});
  assert.equal(calls.length, 1);
  const [{path, init}] = calls;
  assert.equal(path, "/v1/commands/human_request_snooze");
  assert.deepEqual({...init, body: undefined, signal: undefined}, {
    mode: "cors", credentials: "same-origin", cache: "no-store", redirect: "error", method: "POST",
    headers: {"Content-Type": "application/json", "X-Checklist-CSRF": csrf}, body: undefined, signal: undefined,
  });
  assert.equal(init.signal, signal);
  assert.equal(init.body, JSON.stringify({project_id: "p", args, command_id: command}));
  await new WebHost().write({method: "task_create", projectId: "p", args: {title: "New"}, commandId: command, csrf, signal});
  assert.equal(calls[1].path, "/v1/commands/task_create");
  await new WebHost().write({method: "project_create", projectId: null, args: {name: "P"}, commandId: command, csrf, signal});
  assert.equal(calls[2].path, "/v1/commands/project_create");
  assert.equal(calls[2].body ?? calls[2].init.body, JSON.stringify({args: {name: "P"}, command_id: command}));
  await new WebHost().ownerQuery("integration_providers", null, signal);
  assert.equal(calls[3].path, "/v1/queries/integration_providers");
  await new WebHost().ownerQuery("task_list", {q: "hello world+1", path: "a/b", label: "é"}, signal);
  assert.equal(calls[4].path, "/v1/queries/task_list?q=hello+world%2B1&path=a%2Fb&label=%C3%A9");
  const uid = "11111111-1111-4111-8111-111111111111";
  const reissueArgs = {reservation_command_id: command, object_version: 1, sha256: "a".repeat(64)};
  await new WebHost().httpWrite({
    path: `/v1/projects/${projectSelector("p")}/uploads/${uid}/reissue`,
    projectId: "p", args: reissueArgs, commandId: undefined, csrf, signal,
  });
  assert.equal(calls[5].path, `/v1/projects/${projectSelector("p")}/uploads/${uid}/reissue`);
  assert.equal(calls[5].init.body, JSON.stringify({project_id: "p", args: reissueArgs}));
  assert.throws(() => new WebHost().write({method: "codex_thread_start", projectId: "p", args, commandId: command, csrf}), /Unsupported/);
  assert.throws(() => new WebHost().write({method: "agent_message_send", projectId: "p", args, commandId: command, csrf}), /Unsupported/);
  assert.throws(() => new WebHost().write({method: "message_send", projectId: "p", args, commandId: command, csrf: null}), /not ready/);
});

test("WebHost validates the session CSRF token before page memory keeps it", async () => {
  const web = new WebHost();
  assert.equal(await web.openSession(async () => JSON.stringify({data: {csrf_token: csrf}})), csrf);
  await assert.rejects(web.openSession(async () => JSON.stringify({data: {csrf_token: "short"}})), /Invalid Checklist session/);
});

const macProjects = '{"data":{"projects":[{"id":"proj.a","name":"Checklist","selector":"p1_70726f6a2e61","tickets_readable":true,'
  + '"writable_actions":["human_request_answer","human_request_cancel","human_request_snooze","message_send"]},'
  + '{"id":"Café ☕","name":"Unicode","selector":"p1_436166c3a920e29895","tickets_readable":true,"writable_actions":[]}]}}';
const macBootstrap = `${macProjects.slice(0, -1)},"event_cursor":"boot-1_A","events_covered":true}`;
const queued = {id: "queued", project_id: "proj.a", name: "Queued", color: "#336699", category: "queued", revision: "1",
  sort_order: "0", retired: false};
const macTicket = {id: "t1", project_id: "proj.a", key: "CL-1", title: "Ship", revision: "3", status_id: "queued",
  status_name: "Queued", status_category: "queued", kind: null, readiness: "ready", priority: null, epic_id: null, triage_id: null,
  planned_assignee: null, actual_assignee: null, tags: [], archived: false, updated_at: null, order: null};
const macTickets = JSON.stringify({data: {schema_version: 1, tickets_page: {project_id: null, has_more: false, next_cursor: null,
  facets: {statuses: [queued], tags: [], epics: [], triages: []}, units: [{kind: "ticket", ticket: macTicket}],
  counts: {scoped: "1", matched: "1", categories: [{category: "queued", count: "1"}]}}}});
const macNeedsYou = JSON.stringify({data: {schema_version: 1, project_id: null, parent_id: null, has_more: false, next_cursor: null,
  rows: [{id: "ask", project_id: "proj.a", task_id: null, revision: "1", form_revision: "1", kind: "request", target_id: null,
    round_id: null, title: "Question", status: "open", blocking: true, created_at: "2026-12-01T00:00:00Z"}],
  open_count: "1", snoozed_count: "0", answered_count: "0"}});

test("browser DTOs read through WebHost pass the real WebAssembly decoders", async t => {
  const {core, skip} = await loadWebCore();
  if (skip) return t.skip(skip);
  const bodies = new Map([["/v1/workspace/bootstrap", macBootstrap], ["/v1/projects", macProjects],
    ["/v1/tickets?limit=50", macTickets], ["/v1/workspace?surface=requests&owner_inbox_status=open", macNeedsYou]]);
  t.mock.method(globalThis, "fetch", async path => new Response(bodies.get(path), {status: 200, headers: {"Content-Type": "application/json"}}));
  t.after(() => useHost(null));
  useHost(new WebHost());
  const read = path => readPage(path, new AbortController().signal);
  const allowed = JSON.stringify({allowed_projects: ["proj.a", "Café ☕"]});
  const rows = decoded => decoded.projects.map(row => [row.id, row.selector, row.tickets_readable, row.writable_actions]);
  const expected = [
    ["proj.a", projectSelector("proj.a"), true, ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"]],
    ["Café ☕", projectSelector("Café ☕"), true, []],
  ];
  const covered = JSON.parse(core.decodeBootstrap(await read("/v1/workspace/bootstrap")));
  assert.deepEqual([rows(covered), covered.events_covered, covered.event_cursor], [expected, true, "boot-1_A"]);
  assert.deepEqual(rows(JSON.parse(core.decodeProjects(await read("/v1/projects")))), expected);
  const page = JSON.parse(core.decodeAllTickets(await read("/v1/tickets?limit=50"), allowed)).tickets_page;
  assert.deepEqual([page.units[0].ticket.key, page.counts.matched, page.facets.statuses[0].name], ["CL-1", "1", "Queued"]);
  const inbox = JSON.parse(core.decodeNeedsYou(await read("/v1/workspace?surface=requests&owner_inbox_status=open"), allowed));
  assert.deepEqual([inbox.rows[0].title, inbox.open_count, inbox.answered_count], ["Question", "1", "0"]);
  const native = JSON.stringify({data: {projects: [{id: "proj.a", name: "Checklist", archived: false}], event_cursor: "boot"}});
  assert.throws(() => core.decodeBootstrap(native), "a native, non-browser bootstrap is refused");
  assert.throws(() => core.decodeAllTickets(JSON.stringify({data: {tickets: [macTicket]}}), allowed));
});
