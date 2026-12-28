/* The Activity page in a real browser: the count, the pages, the search, and an older page that no live change moves. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {event, skip, useBench} from "./workspace-agents-bench.test.js";

let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

const many = (count, more = () => ({})) => Array.from({length: count}, (_, at) => event(`e${at}`, `step_${at}`, at, more(at)));
const kinds = () => bench.text(".event .title");
const until = (what, word) => tab.until(what, wanted => document.querySelector(".event .title")?.textContent === wanted, word);
const type = text => tab.run(words => { const field = document.querySelector("input[type=search]"); field.focus(); field.value = words; field.dispatchEvent(new Event("input", {bubbles: true})); }, text);
const wait = milliseconds => new Promise(done => setTimeout(done, milliseconds));

test("the number of matches, the newest first, and each reason in its place", {skip}, async () => {
  await bench.open("activity", {events: many(120, at => (at === 1 ? {data: {reason: "It was too warm."}, task_id: "t1"} : {}))});
  assert.deepEqual(await bench.text(".count-line .tally"), ["120 matching"]);
  assert.deepEqual((await kinds()).slice(0, 3), ["Step 0", "Step 1", "Step 2"]);
  assert.equal((await kinds()).length, 50);
  assert.deepEqual(await bench.text(".event-reason"), ["It was too warm."]);
  await tab.run(() => getSelection().selectAllChildren(document.querySelector(".event-reason")));
  assert.equal(await tab.run(() => getSelection().toString()), "It was too warm.", "a reason can be marked and copied");
  assert.deepEqual((await bench.text(".event-links button")).filter(text => text === "Open ticket").length, 1);
  await bench.press('event:["alpha","e1"]:ticket:t1');
  await bench.press('event:["alpha","e1"]:project');
  assert.deepEqual(await bench.asked(), [["ticket", "alpha", "t1"], ["project", "alpha"]]);
  const short = await bench.text(".event .when");
  await bench.press("times:exact");
  assert.match((await bench.text(".event .when"))[0], /\d:\d\d:\d\d/);
  assert.match(short[0], /^(Just now|\d+ min ago)$/);
  assert.match(await tab.run(() => document.querySelector(".when").title), /\d{4}/, "the full time is there for a pointer");
  assert.deepEqual(tab.problems, []);
});

test("Next and Previous take one press each, begin at the top and do nothing at the ends", {skip}, async () => {
  await bench.open("activity", {events: many(120)});
  await bench.press("page:previous_cursor");
  assert.equal(state.reads.length, 1, "there is no page before the first");
  await tab.run(() => { document.getElementById("main").scrollTop = 1e6; });
  await bench.press("page:next_cursor");
  await until("page two", "Step 50");
  assert.deepEqual([await bench.focused(), await tab.run(() => document.getElementById("main").scrollTop)], ["count", 0]);
  await bench.press("page:next_cursor");
  await until("page three", "Step 100");
  await bench.press("page:next_cursor");
  await bench.press("page:previous_cursor");
  await until("page two", "Step 50");
  assert.equal(state.reads.length, 4);
});

test("a new event leaves an older page as it is, and Show latest needs no wait", {skip}, async () => {
  const events = many(120);
  await bench.open("activity", {events});
  await tab.run(() => {
    window.displayed = [];
    window.page.ports.activityShown = shown => window.displayed.push(shown);
  });
  await bench.press("page:next_cursor");
  await until("page two", "Step 50");
  await tab.run(() => { document.getElementById("main").scrollTop = 700; });
  const seen = () => tab.run(() => [document.getElementById("main").scrollTop, document.querySelector(".event").getBoundingClientRect().top, ...[...document.querySelectorAll(".event")].map(node => node.textContent.replace(/\d+ min ago|Just now|1 h ago/, ""))]);
  await bench.live();
  assert.equal((await bench.text(".newer")).length, 0, "nothing new, no notice");
  const before = await seen();
  events.unshift(event("new", "brand_new", 0));
  assert.equal(await bench.live(), "current");
  assert.deepEqual(await bench.text(".newer"), ["There is newer activity. Show latest"]);
  const after = await seen();
  assert.deepEqual(after.slice(2), before.slice(2));
  assert.ok(Math.abs(after[1] - before[1]) < 1, "the rows stand where they were");
  assert.deepEqual(await bench.text(".count-line .tally"), ["120 matching"], "the old page keeps its own number");
  const reads = state.reads.length;
  const older = {project: "", isExact: false, activity: {latest: false, project: "alpha", id: "e50"}};
  assert.deepEqual(await tab.run(() => window.displayed), [older], "the background read did not replace the visible page");
  await bench.press("latest");
  assert.deepEqual(await tab.run(() => window.displayed), [older, {
    project: "", isExact: false, activity: {latest: true, project: "alpha", id: "new"},
  }]);
  assert.deepEqual([(await kinds())[0], await bench.text(".count-line .tally"), state.reads.length - reads, await bench.focused()], ["Brand new", ["121 matching"], 0, "count"]);
  events.unshift(event("newer", "even_newer", 0));
  await bench.live();
  assert.deepEqual([(await kinds())[0], (await bench.text(".newer")).length], ["Even newer", 0], "the newest page just follows");
});

test("the search waits for a pause, asks once, looks at kind and reason, and keeps the keyboard", {skip}, async () => {
  const events = [event("a", "review_recorded", 1), event("b", "ticket_created", 2, {data: {reason: "A REVIEW is needed"}}), event("c", "message_sent", 3)];
  await bench.open("activity", {events});
  for (const text of ["r", "re", "review r"]) { await type(text); await wait(40); }
  await tab.until("the result", () => document.querySelector(".tally").textContent === "1 matching");
  assert.deepEqual([await kinds(), state.reads.length], [["Review recorded"], 2]);
  assert.equal(await tab.run(() => document.activeElement.value), "review r");
  await type("  review ");
  await tab.until("both", () => document.querySelector(".tally").textContent === "2 matching");
  assert.deepEqual(await kinds(), ["Review recorded", "Ticket created"]);
  await type("nothing like it");
  await bench.key("Enter");
  await tab.until("no match", () => document.querySelector(".empty"));
  assert.match((await bench.text("#list"))[0], /0 matching.*Nothing matches this search/);
  state.held = [];
  await type("message");
  while (state.held.length < 1) await wait(10);
  await type("");
  while (state.held.length < 2) await wait(10);
  state.held.toReversed().forEach(answer => answer());
  await tab.until("all of them", () => document.querySelector(".tally").textContent === "3 matching");
  await wait(60);
  assert.equal((await kinds()).length, 3, "the answer to the older search is not shown");
});

test("a read that fails says so and one press tries it again", {skip}, async () => {
  await bench.open("activity", {events: many(3)});
  state.refuse = () => 503;
  assert.equal(await bench.live(), "TemporaryReadFailure");
  assert.equal((await kinds()).length, 3, "a live change that fails keeps the rows");
  await type("step");
  await tab.until("the failure", () => document.querySelector(".trouble") && !document.querySelector(".event"));
  assert.equal((await kinds()).length, 0, "rows of the search before would stand under the wrong words");
  assert.deepEqual(await tab.run(() => window.failures), ["TemporaryReadFailure"], "the live updates try it too");
  state.refuse = () => null;
  await bench.press("activity:retry");
  await until("the rows", "Step 0");
  state.refuse = () => 403;
  assert.equal(await bench.live(), "current");
  assert.equal((await kinds()).length, 0, "a refused read leaves nothing on the page");
});

test("a cursor that the server gave up starts again with the latest page", {skip}, async () => {
  await bench.open("activity", {events: many(120)});
  state.snapshots.clear();
  await bench.press("page:next_cursor");
  await tab.until("the message", () => window.said.some(text => text.includes("latest activity")));
  await until("the first page", "Step 0");
  assert.equal(await tab.run(() => document.querySelector("[data-key='page:previous_cursor']").getAttribute("aria-disabled")), "true");
});

test("without the grant of one project its events and their share of the number are gone", {skip}, async () => {
  const events = many(120, at => ({project_id: at % 2 ? "alpha" : "beta", data: {reason: at % 2 ? "Harbor secret" : "Lantern"}}));
  await bench.open("activity", {events});
  await bench.press("page:next_cursor");
  await until("page two", "Step 50");
  state.held = [];
  state.events = events.filter(row => row.project_id === "beta");
  await tab.run(() => { window.app.state.projects = window.app.state.projects.filter(({id}) => id !== "alpha"); window.done = window.page.applyGrants(); });
  const page = () => tab.run(() => document.getElementById("list").innerText + JSON.stringify(window.page.data));
  assert.doesNotMatch(await page(), /secret|120/, "at once, before the new read ends");
  while (!state.held.length) await wait(10);
  const {held} = state;
  state.held = null;
  held.forEach(answer => answer());
  await tab.run(() => window.done);
  assert.deepEqual(await bench.text(".count-line .tally"), ["60 matching"]);
  assert.doesNotMatch(await page(), /secret/);
});

/* The findings of the first review, and what belongs to them. */
const shown = async () => [(await kinds())[0], (await bench.text(".count-line [data-key=count]"))[0], (await bench.text(".newer")).length];
const onPageTwo = async events => {
  await bench.open("activity", {events});
  await bench.press("page:next_cursor");
  await until("page two", "Step 50");
};

