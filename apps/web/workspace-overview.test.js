import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {overviewDigest, canClear, trackDigest, digestTitle} from "./workspace-overview-digest.js";
import {clipped, groupPage, names, overviewRows, requestCount, summaryPage, ticketKey} from "./workspace-overview-model.js";
import {boundedRead, overviewRead, requestRead} from "./workspace-overview-reads.js";
import {CapabilityRefused, TemporaryReadFailure} from "./read.js";
import {overviewView} from "./workspace-overview-view.js";

installDom();
const projects = new Map([["a", {name: "Alpine"}], ["b", {name: "Bay"}]]);
const ticket = (id, project_id = "a") => ({project_id, id: String(id), key: "A-" + id, title: `Ticket ${id}`});
const rows = (start, size) => Array.from({length: size}, (_, n) => ticket(n + start));
const page = (rows = [], total = String(rows.length)) => ({rows, total, has_more: false, next_cursor: null, previous_cursor: null});
const empty = () => Object.fromEntries(Object.keys(names).map(key => [key, page()]));
const data = groups => ({schema_version: 1, workspace_version: 1, surface: "overview", groups});
const projectRow = (id, ticket_count) => ({id, project_id: id, ticket_count});
const request = (id, state = "open") => ({...ticket(id), kind: "request", state});
const verdict = (id, task) => ({...ticket(id), task_id: String(task), verdict: "pass"});
const summary = {schema_version: 1, tickets_page: {requests_available: true, tickets_available: true,
  overview_requests: [request(1), request(2), request(3), request(4)], overview_request_count: "4", overview_snoozed_count: "1",
  tasks: [ticket(3)], matched_count: "1", has_more: false, next_cursor: null}};
const view = {projects, visit: {first: true}, text: ""};

test("two visible projects with 7 and 0, four requests and one search hit are independent totals", () => {
  const groups = empty();
  groups.project_counts = page([projectRow("b", "0"), projectRow("a", "7")]);
  const overview = overviewRows(data(groups), projects);
  assert.deepEqual(overview.projects.map(row => row.ticket_count), ["7", "0"]);
  assert.equal(groups.project_counts.total, "2");
  const result = summaryPage(summary, projects);
  assert.equal(requestCount(result.requests), "4 total · 1 snoozed");
  assert.equal(result.tickets.total, "1");
  const [working, requests] = overviewView(view, {overview, summary: result});
  assert.equal(working.dataset.group, "working");
  assert.equal(requests.querySelectorAll("li").length, 3);
  assert.match(requests.textContent, /Open Needs You/);
  assert.doesNotMatch(requests.textContent, /Show all 4/);
  assert.equal(requestCount({rows: [], total: "0"}), "0");
  const partial = {rows: result.requests.rows.slice(0, 3), total: "4"};
  assert.equal(requestCount(partial, "1"), "4 total · 1 snoozed");
  assert.match(requestCount(partial), /includes snoozed/);
});

test("17-row cap with active work, priority for completions, repeated verdicts and hidden groups without cursors", () => {
  const scope = new Map(["Zulu", "Echo", "Bay", "Cape", "Delta", "Acre"].map((name, order) => [String(order), {name, order}]));
  const groups = empty();
  // The service ranks by name before applying the page limit. Bootstrap is in a different order.
  groups.project_counts = page(["5", "2", "3", "4", "1", "0"].map(id => projectRow(id, "7")));
  groups.needs_recovery = page(rows(1, 4));
  groups.needs_quiet = page(rows(1, 5));
  groups.needs_active = page([ticket(1), ticket(1, "b")]);
  groups.recent_reviews = page([verdict(1, 6), verdict(2, 7), verdict(3, 7), verdict(4, 8), verdict(5, 9)]);
  groups.completed_since = page(rows(6, 3));
  groups.recent_reviews.rows[3].task_id = "14";
  const all = new Map([...scope, ...projects]);
  const overview = overviewRows(data(groups), all);
  assert.deepEqual(overview.projects.map(row => scope.get(row.id).name), ["Acre", "Bay", "Cape", "Delta", "Echo"]);
  assert.deepEqual(overview.working.map(row => row.group), ["needs_recovery", "needs_recovery", "needs_active"]);
  assert.deepEqual(overview.completed.map(row => row.id), ["6", "7", "8"]);
  assert.deepEqual(overview.results.map(row => row.task_id), ["14", "9"]);
  assert.ok(clipped(groups.recent_reviews, overview.results));
  groups.recent_reviews.rows.push(verdict(6, 10));
  groups.recent_reviews.total = "6";
  const model = overviewRows(data(groups), all);
  const nodes = overviewView({...view, projects: all}, {overview: model, summary: summaryPage(summary, all)});
  assert.deepEqual(nodes.map(section => section.querySelectorAll("li").length), [3, 3, 3, 3, 5]);
  assert.match(nodes[0].textContent, /Recovery4Show all/);
  assert.match(nodes[2].textContent, /Show all 6/);
  const keys = [...model.working, ...model.results, ...model.completed].map(ticketKey);
  assert.equal(keys.length, new Set(keys).size);
  assert.equal(groups.recent_reviews.rows.length, 6);
});

