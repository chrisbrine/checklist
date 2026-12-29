/* What the Needs You page does when the access of its reader ends, in a real browser: nothing that was read stays, comes back or is asked for with an old cursor, also while
 * other reads are still on their way. Only the choice of a command without a certain outcome stays, without a word of its request. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {ScriptedApp, ready} from "./needs-you-app.test.js";
import {field, minutesAgo, request, skip, ticket, useBench} from "./needs-you-bench.test.js";
import {states} from "./needs-you-states.test.js";

let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

const day = 'request:["alpha","req-day"]', server = 'request:["alpha","req-server"]', review = 'request:["alpha","req-review"]', backup = "field:window:text";
const until = (what, work, ...args) => tab.until(what, work, ...args);
/** All that is in the document, whether it can be seen or not. */
const everything = () => tab.run(() => document.body.innerHTML + [...document.querySelectorAll("textarea, input")].map(node => node.value).join());
const heading = () => tab.run(() => document.querySelector("#detail-heading").textContent);

/** The reader keeps only the project beta. The server answers for that one from now on. */
async function revoke() {
  const isKept = one => (one.summary ?? one).project_id === "beta";
  Object.assign(state, {requests: state.requests.filter(isKept), tickets: state.tickets.filter(isKept)});
  await tab.run(() => { window.app.state.projects = window.app.state.projects.filter(({id}) => id === "beta"); void window.page.applyGrants().catch(() => {}); });
}

/** A live change comes, and the read of the request is refused while the two lists are still on their way. */
async function refuseRequest() {
  state.held = [];
  await tab.run(() => { void window.live(); });
  for (const part of ["/requests/", "/v1/workspace", "/v1/tickets"]) await bench.holds(1, part);
  state.refuse = path => (path.includes("/requests/") ? 403 : null);
  bench.release("/requests/");
  await until("the refusal", () => window.page.pane.detail === null);
}

/** Sends an answer whose reply gets lost. */
async function loseAnswer() {
  await bench.open(states.choice.given());
  await bench.press(day);
  await bench.press("field:day:opt-day-1");
  state.answerCommand = () => "lost";
  await bench.press("action:answer");
  await until("Retry", () => document.querySelector("[data-key$=':answer:retry']"));
  state.answerCommand = () => null;
}

test("the request behind Your tickets does not come back when its project is gone", {skip}, async () => {
  await bench.open(states.form.given());
  await bench.press(server);
  await bench.write(backup, "Sunday night");
  await bench.press("segment:tickets");
  state.held = [];
  await revoke();
  assert.doesNotMatch(await everything(), /Set up the test server|Sunday night/);
  await bench.press("segment:requests");
  assert.deepEqual([await tab.run(() => document.querySelector("#detail").checkVisibility()), await bench.text(".ask-title")], [false, ["How many projects may one window show at the same time before the list is split into pages?"]]);
  await bench.holds(2);
  bench.release("", true);
  await until("the count", () => /Requests 1/.test(document.querySelector(".ask-segments").innerText));
  assert.doesNotMatch(await everything(), /Set up the test server|Sunday night/);
  assert.equal(await tab.run(() => [...window.app.writes.forms.keys()].some(key => key.includes("alpha"))), false, "the draft of the browser is gone too");
});

test("a receipt and the words for a screen reader go with their project", {skip}, async () => {
  await bench.open(states.choice.given());
  await bench.press(day);
  await bench.press("field:day:opt-day-1");
  await bench.press("action:answer");
  await until("the receipt", () => /Answered · Which release date/.test(document.querySelector(".ask-receipt")?.innerText));
  state.held = [];
  await revoke();
  await tab.run(() => new Promise(requestAnimationFrame));
  assert.doesNotMatch(await everything(), /Which release date|start page/);
  bench.release("", true);
});

test("counts and cursors of the old projects are gone at once, also when the server cannot answer", {skip}, async () => {
  const project_id = at => (at % 2 ? "alpha" : "beta");
  await bench.open({requests: Array.from({length: 120}, (_, at) => request(`p${at}`, `Item ${at}`, [field("t", "Write", "text")], {summary: {project_id: project_id(at), created_at: minutesAgo(at + 1)}})), tickets: Array.from({length: 100}, (_, at) => ticket(at, `Task ${at}`, {project_id: project_id(at)}))});
  assert.deepEqual(await bench.text(".ask-segments button"), ["Requests 120", "Your tickets 100"]);
  Object.assign(state, {version: 2, refuse: () => 503});
  await revoke();
  await until("the trouble", () => /Not up to date/.test(document.querySelector(".ask-list").innerText));
  assert.deepEqual([await bench.text(".ask-segments button"), await tab.run(() => [window.page.list.next, window.page.tickets.next, document.querySelector("[data-key='list:more']")])], [["Requests – could not be read", "Your tickets – could not be read"], [null, null, null]]);
  const before = state.reads.length;
  await tab.run(() => window.page.more());
  state.refuse = () => null;
  await bench.press("list:retry");
  await until("the counts", () => /Requests 60\s*Your tickets 50/.test(document.querySelector(".ask-segments").innerText));
  assert.deepEqual([state.reads.slice(before).filter(path => path.includes("cursor=v1")), await tab.run(() => window.page.list.rows.every(row => row.project_id === "beta"))], [[], true]);
});