test("Show latest is the last word: an older page that comes late changes nothing", {skip}, async () => {
  const events = many(150);
  await onPageTwo(events);
  events.unshift(event("new", "brand_new", 0));
  await bench.live();
  state.held = [];
  await bench.press("page:next_cursor");
  await bench.holds(1);
  await bench.press("latest");
  assert.deepEqual(await shown(), ["Brand new", "151 matching", 0]);
  bench.release("", true);
  await wait(120);
  assert.deepEqual(await shown(), ["Brand new", "151 matching", 0]);
});

for (const [name, isPageFirst] of [["the page first", true], ["the check first", false]]) {
  test(`a live change never ends a page that the reader asked for: ${name}`, {skip}, async () => {
    const events = many(120);
    await bench.open("activity", {events});
    state.held = [];
    await bench.press("page:next_cursor");
    await bench.holds(1);
    events.unshift(event("new", "brand_new", 0));
    await tab.run(() => { window.done = window.live(); });
    await bench.holds(2);
    if (!isPageFirst) state.held.reverse();
    const [first, second] = state.held.splice(0);
    first();
    await wait(60);
    second();
    state.held = null;
    assert.equal(await tab.run(() => window.done), "current");
    await until("page two", "Step 50");
    assert.deepEqual(await shown(), ["Step 50", "120 matching", 1], "with its own number, and the notice");
    await bench.press("latest");
    assert.deepEqual(await shown(), ["Brand new", "121 matching", 0]);
  });
}

