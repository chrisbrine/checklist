import assert from "node:assert/strict";
import {test} from "node:test";
import {ScriptedApp} from "./needs-you-app.test.js";
import {field, request, skip, useBench} from "./needs-you-bench.test.js";
import {states} from "./needs-you-states.test.js";

let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

const count = async () => (await bench.text(".ask-segments button"))[0];
const query = () => tab.run(() => document.querySelector("[data-key='search']").value);
const totals = path => path.startsWith("/v1/workspace?") && path.endsWith("&limit=1");

async function search(desktop = false) {
  const given = states.choice.given();
  if (desktop) await new ScriptedApp(bench).open(given);
  else await bench.open(given);
  assert.equal(state.reads.filter(totals).length, 0);
  await bench.write("search", "release date");
  await tab.until("one match", () => document.querySelectorAll(".ask-title").length === 1);
  assert.equal(await count(), "Requests 3");
}

for (const desktop of [false, true]) {
  test(`a live answer during search refreshes both totals in the ${desktop ? "desktop" : "browser"} page`, {skip}, async () => {
    await search(desktop);
    Object.assign(state.requests[0].summary, {status: "answered", revision: "908"});
    state.requests[0].actions = [];
    state.version += 1;
    assert.equal(await bench.live(), "current");
    assert.deepEqual(await bench.text(".ask-title"), []);
    assert.equal(await count(), "Requests 2");
    state.requests[1].summary.status = "snoozed";
    state.version += 1;
    assert.equal(await bench.live(), "current");
    assert.deepEqual([await count(), await query(), await bench.focused()], ["Requests 1", "release date", "search"]);
    assert.deepEqual(await bench.text(".pill"), ["Open", "Snoozed 1", "Answered", "All"]);
    assert.equal(state.reads.filter(totals).length, 3);
  });
}

test("answering the only match keeps the project total on return", {skip}, async () => {
  await bench.open(states.choice.given());
  await tab.run(() => { window.app.state.inbox = {}; window.app.persistNav = () => {}; });
  await bench.write("search", "release date");
  await tab.until("one match", () => document.querySelectorAll(".ask-title").length === 1);
  await bench.press('request:["alpha","req-day"]');
  await bench.press("field:day:opt-day-1");
  await bench.press("action:answer");
  await tab.until("updated count", () => /Requests 2/.test(document.querySelector(".ask-segments").innerText));
  assert.equal(state.commands.length, 1);
  await tab.run(async () => { window.page.clear(); await window.page.enter(); });
  assert.deepEqual([await query(), await count(), await bench.text(".ask-title")], ["release date", "Requests 2", []]);
});

test("late replies cannot replace a new project's total during a desktop search", {skip}, async () => {
  await search(true);
  state.held = [];
  await tab.run(() => { window.previousRead = window.live(); });
  await bench.holds(1, "&limit=1");
  const old = state.held;
  state.held = [];
  await tab.run(() => { void window.page.setFilter({project: "beta"}); });
  await bench.holds(1, "&limit=1");
  assert.equal(await count(), "Requests");
  bench.release("", true);
  await tab.until("project total", () => /Requests 1/.test(document.querySelector(".ask-segments").innerText));
  for (const reply of old) reply();
  await tab.run(() => window.previousRead);
  assert.deepEqual([await count(), await query(), await bench.text(".ask-title")], ["Requests 1", "release date", []]);
  assert.match(state.reads.filter(totals).at(-1), /project_id=p1_62657461&/);
});

test("grant loss clears totals before a failed read and retry uses only retained projects", {skip}, async () => {
  await search();
  state.held = [];
  await tab.run(() => { window.oldScope = window.live(); });
  await bench.holds(1, "&limit=1");
  const previous = state.held;
  state.held = null;
  state.requests = state.requests.filter(one => one.summary.project_id === "beta");
  state.tickets = state.tickets.filter(one => one.project_id === "beta");
  state.refuse = path => totals(path) ? 503 : null;
  await tab.run(async () => {
    window.app.state.projects = window.app.state.projects.filter(({id}) => id === "beta");
    await window.page.applyGrants().catch(() => {});
  });
  assert.equal(await count(), "Requests – could not be read");
  state.refuse = () => null;
  for (const reply of previous) reply();
  await tab.run(() => window.oldScope);
  assert.equal(await count(), "Requests – could not be read");
  assert.equal(await bench.live(), "current");
  assert.deepEqual([await count(), await query(), await bench.text(".ask-title")], ["Requests 1", "release date", []]);
  state.refuse = path => totals(path) ? 403 : null;
  assert.equal(await bench.live(), "current");
  assert.equal(await count(), "Requests – could not be read");
});

test("paging a search reuses its totals until a cursor reset", {skip}, async () => {
  const requests = Array.from({length: 110}, (_, i) => request(`date-${i}`, `Date ${i}`, [field("q", "When?", "text")]));
  requests.push(request("other", "Another question", [field("q", "Why?", "text")]));
  await bench.open({requests});
  await tab.run(() => window.page.showList("", "Date"));
  await tab.run(() => window.page.more());
  assert.deepEqual([await count(), state.reads.filter(totals).length], ["Requests 111", 1]);
  state.requests.pop();
  state.version += 1;
  await tab.run(() => window.page.more());
  assert.deepEqual([await count(), state.reads.filter(totals).length], ["Requests 110", 2]);
});