test("a list that is empty after the change says that it loads, and not that nothing waits", {skip}, async () => {
  const given = states.choice.given();
  await bench.open({...given, requests: given.requests.slice(0, 2)});
  state.held = [];
  await revoke();
  assert.deepEqual(await bench.text(".ask-list"), ["Loading…"]);
  bench.release("", true);
  await until("the answer", () => /Nothing needs you/.test(document.querySelector(".ask-list").innerText));
});

test("a reply that comes after the project went away names nothing of the request", {skip}, async () => {
  await bench.open(states.choice.given());
  await bench.press(day);
  await bench.press("field:day:opt-day-1");
  const requests = [...state.requests];
  state.held = [];
  await bench.press("action:answer");
  await bench.holds(1);
  await revoke();
  assert.doesNotMatch(await everything(), /Which release date|Friday 8 January/);
  state.requests = requests;
  bench.release("/v1/commands/");
  await until("the receipt", () => document.querySelector(".ask-receipt"));
  assert.deepEqual([await bench.text(".ask-receipt"), state.commands.length], [["Answered · a request that you can no longer see"], 1]);
  assert.doesNotMatch(await everything(), /Which release date|Friday 8 January/);
  state.requests = requests.filter(({summary}) => summary.project_id === "beta");
  bench.release("", true);
});

for (const [name, leave] of [["open", async () => {}], ["behind Your tickets", () => bench.press("segment:tickets")]]) {
  test(`an unconfirmed answer keeps its exact Retry and Discard without a word of the request, when that was ${name}`, {skip}, async () => {
    await loseAnswer();
    await leave();
    const requests = [...state.requests];
    await revoke();
    assert.doesNotMatch(await tab.run(() => JSON.stringify([window.page.steps.parked, window.page.pane.row])), /Which release date/, "not in memory either");
    if (name !== "open") await bench.press("segment:requests");
    await until("Retry", () => document.querySelector("[data-key='request:alpha:req-day:answer:retry']"));
    assert.equal(await heading(), "Request");
    assert.match((await bench.text("#detail-body"))[0], /^This request is no longer available\. Previous answer was not confirmed\..*Retry exact request Discard/);
    assert.doesNotMatch(await everything(), /Which release date|Friday 8 January|Both days fit/);
    await tab.run(() => document.querySelector("[data-key='request:alpha:req-day:answer:retry']").focus());
    await bench.live();
    assert.equal(await bench.focused(), "request:alpha:req-day:answer:retry", "a live change does not take the focus away");
    assert.deepEqual(state.reads.slice(-3).filter(path => path.includes("/requests/")), [], "a project that is gone is not asked for");
    state.requests = requests;
    await bench.press("request:alpha:req-day:answer:retry");
    await until("the receipt", () => document.querySelector(".ask-receipt"));
    const [first, second] = state.commands;
    assert.deepEqual([second.id, second.args, second.isRepeat, await bench.text(".ask-receipt")], [first.id, first.args, true, ["Answered · a request that you can no longer see"]]);
  });
}

test("a place or an alert in a project that is gone gives no name and no read", {skip}, async () => {
  await bench.open(states.choice.given());
  await tab.run(() => { window.app.state.projects = window.app.state.projects.filter(({id}) => id === "beta"); });
  state.requests = state.requests.filter(({summary}) => summary.project_id === "beta");
  const before = state.reads.length;
  await tab.run(() => window.page.enter({project: "alpha", id: "req-day"}));
  assert.deepEqual([await heading(), await bench.text("#detail-body p")], ["Request", ["This request is no longer available."]]);
  assert.deepEqual(state.reads.slice(before).filter(path => path.includes("/requests/")), []);
});

