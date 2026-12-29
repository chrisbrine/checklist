import assert from "node:assert/strict";
import {after, before, test} from "node:test";
import {paths, scopedKey} from "./routes.js";
import {findBrowser, Tab} from "./testing/browser.js";
import {servePage} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";

// Exercise the production App, MainPane, registry, browser transport and Wasm. Only HTTP replies are fixtures.
async function start() {
  const shell = new DOMParser().parseFromString(await (await fetch("/index.html")).text(), "text/html");
  document.body.replaceChildren(...shell.body.childNodes);
  const {App} = (await import("/workspace-boot.js")).$m["app.js"], {projectSelector} = await import("/routes.js");
  const core = await (await import("/read.js")).loadWebCore(10000);
  const projects = ["alpha", "beta"].map(id => ({id, selector: projectSelector(id), name: id, tickets_readable: true,
    writable_actions: id === "beta" ? ["message_send"] : []}));
  window.reads = [];
  window.sent = [];
  window.find = selector => document.querySelector(selector);
  window.page = (rows, project_id = null, parent_id = null) => ({schema_version: 1, project_id, parent_id, rows, has_more: false, next_cursor: null});
  window.item = item => ({schema_version: 1, item});
  window.time = "2026-12-01T00:00:00Z";
  window.rowsFor = project => projects.filter(row => !project || row.id === project).map(row => row.id);
  const asset = window.fetch;
  window.fetch = async (path, init) => {
    if (!path.startsWith("/v1/")) return asset(path, init);
    if (path === "/v1/web/session") return Response.json({data: {csrf_token: "A".repeat(43)}});
    if (path === "/v1/workspace/bootstrap") return Response.json({data: {projects}, events_covered: true, event_cursor: "start"});
    if (path === "/v1/commands/message_send") {
      const command = JSON.parse(init.body);
      sent.push(command);
      return Response.json({command_id: command.command_id, status: "succeeded", proof_kind: "browser_authelia_session",
        result: {project_id: command.project_id, message_id: crypto.randomUUID(), delivery_status: "queued",
          deliveries: [{id: crypto.randomUUID(), recipient_session_id: "agent", state: "queued"}]}});
    }
    reads.push(path);
    const {pathname, searchParams} = new URL(path, location.origin);
    const selector = searchParams.get("project_id") ?? pathname.split("/")[3];
    const project = projects.find(row => row.selector === selector)?.id;
    const route = pathname.replace(/^\/v1\/projects\/[^/]+/, "");
    if (window.refusal && (searchParams.has("view") || window.rejectPlain)) {
      const code = refusal === 403 ? "CAPABILITY_FORBIDDEN" : "INVALID_INPUT";
      return Response.json({error: {code}}, {status: refusal});
    }
    const data = reply(route, project, searchParams);
    return data ? Response.json({data}) : new Response(null, {status: 404});
  };
  window.app = new App(core, () => app.wipe("Access lost"));
  const snapshot = await app.session.bootstrap(new AbortController().signal, core.decodeBootstrap, core.decodeProjects);
  app.adopt(snapshot.projects, false);
  for (const {id} of projects) app.state.icons.set(id, null);
}

function agentsAndInfo() {
  window.reply = (route, project, query) => {
    if (route === "/v1/agents/roster") {
      const roster = page(rowsFor(project).map(project_id =>
        ({project_id, id: "machine", label: project_id + " Mac", session_count: "1"})), project);
      if (query.has("cursor")) return page([]);
      return window.refusal === 400 ? {...roster, has_more: true, next_cursor: "older"} : roster;
    }
    if (route === "/v1/agents") return page([{project_id: project, id: "agent", machine_id: "machine", label: project + " agent",
      provider: "claude", lifecycle: "active", role: "implementer", observation: "observed"}], project);
    if (route === "/v1/agents/agent/received") return page([], project, "agent");
    if (route === "") {
      const {id, selector, name} = app.state.projects.find(row => row.id === project);
      return item({id, selector, name, revision: "1", archived: false,
        brief: project + " project brief", pinned_decisions: [], icon: null});
    }
    if (route === "/policy") return item({project_id: project, revision: "1", text: "Team rules", rules: [], routing_preset: "default",
      allowed_providers: ["codex"], review_batch_policy: "default", roles: []});
    if (route === "/taxonomy") return item({project_id: project, revision: "1", statuses: [], tags: []});
  };
  window.expand = project => find('[data-item="project:' + project + '"] .computer-name').closest("button").click();
  window.sessionRow = project => find('[data-item="project:' + project + '"] .agent-row');
  window.go = surface => app.go(surface === "info" ? {surface: "project", project: "beta", tab: "info"} : {surface});
}

