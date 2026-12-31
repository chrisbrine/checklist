import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {test} from "node:test";
import {batchDelay} from "./live-refresh.js";
import {projectSelector} from "./routes.js";
import {Tab, findBrowser, wait} from "./testing/browser.js";
import {project, servePage} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";

const browser = findBrowser(), pkg = packageDirectory();
const skip = !browser ? "Chromium unavailable" : !pkg ? "Run apps/web/build.sh first" : false;
const selector = projectSelector(project), base = `/v1/projects/${selector}`;
const alpha = {id: project, selector, name: "Alpha", tickets_readable: true};
const other = {id: "other", selector: projectSelector("other"), name: "Beta", tickets_readable: true};

function ticket(title) {
  return {id: "t-1", project_id: project, key: "AA-1", title, revision: "1", readiness: "ready",
    status_id: "queued", status_name: "Queued", status_category: "queued", kind: "work", priority: "normal",
    epic_id: null, triage_id: null, planned_assignee: null, actual_assignee: null, tags: [], archived: false,
    updated_at: "2026-12-26T01:00:00Z", order: "1"};
}

function list(state) {
  const triage = {id: "tri-1", project_id: project, key: "AA-T1", name: state.triage, purpose: "",
    revision: "1", archived: false, status_state: "mixed", status_name: null, member_count: "1",
    orchestrator: {label: "Reader", provider: "codex", current: true}};
  const member = {...ticket("Member"), id: "t-2", key: "AA-2", triage_id: triage.id, order: "2"};
  const extra = Array.from({length: state.extra ?? 0}, (_, i) => ({kind: "ticket", ticket: {
    ...ticket("Unchanged"), id: `t-${i + 3}`, key: `AA-${i + 3}`, order: String(i + 3),
  }}));
  const count = String(2 + extra.length);
  return {schema_version: 1, tickets_page: {project_id: project, has_more: false, next_cursor: null,
    facets: {statuses: [], tags: [], epics: [], triages: []},
    counts: {scoped: count, matched: count, categories: [{category: "queued", count}]},
    units: [{kind: "triage", triage}, {kind: "ticket", ticket: member}, {kind: "ticket", ticket: ticket(state.title)}, ...extra]}};
}

function reply(state, path) {
  const projects = [{...alpha, name: state.name}, other];
  switch (path) {
    case "/v1/workspace/bootstrap": return {data: {projects}, has_integrations: true, events_covered: true, event_cursor: "seed"};
    case "/v1/projects": return {data: {projects, has_more: false}};
    case "/v1/agents/roster": return {data: {schema_version: 1, project_id: null, parent_id: null,
      has_more: false, next_cursor: null, rows: [{project_id: project, id: "machine", label: "Test Mac", session_count: "1"}]}};
    case base + "/tickets": return {data: list(state)};
    case base + "/tickets/t-1": return {data: {schema_version: 1, item: {
      summary: ticket(state.title), brief: state.brief, acceptance: [], evidence: null,
    }}};
    case base + "/tickets/t-1/relations": return {data: {schema_version: 1, project_id: project,
      parent_id: "t-1", has_more: false, next_cursor: null, rows: []}};
    case base + "/epics": return {data: {schema_version: 1, project_id: project, parent_id: null,
      has_more: false, next_cursor: null, rows: [{id: "ep-1", project_id: project, key: "AA-E1",
        title: state.epic, summary: "", revision: "1", archived: false, status: "active", ticket_count: "1"}]}};
    case "/v1/integrations": return {schema_version: 1, providers: [], accounts: [], links: [
      {id: "link", project_id: project, provider_id: "demo", connection_id: "demo", scope_display: state.scope, state: state.linkState},
    ]};
    default: return null;
  }
}