test("rank by exact decimal count without mutating the server page", () => {
  const groups = empty(), server = [projectRow("a", "9007199254740992"), projectRow("b", "9007199254740993")];
  groups.project_counts = page(server);
  assert.deepEqual(overviewRows(data(groups), projects).projects, [server[1], server[0]]);
  assert.equal(server[0].id, "a");
  assert.equal(clipped({...page(), has_more: true}, []), true);
});

test("unauthorized slices cannot accidentally supply a count, and foreign and duplicate rows reject whole replies", () => {
  const read = changes => summaryPage({...summary, tickets_page: {...summary.tickets_page, ...changes}}, projects);
  assert.equal(read({requests_available: false}).requests, null);
  assert.equal(read({tickets_available: false}).tickets, null);
  assert.throws(() => read({overview_requests: [ticket(1, "hidden")]}));
  assert.throws(() => read({tasks: [ticket(1), ticket(1)], matched_count: "9"}));
  assert.throws(() => read({matched_count: -1}));
  assert.throws(() => read({has_more: true}));
  assert.throws(() => read({previous_cursor: "bad cursor"}));
  for (const change of [{surface: "needs_review"}, {workspace_version: 2}, {total: "01"},
    {rows: [projectRow("hidden", "3")]}, {rows: [{...projectRow("a", "7"), id: "b"}]}]) {
    assert.throws(() => groupPage({...page([projectRow("a", "7")]), workspace_version: 1, surface: "project_counts", ...change},
      "project_counts", projects));
  }
});

test("first window, clipped revisit, clock reversal, separate project and session, monotonic advance and Clear", () => {
  let time = Date.parse("2026-12-26T19:00:00Z");
  const memory = overviewDigest(() => time), first = memory.begin(null);
  assert.match(digestTitle(first), /Last 24 hours/);
  assert.equal(first.since, "2026-12-25T19:00:00.000Z");
  time += 300000;
  const next = memory.begin(null);
  assert.equal(next.since, first.since);
  assert.notEqual(memory.begin("a").since, next.since);
  next.advance();
  first.advance();
  assert.equal(Date.parse(memory.begin(null).since), time);
  time -= 90000;
  const rollback = memory.begin(null);
  assert.equal(Date.parse(rollback.since), time);
  rollback.advance();
  time += 100000;
  assert.equal(Date.parse(rollback.clear().since), time);
  memory.revoke("a");
  assert.equal(memory.begin("a").first, true);
  memory.reset();
  assert.equal(memory.begin(null).first, true);
});

test("51 completions require both pages in the same chain, wrong totals and missing middle pages never clear", () => {
  const start = {...page(rows(1, 50), "51"), has_more: true, next_cursor: "second"};
  const end = {...page([ticket(51)], "51"), previous_cursor: "previous"};
  const trail = trackDigest([], null, start);
  assert.equal(canClear(trail, start), false);
  assert.equal(canClear(trackDigest(trail, "second", end), end), true);
  assert.equal(canClear(trackDigest(trail, "other", end), end), false);
  assert.equal(canClear(trackDigest(trail, "second", {...end, total: "52"}), end), false);
  assert.equal(canClear(trackDigest([], null, page()), page()), false);
  const revisit = trackDigest(trackDigest(trail, "second", end), "previous", start);
  assert.equal(canClear(trackDigest(revisit, "second", end), end), true);
  const duplicate = {...end, rows: [ticket(50)]};
  assert.equal(canClear(trackDigest(trail, "second", duplicate), duplicate), false);
});

test("search uses only summary, focused digest takes a fresh 50-row request and other groups omit since", async () => {
  const calls = [], signal = new AbortController().signal;
  const read = async query => {
    calls.push(query);
    if (query.surface === "summary") return summary;
    return {...page(), workspace_version: 1, surface: query.surface};
  };
  const scope = {project: "a", allowed: projects, cursor: null, visit: {since: "2026-12-26T19:00:00Z"}};
  await overviewRead(read, signal, {...scope, text: "Dawn"});
  await overviewRead(read, signal, {...scope, group: "completed_since"});
  await overviewRead(read, signal, {...scope, group: "needs_active"});
  assert.deepEqual(calls, [
    {surface: "summary", text: "Dawn", limit: 25, cursor: null, project_id: "a"},
    {surface: "completed_since", since: scope.visit.since, limit: 50, cursor: null, project_id: "a"},
    {surface: "needs_active", limit: 50, cursor: null, project_id: "a"},
  ]);
});

test("a request preview projects only title, state and instructions for its exact target", async () => {
  const row = request(6);
  const read = () => ({item: {summary: {...row, status: "open"}, description: "Check it", fields: ["private"]}});
  const signal = new AbortController().signal;
  assert.deepEqual(await requestRead(read, row, signal), {summary: {title: row.title, status: "open"}, description: "Check it"});
  assert.equal(await requestRead(read, {...row, project_id: "b"}, signal), null);
});