test("a page that fails leaves the one that is shown, and Retry asks for the same page again", {skip}, async () => {
  await bench.open("activity", {events: many(120)});
  state.refuse = path => (path.includes("cursor=") ? 503 : null);
  await bench.press("page:next_cursor");
  await tab.until("the failure", () => document.querySelector(".trouble"));
  assert.deepEqual(await shown(), ["Step 0", "120 matching", 0]);
  assert.match((await bench.text(".trouble"))[0], /Try again in a moment\. Retry$/, "nobody but the reader asks for this page again");
  state.refuse = () => null;
  await bench.press("activity:retry");
  await until("page two", "Step 50");
  assert.equal((await bench.text(".trouble")).length, 0);
});

test("after a page that failed the newest page still follows each live change", {skip}, async () => {
  const events = many(120);
  await bench.open("activity", {events});
  state.refuse = path => (path.includes("cursor=") ? 503 : null);
  await bench.press("page:next_cursor");
  await tab.until("the failure", () => document.querySelector(".trouble"));
  events.unshift(event("new", "brand_new", 0));
  assert.equal(await bench.live(), "current");
  assert.deepEqual(await shown(), ["Brand new", "121 matching", 0]);
});

test("a live change that fails keeps the rows and offers Retry in its place, until a read succeeds", {skip}, async () => {
  await onPageTwo(many(120));
  state.refuse = () => 503;
  assert.equal(await bench.live(), "TemporaryReadFailure");
  assert.match((await bench.text(".trouble"))[0], /Showing earlier data.*Retry$/);
  assert.deepEqual(await shown(), ["Step 50", "120 matching", 0]);
  state.refuse = () => null;
  assert.equal(await bench.live(), "current");
  assert.equal((await bench.text(".trouble")).length, 0, "a read that succeeds takes the warning away");
});