test("a refused request leaves the page at once, although the lists are still being read", {skip}, async () => {
  await bench.open(states.form.given());
  await bench.press(server);
  await bench.write(backup, "Sunday night");
  await refuseRequest();
  assert.deepEqual([await heading(), await bench.text("#detail-body"), await bench.focused(), state.held.length], ["Request", ["Your access does not include this request."], "detail-heading", 2]);
  assert.doesNotMatch(await tab.run(() => document.querySelector("#detail").innerHTML), /Painter|Two offers fit|Sunday night|textarea|Backup window/);
  bench.release("", true);
});

/** Sends an answer, and holds its reply. */
async function holdAnswer(given, row, choice, action) {
  await bench.open(given);
  await bench.press(row);
  await bench.press(choice);
  state.held = [];
  await bench.press(action);
  await bench.holds(1);
}
/** What the page says beside the list: the request, the receipt, and the last words for a screen reader. */
const said = () => tab.run(() => ["#detail", "#announcer", ".ask-receipt"].map(part => document.querySelector(part)?.innerHTML ?? "").join());

for (const [name, given, row, choice, action, receipt, words] of [
  ["a part", states.form.given, server, "field:region:opt-region-0", "action:partial", "Part sent", /Size|Who may log in|Backup window|Set up the test server/],
  ["a whole answer", states.choice.given, day, "field:day:opt-day-1", "action:answer", "Answer recorded", /Which release date|Friday 8 January|Approve the new/],
]) {
  test(`the reply to ${name} that comes after its request was refused names nothing of it`, {skip}, async () => {
    await holdAnswer(given(), row, choice, action);
    await tab.run(() => { void window.live(); });
    await bench.holds(4);
    state.refuse = path => (path.includes("/requests/") ? 403 : null);
    bench.release("/requests/");
    await until("the refusal", () => window.page.pane.ended === "denied");
    bench.release("/v1/commands/");
    await until("the receipt", () => document.querySelector(".ask-receipt"));
    assert.deepEqual([await bench.text(".ask-receipt"), await heading(), state.held.length >= 2, state.commands.length], [[receipt], "Request", true, 1], "the lists are still on their way");
    assert.doesNotMatch(await said(), words);
    bench.release("", true);
    await bench.live();
    assert.doesNotMatch(await said(), words);
    assert.deepEqual(await tab.run(() => window.said.filter(Boolean)), [receipt], "it was said once, and in these words");
  });
}

test("the reply names nothing either when another request of the project was refused, or the whole list", {skip}, async () => {
  const none = "Answered · a request that you can no longer see";
  await holdAnswer(states.choice.given(), day, "field:day:opt-day-1", "action:answer");
  state.refuse = path => (path.includes("/requests/") ? 403 : null);
  await bench.press('request:["alpha","req-page"]');
  await bench.holds(2);
  bench.release("/requests/");
  await until("the refusal", () => window.page.pane.ended === "denied");
  bench.release("", true);
  await until("the receipt", () => document.querySelector(".ask-receipt"));
  assert.deepEqual(await bench.text(".ask-receipt"), [none]);
  assert.doesNotMatch(await said(), /Which release date/);
  await holdAnswer(states.choice.given(), day, "field:day:opt-day-1", "action:answer");
  await tab.run(() => { window.page.close(); void window.live(); });
  await bench.holds(3);
  state.refuse = path => (path.startsWith("/v1/workspace") ? 403 : null);
  bench.release("/v1/workspace");
  await until("an empty list", () => !document.querySelector(".ask-row"));
  bench.release("", true);
  await until("the receipt", () => document.querySelector(".ask-receipt"));
  assert.deepEqual([await bench.text(".ask-receipt"), (await everything()).includes("Which release date")], [[none], false]);
});

test("a refused request keeps the exact Retry and Discard of its answer, and the receipt names nothing", {skip}, async () => {
  await loseAnswer();
  state.refuse = path => (path.includes("/requests/") ? 403 : null);
  await bench.live();
  assert.match((await bench.text("#detail-body"))[0], /^Your access does not include this request\. Previous answer was not confirmed\..*Retry exact request Discard/);
  await bench.press("request:alpha:req-day:answer:retry");
  await until("the receipt", () => document.querySelector(".ask-receipt"));
  const [first, second] = state.commands;
  assert.deepEqual([second.id, second.args, second.isRepeat, await bench.text(".ask-receipt")], [first.id, first.args, true, ["Answer recorded"]]);
  assert.doesNotMatch(await said(), /Which release date/);
});