async function legacy(tab) {
  await tab.run(async () => { window.refusal = 400; await go("agents"); expand("beta"); });
  await tab.until("plain agent list", () => sessionRow("beta")?.textContent.includes("beta agent"));
  const plain = paths.agents("beta", "machine", null);
  assert.deepEqual(await tab.run(() => reads), ["/v1/agents/roster?view=work&limit=50", paths.roster(null),
    plain.replace("limit=", "view=work&limit="), plain]);
  await tab.run(() => { find('[data-key="roster:more"]').click(); });
  await tab.until("plain roster continuation", path => reads.includes(path), paths.roster("older"));
  assert.equal(await tab.run(() => reads.filter(path => path.includes("cursor=")).length), 1);
  await tab.run(() => go("info"));
  assert.match(await tab.run(() => find("#list").textContent), /beta project brief/);
  assert.deepEqual(await tab.run(() => reads.filter(path => /projects\/[^/]+$/.test(path))), [paths.projectInfo("beta"), paths.project("beta")]);
}

async function composer(tab) {
  await tab.run(async () => { window.refusal = 0; reads.length = 0; await go("agents"); expand("alpha"); expand("beta"); });
  await tab.until("two sessions", () => Boolean(sessionRow("alpha") && sessionRow("beta")));
  assert.equal(await tab.run(() => reads.every(path => path.includes("view=work"))), true);
  await tab.run(() => { sessionRow("alpha").click(); });
  assert.equal(await tab.run(() => find("#detail-heading").textContent), "alpha agent");
  assert.equal(await tab.run(() => find('[data-key="session:send"]')), null);
  await tab.run(() => {
    sessionRow("beta").click();
    find('[data-key="session:send"]').click();
    const input = find("#detail-body textarea");
    input.value = "  Please look  ";
    input.dispatchEvent(new Event("input"));
    input.form.requestSubmit();
  });
  await tab.until("confirmed message", () => find("#detail-body")?.textContent.includes("Message queued"));
  assert.deepEqual(await tab.run(() => sent.map(({project_id, args}) => ({project_id, args}))),
    [{project_id: "beta", args: {recipient: {kind: "session", session_id: "agent"}, body: "Please look"}}]);
  await tab.run(() => {
    const form = find("#detail-body textarea").form;
    const input = form.querySelector("textarea");
    input.value = "stale draft";
    input.dispatchEvent(new Event("input"));
    sessionRow("alpha").click();
    form.dispatchEvent(new Event("submit", {cancelable: true}));
  });
  assert.equal(await tab.run(() => sent.length), 1);
  assert.equal(await tab.run(() => find("#detail-body textarea")), null);
}

let fixture;
before(async () => { fixture = await servePage(packageDirectory(), new Map()); });
after(() => fixture?.close());

async function browser(t) {
  const tab = await Tab.open(findBrowser());
  t.after(() => tab.close());
  // Use a same-origin entry without main.js so the real App starts after the synthetic gateway is installed.
  const url = new URL("/style.css", fixture.origin).href;
  await tab.send("Page.navigate", {url});
  await tab.until("same-origin document", target => location.href === target && document.readyState === "complete", url);
  await tab.run(start);
  return tab;
}

test("registry reads and scoped browser messages through App and MainPane", async t => {
  const tab = await browser(t);
  await tab.run(agentsAndInfo);
  await t.test("400 on extended Agents and Info retries only the plain reads", () => legacy(tab));
  await t.test("only the writable project can send to its current session", () => composer(tab));
  await t.test("a rejected plain roster ends the compatibility retry", async () => {
    await tab.run(async () => {
      reads.length = 0;
      window.refusal = 400;
      window.rejectPlain = true;
      try { await go("agents"); } finally { window.rejectPlain = false; }
    });
    assert.deepEqual(await tab.run(() => reads), ["/v1/agents/roster?view=work&limit=50", paths.roster(null)]);
    assert.match(await tab.run(() => find("#list").textContent), /Retry/);
  });
  await t.test("a capability refusal is terminal and a session refusal wipes the page", async () => {
    await tab.run(async () => { reads.length = 0; window.refusal = 403; await go("info"); await go("agents"); });
    const calls = await tab.run(() => reads.filter(path => !path.includes("/workspace?") && !/\/(policy|taxonomy)$/.test(path)));
    assert.deepEqual(calls, [paths.projectInfo("beta"), "/v1/agents/roster?view=work&limit=50"]);
    assert.equal(await tab.run(() => app.session.active), true);
    await tab.run(async () => { reads.length = 0; window.refusal = 401; await app.go({surface: "project", project: "alpha", tab: "info"}); });
    assert.equal(await tab.run(() => app.session.active), false);
    assert.equal(await tab.run(() => find("#list").textContent), "");
    assert.deepEqual(await tab.run(() => reads.filter(path => /projects\/[^/]+$/.test(path))), [paths.projectInfo("alpha")]);
  });
  assert.deepEqual(tab.problems, []);
});