test("the cursor of the search before is never sent with other words, and the end of the session empties the page", {skip}, async () => {
  await bench.open("activity", {events: many(120)});
  state.held = [];
  await type("step");
  await bench.holds(1);
  await tab.run(() => { for (const node of document.querySelectorAll(".page-steps button")) node.click(); });
  await wait(60);
  assert.deepEqual(state.held.map(({url}) => url.includes("cursor=")), [false]);
  bench.release("", true);
  await until("the result", "Step 0");
  state.refuse = () => 401;
  assert.equal(await bench.live(), "AccessRequired");
  assert.deepEqual(await tab.run(() => [document.getElementById("list").childElementCount, document.getElementById("toolbar").childElementCount, window.page.data, window.page.typed]), [0, 0, null, ""]);
});

test("a refusal takes every cursor, also the one that Retry would ask for", {skip}, async () => {
  await onPageTwo(many(150));
  state.refuse = path => (path.includes("cursor=") ? 403 : null);
  await bench.press("page:next_cursor");
  await tab.until("the refusal", () => document.querySelector(".trouble") && !document.querySelector(".event"));
  state.refuse = () => null;
  const from = state.reads.length;
  await bench.press("activity:retry");
  await until("the newest page", "Step 0");
  assert.deepEqual(state.reads.slice(from).filter(path => path.includes("cursor=")), []);
});

/* The findings of the second review. */
const latestFails = path => (path.includes("cursor=") ? null : 503);
const newEventUnseen = async () => {
  const events = many(120);
  await onPageTwo(events);
  events.unshift(event("new", "brand_new", 0));
  state.refuse = latestFails;
  assert.equal(await bench.live(), "TemporaryReadFailure");
  assert.match((await bench.text(".trouble"))[0], /Retry$/);
  return state.reads.length;
};
const cursorsSince = from => state.reads.slice(from).map(path => new URL(path, "http://x").searchParams.get("cursor"));

test("on an older page Retry looks for what is new again, and leaves that page alone", {skip}, async () => {
  const from = await newEventUnseen();
  await bench.press("activity:retry");
  while (state.reads.length === from) await wait(5);
  await wait(60);
  assert.deepEqual([await shown(), (await bench.text(".trouble")).length], [["Step 50", "120 matching", 0], 1], "the warning stays while it fails");
  state.refuse = () => null;
  await bench.press("activity:retry");
  await tab.until("the notice", () => document.querySelector(".newer"));
  assert.deepEqual([await shown(), (await bench.text(".trouble")).length], [["Step 50", "120 matching", 1], 0]);
  assert.deepEqual(cursorsSince(from), [null, null], "the page on the screen was never asked for");
  await bench.press("latest");
  assert.deepEqual(await shown(), ["Brand new", "121 matching", 0]);
});

test("one failure never answers for the other: a page that comes leaves the warning about what is new, and Retry knows both", {skip}, async () => {
  await newEventUnseen();
  await bench.press("page:next_cursor");
  await until("page three", "Step 100");
  assert.equal((await bench.text(".trouble")).length, 1, "nobody knows yet what is new");
  state.refuse = () => 503;
  await bench.press("page:previous_cursor");
  await tab.until("both failures", () => window.failures.length > 0);
  state.refuse = latestFails;
  const from = state.reads.length;
  await bench.press("activity:retry");
  await until("page two", "Step 50");
  assert.equal((await bench.text(".trouble")).length, 1);
  state.refuse = () => null;
  await bench.press("activity:retry");
  await tab.until("the notice", () => document.querySelector(".newer") && !document.querySelector(".trouble"));
  const [page, ...rest] = cursorsSince(from);
  assert.ok(page.endsWith("-50"), "first the page that the reader asked for");
  assert.deepEqual(rest, [null], "then the look at what is new");
  state.refuse = path => (path.includes("cursor=") ? 503 : null);
  await bench.press("page:next_cursor");
  await tab.until("the failure", () => document.querySelector(".trouble"));
  assert.equal(await bench.live(), "current");
  assert.equal((await bench.text(".trouble")).length, 1, "the look at what is new does not bring the page");
  state.refuse = () => null;
  await bench.press("activity:retry");
  await until("page three", "Step 100");
});