test("a reply that comes after the owner left the page draws nothing over the next one", {skip}, async () => {
  await holdAnswer(states.choice.given(), day, "field:day:opt-day-1", "action:answer");
  await tab.run(() => { window.page.clear(); document.querySelector("#toolbar").textContent = "The next page"; document.querySelector("#detail-body").textContent = "Its ticket"; });
  const before = state.reads.length;
  bench.release("", true);
  await until("the words", () => window.said.some(text => /^Answered/.test(text)));
  await tab.run(() => new Promise(done => setTimeout(done, 100)).then(() => window.page.draw())); // The receipt draws once more when its eight seconds are over.
  assert.deepEqual(await tab.run(() => ["#toolbar", "#detail-body", "#list"].map(part => document.querySelector(part).textContent)), ["The next page", "Its ticket", ""]);
  assert.equal(state.reads.length, before);
});

test("a refusal takes the title out of the receipt and out of the words for a screen reader", {skip}, async () => {
  await bench.open(states.choice.given());
  await bench.press("status:all");
  await bench.press(day);
  await bench.press("field:day:opt-day-1");
  await bench.press("action:answer");
  await until("the receipt", () => window.page.pane.detail?.summary.status === "answered" && document.querySelector(".ask-receipt"));
  state.refuse = path => (path.includes("/requests/") ? 403 : null);
  await tab.run(() => window.app.notify("Answered · Which release date?"));
  await bench.live();
  await tab.run(() => { window.page.close(); return new Promise(requestAnimationFrame); });
  assert.deepEqual([await bench.text(".ask-receipt"), await tab.run(() => document.querySelector("#announcer").textContent)], [[], ""]);
});

test("a refused review takes its pictures, its open viewer and its files along, and a refused list of files goes alone", {skip}, async () => {
  await bench.open(states.review.given());
  await states.review.steps(bench);
  state.refuse = path => (path.includes("/files?") ? 403 : null);
  await bench.press("look:earlier_request:0");
  await until("the viewer", () => document.querySelector(".ask-viewer"));
  state.held = [];
  await tab.run(() => { void window.live(); });
  for (const part of ["/requests/", "/v1/workspace", "/v1/tickets"]) await bench.holds(1, part);
  bench.release("/requests/");
  await bench.holds(1, "/files?");
  bench.release("/files?");
  await until("no viewer", () => !document.querySelector("dialog"));
  assert.deepEqual([await tab.run(() => document.querySelectorAll(".ask-picture").length), (await bench.text(".ask-files li")).length, state.held.filter(({url}) => /workspace|tickets\?/.test(url)).length], [1, 0, 2], "the lists on the left are still on their way");
  bench.release("", true);
  await bench.press("file:look");
  await refuseRequest();
  assert.deepEqual(await tab.run(() => [document.images.length, document.querySelector("dialog"), document.activeElement.id]), [0, null, "detail-heading"]);
  bench.release("", true);
});

test("a refusal takes the request from the strip of the app, once, and an edit that is still under way finds no field", {skip}, async () => {
  const desk = new ScriptedApp(bench);
  await desk.open(states.form.given());
  await bench.press(server);
  await ready(tab);
  desk.held = [];
  await bench.write(backup, "Night");
  state.refuse = path => (path.includes("/requests/") ? 403 : null);
  await bench.live();
  assert.deepEqual([desk.kinds("deselect").length, await tab.run(() => window.page.pane.draft), await heading()], [1, null, "Request"]);
  for (const send of desk.held.splice(0)) send();
  await desk.tell();
  await bench.live();
  assert.deepEqual([desk.kinds("deselect").length, await bench.text("#detail-body")], [1, ["Your access does not include this request."]]);
  state.refuse = () => null;
  await tab.run(() => window.app.reader.clear()); // A new session of the browser asks again.
  await bench.live();
  await ready(tab);
  assert.deepEqual([desk.kinds("request_selection").length, await tab.run(key => document.querySelector(`[data-key='${key}']`).value, backup)], [2, "Night"], "the app still has the text, and gives it back with the access");
});

test("a failure for now keeps the text, and a request that is missing keeps its title and the text", {skip}, async () => {
  await bench.open(states.form.given());
  await bench.press(server);
  await bench.write(backup, "Sunday night");
  state.refuse = path => (path.includes("/requests/") ? 503 : null);
  await bench.live();
  assert.deepEqual([await bench.focused(), await tab.run(key => document.querySelector(`[data-key='${key}']`).value, backup), (await bench.text(".ask-trouble p"))], [backup, "Sunday night", ["Not up to date"]]);
  state.refuse = path => (path.includes("/requests/") ? 404 : null);
  await bench.live();
  assert.deepEqual([await heading(), (await bench.text("#detail-body"))[0]], ["Set up the test server", "This request is no longer available. Not sent Sunday night Next request"]);
});