test("empty workspace has real zeros and no placeholders or request cards", () => {
  const overview = overviewRows(data(empty()), new Map());
  const nodes = overviewView(view, {overview, summary: {requests: page()}});
  assert.equal(nodes[0].textContent, "Working nowNo work in progress.");
  assert.ok(nodes.every(node => !node.querySelector("li")));
  assert.equal(nodes.length, 1);
});

test("focused verdicts keep every review, including different outcomes on the same ticket", () => {
  const result = page([verdict(1, 7), {...verdict(2, 7), verdict: "changes_requested"}]);
  const opened = [];
  const [node] = overviewView({...view, group: "recent_reviews", openTicket: (...args) => opened.push(args)}, {group: result});
  assert.match(node.textContent, /Passed.*Changes requested/);
  for (const li of node.querySelectorAll("li")) li.querySelector("button").listeners.get("click")[0]();
  assert.deepEqual(opened, [["a", "7"], ["a", "7"]]);
});

test("host counts win over open state, even when the whole list fits", () => {
  const three = {rows: [request(1), request(2), request(3)], total: "3"};
  assert.equal(requestCount(three, "1"), "3 total · 1 snoozed");
  assert.equal(requestCount(three, "0"), "3 total");
  assert.equal(requestCount({...three, actionable: "2"}), "3 total · 1 snoozed");
  const newer = {...summary.tickets_page, overview_snoozed_count: undefined, overview_actionable_count: "2"};
  const result = summaryPage({...summary, tickets_page: newer}, projects, {snoozed: "1"});
  assert.equal(requestCount(result.requests), "4 total · 2 snoozed");
});

test("a host that ignores cancellation cannot extend a deadline", async () => {
  const controller = new AbortController();
  const pending = boundedRead(controller.signal, () => new Promise(() => {}));
  controller.abort(new TemporaryReadFailure());
  await assert.rejects(pending, TemporaryReadFailure);
});

test("temporary outages retain earlier groups, a refusal and a crossed response discard them", async () => {
  const signal = new AbortController().signal;
  const scope = {allowed: projects, visit: {since: "2026-12-26T19:00:00Z"}};
  const previous = await overviewRead(q => q.surface === "summary" ? summary : data(empty()), signal, scope);
  const result = await overviewRead(q => {
    if (q.surface === "summary") throw new CapabilityRefused();
    throw new TemporaryReadFailure();
  }, signal, {...scope, previous});
  assert.equal(result.summary, undefined);
  assert.equal(result.overview, previous.overview);
  assert.ok(result.failed && result.stale && result.retryable);
  const crossed = {...summary, tickets_page: {...summary.tickets_page, tasks: [ticket(5, "secret")]}};
  const invalid = await overviewRead(() => crossed, signal, {...scope, text: "find", previous});
  assert.deepEqual([Object.keys(invalid), invalid.failed, invalid.error.message], [["failed", "error"], true, "Unexpected Overview response"]);
});

test("a worker that ended can need recovery without the ticket being blocked", () => {
  const rows = [{...ticket(1), category: "active", attempt: {state: "ended"}}, {...ticket(2), category: "blocked"}];
  const [node] = overviewView({...view, group: "needs_recovery"}, {group: page(rows)});
  const [ended, blocked] = node.querySelectorAll("li");
  assert.match(ended.textContent, /Needs recovery/);
  assert.doesNotMatch(ended.textContent, /Blocked/);
  assert.match(blocked.textContent, /Blocked/);
});

test("a server checkpoint has a handler, relative time and exact local title", () => {
  const last_checkpoint = new Date(Date.now() - 45 * 60000).toISOString();
  const row = {...ticket(1), attempt: {state: "active", handler: "Guide team", last_checkpoint}};
  const [node] = overviewView({...view, group: "needs_active"}, {group: page([row])});
  assert.doesNotMatch(node.textContent, /T\d\d:/);
  assert.match(node.textContent, /Guide team.*Last update 45.*ago/);
  assert.ok(node.querySelector("time").getAttribute("title"));
});

test("absent and denied groups have no counts, links or influence on authorized groups", () => {
  const groups = empty();
  groups.project_counts = page([projectRow("a", "7")]);
  groups.completed_since = page([ticket(1)]);
  groups.needs_recovery = {available: false};
  delete groups.recent_reviews;
  delete groups.needs_review;
  const overview = overviewRows(data(groups), projects);
  const nodes = overviewView(view, {overview, summary: {requests: page()}});
  const text = nodes.filter(Boolean).map(node => node.textContent).join(" ");
  assert.match(text, /Alpine7/);
  assert.match(text, /Ticket 1/);
  assert.doesNotMatch(text, /Recovery|Latest results|Ready for review/);
  delete groups.completed_since;
  delete groups.project_counts;
  assert.doesNotThrow(() => overviewView(view, {overview: overviewRows(data(groups), projects), summary: {requests: page()}}));
});