function fixture() {
  const state = {name: "Alpha", title: "Before", triage: "First group", epic: "First epic", scope: "First link",
    brief: "First brief", requests: [], cursors: [], stream: null, open: 0, peak: 0, cursor: "seed"};
  state.read = (request, response, {pathname, searchParams}) => {
    if (pathname === "/v1/events") {
      state.cursors.push(request.headers["last-event-id"]);
      state.stream = response;
      state.peak = Math.max(state.peak, ++state.open);
      response.on("close", () => { state.open--; });
      response.writeHead(200, {"Content-Type": "text/event-stream"}).write(`event: ready\nid: ${state.cursor}\ndata: {}\n\n`);
      return true;
    }
    const payload = reply(state, pathname);
    if (!payload) return false;
    const ids = searchParams.get("ids");
    if (ids && pathname === base + "/tickets") {
      const page = payload.data.tickets_page;
      page.units = page.units.filter(unit => ids.split(",").includes(unit.ticket?.id));
    }
    const text = JSON.stringify(payload), etag = `"${createHash("sha256").update(text).digest("hex")}"`;
    const tag = request.headers["if-none-match"], status = tag === etag ? 304 : 200;
    state.requests.push({pathname, tag, status, ids});
    const send = () => response.writeHead(status, {"Content-Type": "application/json", "Cache-Control": "no-store", ETag: etag}).end(status === 304 ? null : text);
    if (state.delay && pathname === base + "/tickets") state.release = send;
    else send();
    return true;
  };
  state.send = (projection, id = project, count = 1) => {
    const data = JSON.stringify(Array.isArray(projection)
      ? {project_id: id, projection: projection[0], projections: projection}
      : {project_id: id, projection});
    let frames = "";
    for (let i = 0; i < count; i++) {
      state.cursor = `change-${++state.number}`;
      frames += `event: change\nid: ${state.cursor}\ndata: ${data}\n\n`;
    }
    state.stream.write(frames);
  };
  state.number = 0;
  return state;
}

async function open(t) {
  const site = await servePage(pkg, new Map()), live = fixture();
  site.state.read = live.read;
  t.after(() => site.close());
  const tab = await Tab.open(browser);
  t.after(() => tab.close());
  await tab.send("Page.navigate", {url: `${site.origin}/#project=${project}&tab=tickets`});
  await shown(tab, "#list", "Before");
  await until(() => live.open === 1);
  assert.deepEqual(live.cursors, ["seed"]);
  return {live, tab, site};
}

const shown = (tab, selector, text) => tab.until(text, (s, t) => document.querySelector(s)?.innerText.includes(t), selector, text);
const tap = (tab, key) => tab.run(k => document.querySelector(`[data-key="${k}"]`).click(), key);

async function until(condition) {
  for (let attempt = 0; attempt < 250; attempt++) {
    if (condition()) return;
    await wait(20);
  }
  assert.fail("Live request did not arrive");
}

test("the packaged browser updates only visible affected projections over real SSE", {skip}, async t => {
  const {tab, live, site} = await open(t);
  await tab.run(() => [...document.querySelectorAll('#list [data-key^="ticket:"]')].find(node => node.innerText.includes("Before")).click());
  await shown(tab, "#detail-body", "First brief");
  live.requests.length = 0;
  live.send("tickets", "other", 100);
  live.send("integration", "");
  await wait(batchDelay * 2);
  assert.deepEqual(live.requests, []);
  live.title = "After";
  live.brief = "Updated brief";
  live.triage = "Next group";
  live.send("tickets", project, 100);
  await shown(tab, "#detail-body", "Updated brief");
  await shown(tab, "#list", "After");
  await shown(tab, "#list", "Next group");
  await wait(batchDelay * 2);
  assert.deepEqual(live.requests.filter(r => !r.pathname.endsWith("/relations")).map(r => r.pathname).sort(), [base + "/tickets", base + "/tickets/t-1"]);
  assert.ok(live.requests.find(r => r.pathname.endsWith("t-1")).tag);
  await tap(tab, "tab:epics");
  await shown(tab, "#list", live.epic);
  live.requests.length = 0;
  live.send("epics", project, 30);
  await until(() => live.requests.some(r => r.pathname.endsWith("/epics")));
  await wait(batchDelay * 2);
  assert.deepEqual(live.requests.map(r => [r.pathname, r.status]), [[base + "/epics", 304]]);
  live.epic = "Renamed epic";
  live.send("epics");
  await shown(tab, "#list", live.epic);
  await tap(tab, "nav:integrations");
  await shown(tab, "#list", live.scope);
  live.requests.length = 0;
  live.scope = "Updated link";
  live.send("integration", "");
  await shown(tab, "#list", live.scope);
  assert.deepEqual(live.requests.map(r => r.pathname), ["/v1/integrations"]);
  assert.ok(live.requests[0].tag);
  assert.deepEqual(site.state.refused, []);
  assert.deepEqual(tab.problems, []);
});

