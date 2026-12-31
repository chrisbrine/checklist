import assert from "node:assert/strict";
import {test} from "node:test";
import {projectSelector} from "./routes.js";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {timelineNodes} = await import("./workspace-activity-view.js");
const {ActivityPage} = await import("./workspace-activity.js");

const row = (id, more = {}) => ({id, project_id: "p1", kind: "ticket_created", created_at: new Date().toISOString(), data: {}, ...more});
const data = (rows, more = {}) => ({rows, total: String(rows.length), next_cursor: null, previous_cursor: null, has_more: false, ...more});
const app = {state: {projects: [{id: "p1", name: "One"}]}, projectName: id => ({p1: "One"})[id] ?? ""};
const textOf = nodes => nodes.filter(Boolean).map(node => node.textContent).join(" ");
const drawn = more => timelineNodes({app, ports: {}, scope: {project: null, text: ""}, error: null, hasNewer: false, isExact: false, isSearching: false, data: data([]), ...more});

test("the path has only the query names of the contract, and the search is cut at its limit", () => {
  const page = new ActivityPage(app);
  assert.deepEqual(page.paths(), ["/v1/workspace/activity?limit=50"]);
  page.scope = {project: "p1", text: "lamp & light"};
  assert.deepEqual(page.paths(), [`/v1/workspace/activity?project_id=${projectSelector("p1")}&text=lamp+%26+light&limit=50`]);
});

test("each event says what happened in plain words, where and why", () => {
  const text = textOf(drawn({data: data([row("a", {kind: "review_recorded", data: {reason: "<img src=x onerror=alert(1)>"}})], {total: "9007199254740993"})}));
  assert.match(text, /Review recorded/);
  assert.match(text, /One/);
  assert.match(text, /<img src=x onerror=alert\(1\)>/, "a reason is text");
  assert.match(text, /9,007,199,254,740,993 matching/, "the number is not rounded");
});

test("only what the server names as a destination is a link", () => {
  const opened = [], ports = {openTicket: (...ids) => opened.push(ids)}, buttons = more => drawn({ports, data: data([row("a", more)])}).filter(Boolean).flatMap(node => node.querySelectorAll("button")).filter(node => node.classes.has("event-ticket"));
  assert.equal(buttons({}).length, 0);
  const [link] = buttons({task_id: "t1"});
  link.listeners.get("click")[0]();
  assert.deepEqual(opened, [["p1", "t1"]]);
  const readOnly = drawn({data: data([row("a", {task_id: "t1"})])}).filter(Boolean);
  assert.ok(readOnly.every(node => !node.querySelectorAll("button").some(btn => btn.classes.has("event-ticket"))), "a place that cannot open tickets shows no dead link");
});

test("the order of the server stays, and a day has one heading", () => {
  const at = days => new Date(Date.now() - days * 24 * 3_600_000).toISOString(), rows = [row("c", {kind: "third"}), row("a", {kind: "first"}), row("b", {kind: "second", created_at: at(1)}), row("d", {kind: "fourth", created_at: at(1)})];
  const nodes = drawn({data: data(rows)}).filter(Boolean), headings = nodes.flatMap(node => node.querySelectorAll("h2")).map(node => node.textContent);
  assert.deepEqual(headings, ["Today", "Yesterday"]);
  assert.match(textOf(nodes), /Third.*First.*Second.*Fourth/);
});

test("an empty timeline, one without a match, and one that is still read say different things", () => {
  assert.match(textOf(drawn({})), /0 matching.*Nothing happened here yet/);
  assert.match(textOf(drawn({scope: {project: null, text: "x"}})), /Nothing matches this search/);
  assert.match(textOf(drawn({data: null})), /Loading activity/);
});