function overview() {
  const request = project_id => ({id: "ask", project_id, task_id: null, revision: "1", form_revision: "1", kind: "request", target_id: null,
    round_id: null, title: project_id + " question", status: "open", blocking: true, created_at: time});
  const ticket = project_id => ({project_id, id: "ticket", key: "CL-1", title: project_id + " ticket", revision: "1", status_id: "queued",
    status_name: "Queued", status_category: "queued", kind: null, readiness: "ready", priority: null, epic_id: null, triage_id: null,
    planned_assignee: null, actual_assignee: null, tags: [], archived: false, updated_at: null, order: null});
  const paging = {has_more: false, previous_cursor: null, next_cursor: null};
  window.reply = (route, project, query) => {
    const projects = rowsFor(project), total = String(projects.length);
    if (route === "/v1/workspace/overview") return {schema_version: 1, workspace_version: 1, surface: "overview", groups: {
      recent_reviews: {...paging, total, rows: projects.map(project_id => ({project_id, id: "review", task_id: "ticket", key: "CL-1",
        title: project_id + " ticket", verdict: "pass", created_at: time}))}}};
    if (route === "/v1/workspace/overview/summary") return {schema_version: 1, tickets_page: {...paging, tickets_available: false,
      requests_available: true, matched_count: "0", tasks: [], overview_request_count: total, overview_requests: projects.map(project_id =>
        ({project_id, id: "ask", kind: "request", title: project_id + " question", state: "open", project_name: project_id}))}};
    if (route === "/requests/ask") return item({summary: request(project), description: "Choose for " + project, target: null,
      fields: [{id: "f", label: "Pick", kind: "choice", required: true, multiple: false, allow_custom: false, options: [{id: "o", label: "One"}]}],
      answers: []});
    if (route === "/v1/workspace" && !query.has("owner_inbox_kind")) return {...page(projects.map(request), project),
      open_count: total, snoozed_count: "0", answered_count: "0"};
    if (route === "/tickets/ticket") return item({summary: ticket(project), brief: "Plan for " + project, acceptance: [], evidence: null});
    if (route === "/tickets") return {schema_version: 1, tickets_page: {...paging, project_id: project, units: [{kind: "ticket", ticket: ticket(project)}],
      facets: {statuses: [], tags: [], epics: [], triages: []}, counts: {scoped: "1", matched: "1", categories: [{category: "queued", count: "1"}]}}};
    if (route.startsWith("/tickets/ticket/") || route === "/history") return page([], project, "ticket");
  };
  window.visit = () => app.go({surface: "overview"});
  window.press = (type, project) => [...document.querySelectorAll(".ov-" + type)].find(row => row.textContent.includes(project)).click();
}

test("Overview opens the displayed ticket and request when project-local IDs repeat", async t => {
  const tab = await browser(t);
  await tab.run(overview);
  for (const project of ["beta", "alpha"]) {
    await t.test(project + " ticket", async () => {
      await tab.run(() => visit());
      assert.equal(await tab.run(() => document.querySelectorAll(".ov-ticket").length), 2);
      await tab.run(id => { press("ticket", id); }, project);
      await tab.until("selected ticket", id => find("#detail-heading").textContent === id + " ticket", project);
      assert.equal(await tab.run(() => app.state.selected), "ticket:" + scopedKey(project, "ticket"));
      assert.equal(await tab.run(() => app.state.filters.text), "");
      assert.equal(await tab.run(path => reads.includes(path), paths.ticket(project, "ticket")), true);
    });
    await t.test(project + " request", async () => {
      await tab.run(() => visit());
      assert.equal(await tab.run(() => document.querySelectorAll(".ov-request").length), 2);
      await tab.run(id => { press("request", id); }, project);
      await tab.until("request preview", () => Boolean(find('aside [data-key="open"]')));
      await tab.run(() => { find('aside [data-key="open"]').click(); });
      await tab.until("request details", id => find("#detail-body").textContent.includes("Choose for " + id), project);
      assert.deepEqual(await tab.run(() => {
        const {project_id, id} = app.main.needsYou.pane.row;
        return [project_id, id, app.main.needsYou.filter.project];
      }), [project, "ask", project]);
    });
  }
  await t.test("list action carries project and query without selecting a request", async () => {
    await tab.run(async () => {
      await visit();
      const select = find('[aria-label="Project"]');
      select.value = "beta";
      select.dispatchEvent(new Event("change"));
      const input = find('[aria-label="Search Overview"]');
      input.value = "question";
      input.dispatchEvent(new Event("input"));
    });
    await tab.until("filtered requests", () => Boolean(find(".ov-request") && find('[data-key="inbox"]')));
    await tab.run(() => { find('.workspace-overview [data-key="inbox"]').click(); });
    const filter = {status: "open", project: "beta", text: "question"};
    assert.deepEqual(await tab.run(() => app.state.inbox), filter);
    assert.deepEqual(await tab.run(() => app.main.needsYou.filter), filter);
    assert.equal(await tab.run(path => reads.includes(path), paths.inbox(filter, null)), true);
    assert.equal(await tab.run(() => app.main.needsYou.pane.row), null);
  });
  assert.deepEqual(tab.problems, []);
});