test("a rename repaints selected project and integration headings, and a resume clears Paused", {skip}, async t => {
  const {tab, live} = await open(t);
  await tab.run(() => [...document.querySelectorAll('#list [data-key^="ticket:"]')].find(node => node.innerText.includes("Before")).click());
  await shown(tab, "#detail-body", live.brief);
  live.requests.length = 0;
  live.name = "Renamed project";
  live.send("projects");
  await shown(tab, "#projects", live.name);
  await shown(tab, "#main-heading", live.name);
  await shown(tab, "#tabs [aria-current]", "Tickets");
  await shown(tab, "#detail-body", live.brief);
  // The open detail tracks project-wide rules, so it revalidates without reloading the ticket list.
  await until(() => live.requests.some(r => r.pathname.endsWith("/relations")));
  assert.deepEqual(live.requests.map(r => r.pathname).sort(), ["/v1/projects", base + "/tickets/t-1", base + "/tickets/t-1/relations"]);
  live.linkState = "paused_restore";
  await tap(tab, "nav:integrations");
  const group = "#list .integrations-section[data-project]";
  await shown(tab, group + " h2", live.name);
  await shown(tab, group, "Paused");
  live.requests.length = 0;
  live.name = "New display name";
  live.send(["projects", "policy", "agents"]);
  await shown(tab, "#projects", live.name);
  await shown(tab, group + " h2", live.name);
  assert.equal(await tab.run(s => document.querySelector(s).getAttribute("aria-label"), group), live.name);
  assert.deepEqual(live.requests.map(r => r.pathname), ["/v1/projects"]);
  assert.ok(live.requests[0].tag);
  live.requests.length = 0;
  live.linkState = "active";
  live.send("integration", "");
  await tab.until("link resumed", s => !document.querySelector(s)?.innerText.includes("Paused"), group);
  await shown(tab, group, live.scope);
  assert.deepEqual(live.requests.map(r => r.pathname), ["/v1/integrations"]);
  assert.deepEqual(tab.problems, []);
});

test("hidden tabs release the socket, recheck on return and reconnect from applied coverage", {skip}, async t => {
  const {tab, live} = await open(t);
  live.title = "Seen once";
  live.send("tickets");
  await shown(tab, "#list", live.title);
  live.stream.end();
  await until(() => live.cursors.length === 2);
  assert.equal(live.cursors[1], live.cursor);
  const {targetId} = await tab.send("Target.createTarget", {url: "about:blank", background: false});
  await tab.until("another tab in front", () => document.hidden);
  await until(() => live.open === 0);
  const reads = live.requests.length;
  live.title = "Changed while hidden";
  await wait(1100);
  assert.deepEqual([live.requests.length, live.cursors.length], [reads, 2]);
  await tab.send("Target.closeTarget", {targetId});
  await tab.send("Page.bringToFront");
  await shown(tab, "#list", live.title);
  await until(() => live.cursors.length === 3);
  assert.equal(live.peak, 1);
  assert.equal(live.requests.filter(r => r.pathname.endsWith("/bootstrap")).length, 1);
  assert.deepEqual(tab.problems, []);
});

test("after leaving Agents, returning to a visible tab keeps tickets mounted through revalidation", {skip}, async t => {
  const {tab, live} = await open(t);
  await tap(tab, "nav:agents");
  await shown(tab, "#list", "Test Mac");
  live.extra = 30;
  await tap(tab, "project:" + project);
  await shown(tab, "#list", "Unchanged");
  await tab.run(() => document.querySelector('#list [data-key^="ticket:"]').click());
  await shown(tab, "#detail-body", live.brief);
  const snapshot = () => {
    const grid = document.querySelector("#list [role=grid]");
    const selected = grid?.querySelector('[aria-current="true"]');
    const other = grid?.querySelectorAll('[data-key^="ticket:"]')[1];
    const tools = document.querySelector("#toolbar").firstElementChild;
    const main = document.querySelector("#main");
    if (!window.before) { window.before = {grid, selected, other, tools}; main.scrollTop = 180; }
    return [grid === before.grid, selected === before.selected, other === before.other, tools === before.tools,
      selected?.innerText.includes("AA-1"), main.scrollTop];
  };
  const retained = [true, true, true, true, true, 180];
  assert.deepEqual(await tab.run(snapshot), retained);
  const {targetId} = await tab.send("Target.createTarget", {url: "about:blank", background: false});
  await tab.until("tab hidden", () => document.hidden);
  await until(() => live.open === 0);
  live.delay = true;
  live.title = "After";
  await tab.send("Target.closeTarget", {targetId});
  await tab.send("Page.bringToFront");
  await until(() => live.release);
  const pending = await tab.run(snapshot);
  live.delay = false;
  live.release();
  assert.deepEqual(pending, retained);
  await shown(tab, "#list", live.title);
  assert.deepEqual(await tab.run(snapshot), retained);
  await shown(tab, "#detail-body", live.brief);
  live.extra = 0;
  live.send("tickets");
  await tab.until("removed rows leave", () => document.querySelectorAll('#list [data-key^="ticket:"]').length === 1);
  assert.deepEqual(tab.problems, []);
});

test("returning from another screen restores the list immediately and refreshes it in place", {skip}, async t => {
  const {tab, live} = await open(t);
  live.extra = 30;
  live.send("tickets");
  await shown(tab, "#list", "Unchanged");
  await tab.run(() => { document.querySelector("#main").scrollTop = 220; });
  await tap(tab, "nav:agents");
  await shown(tab, "#list", "Test Mac");
  live.delay = true;
  live.title = "Updated during navigation";
  await tap(tab, "project:" + project);
  await until(() => live.release);
  const pending = await tab.run(() => {
    window.returnedGrid = document.querySelector("#list [role=grid]");
    return [returnedGrid?.innerText.includes("Before"), document.querySelector("#main").scrollTop];
  });
  live.delay = false;
  live.release();
  assert.deepEqual(pending, [true, 220]);
  await shown(tab, "#list", live.title);
  assert.equal(await tab.run(() => returnedGrid.isConnected && document.querySelector("#main").scrollTop === 220), true);
  assert.deepEqual(tab.problems, []);
});

test("an overtaking single-ticket change still verifies removals on a restored list", {skip}, async t => {
  const {tab, live} = await open(t);
  live.extra = 3;
  live.send("tickets");
  await shown(tab, "#list", "Unchanged");
  live.extra = 0;
  live.delay = true;
  live.send("tickets");
  await until(() => live.release);
  await tap(tab, "nav:agents");
  await shown(tab, "#list", "Test Mac");
  live.release();
  live.release = null;
  await tap(tab, "project:" + project);
  await until(() => live.release);
  await shown(tab, "#list", "Unchanged");
  live.delay = false;
  live.requests.length = 0;
  const change = JSON.stringify({project_id: project, projection: "tickets", tickets: [{id: "t-1", revision: "2"}]});
  live.title = "Changed during return";
  live.stream.write(`event: change\nid: overtake\ndata: ${change}\n\n`);
  await until(() => live.requests.some(r => r.pathname === base + "/tickets"));
  live.release();
  await shown(tab, "#list", live.title);
  assert.deepEqual(await tab.run(() => [
    document.querySelectorAll('#list [data-key^="ticket:"]').length,
    document.querySelector("#status").innerText.includes("Checking for updates"),
  ]), [1, false]);
  assert.equal(live.requests.find(r => r.pathname === base + "/tickets").ids, null);
  live.requests.length = 0;
  live.title = "Later change";
  live.stream.write(`event: change\nid: later\ndata: ${change}\n\n`);
  await shown(tab, "#list", live.title);
  assert.equal(live.requests.find(r => r.pathname === base + "/tickets").ids, "t-1");
  assert.deepEqual(tab.problems, []);
});
