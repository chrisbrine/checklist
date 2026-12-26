/* The ways through the Needs You page, in a real browser: one order for everything, alerts that a search could hide, what a receipt says beside its request, and texts whose
 * letters somebody tried to turn around. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {ScriptedApp} from "./needs-you-app.test.js";
import {answer, choice, field, file, minutesAgo, request, skip, useBench} from "./needs-you-bench.test.js";
import {hiddenRepeats, repeats} from "./needs-you-layout-browser.test.js";
import {rarer, states} from "./needs-you-states.test.js";

let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

const day = 'request:["alpha","req-day"]', until = (what, work, ...args) => tab.until(what, work, ...args);
const drawn = () => tab.run(() => [...document.querySelectorAll(".ask-row")].map(node => node.dataset.key));
const opened = () => tab.run(() => window.page.pane.key);
const select = (chosen, waits = true) => tab.run((given, isAwaited) => { const way = window.__checklistPage.select(given); return isAwaited ? Promise.resolve(way).then(() => null) : null; }, chosen, waits);
const many = (count, more = () => ({})) => Array.from({length: count}, (_, at) => request(`m${at}`, `Request number ${at + 1}`, [field("t", `What about ${at + 1}?`, "text")], {summary: {created_at: minutesAgo(at + 1), ...more(at)}}));

async function openApp(given) {
  const desk = new ScriptedApp(bench);
  await desk.open(given);
  return desk;
}

/** A question, a review and two more questions, the newest first. */
function mixed() {
  const [review, first, second, third] = states.review.given().requests, requests = [first, review, second, third];
  requests.forEach((one, at) => { one.summary.created_at = minutesAgo(at * 15 + 1); });
  return {requests};
}

test("the list, the keys, the app and an answer all go through the requests in the same order", {skip}, async () => {
  const given = mixed(), order = given.requests.map(({summary}) => `request:${JSON.stringify([summary.project_id, summary.id])}`);
  await openApp(given);
  assert.deepEqual(await drawn(), order);
  await tab.run(() => document.querySelector(".ask-row").focus());
  for (const key of order.slice(1)) {
    await bench.key("ArrowDown");
    assert.equal(await bench.focused(), key);
  }
  await bench.press(order[0]);
  for (const key of order.slice(1)) {
    await tab.run(() => { void window.__checklistPage.move(1); });
    assert.equal(await opened(), key);
  }
  await tab.run(() => { void window.__checklistPage.move(-1); });
  assert.equal(await opened(), order[2]);
  await bench.open(mixed());
  await bench.press(order[0]);
  await bench.press("field:day:opt-day-1");
  await bench.press("action:answer");
  await until("the next request", key => window.page.pane.key === key, order[1]);
});

test("the rows are shown as soon as they are read, also while the open request takes longer", {skip}, async () => {
  await bench.open(states.choice.given());
  await bench.press(day);
  state.requests.unshift(request("new", "Which color for the door?", [field("t", "Which one?", "text")]));
  state.held = [];
  await tab.run(() => { void window.live(); });
  await bench.holds(3);
  bench.release("/v1/workspace");
  await until("the new row", () => document.querySelector(".ask-title").innerText === "Which color for the door?");
  assert.deepEqual([state.held.length, (await drawn()).length, await bench.text(".ask-segments button")], [2, 4, ["Requests 4", "Your tickets 3"]]);
  bench.release("", true);
});

test("a row names its kind only when the list has more than one", {skip}, async () => {
  await bench.open(mixed());
  assert.deepEqual((await bench.text(".ask-meta")).map(text => text.split(" · ")[0]), ["Example", "Review", "Example", "Harbor"]);
  await bench.open({requests: many(2, () => ({purpose: "review"}))});
  assert.deepEqual((await bench.text(".ask-meta")).map(text => text.split(" · ")[0]), ["Example", "Example"]);
});

for (const [name, narrow] of [["a search without a match", () => bench.write("search", "lantern")], ["another state", () => bench.press("status:snoozed")]]) {
  test(`an alert opens its request, and ${name} is set aside`, {skip}, async () => {
    await openApp(states.form.given());
    await narrow();
    await until("an empty list", () => document.querySelector(".ask-empty"));
    await select({project_id: "alpha", request_id: "req-server"}, false);
    await until("the list", () => document.querySelectorAll(".ask-title").length === 3);
    assert.deepEqual([await opened(), await bench.focused(), await tab.run(() => document.querySelector("[data-key='search']").value), await bench.text(".pill[aria-pressed='true']"), await bench.text(".ask-empty")],
      ['request:["alpha","req-server"]', "detail-heading", "", ["Open"], []]);
  });
}

test("an alert that opens a request from another list says nothing about the row that had the focus", {skip}, async () => {
  await openApp(states3(2));
  await bench.press("status:answered");
  await until("the answered ones", () => document.querySelector(".ask-row")?.dataset.key.includes("answered"));
  await tab.run(() => { document.querySelector(".ask-row").focus(); window.said.length = 0; });
  await select({project_id: "alpha", request_id: "req-answered0"});
  await until("the open ones", () => document.querySelector(".ask-row")?.dataset.key.includes("open"));
  assert.deepEqual([await bench.focused(), await opened(), await tab.run(() => window.said)], ["detail-heading", 'request:["alpha","req-answered0"]', []]);
});

test("a search that is still being typed does not come after the alert", {skip}, async () => {
  await openApp(states.form.given());
  await tab.run(() => { window.page.search("lantern"); void window.__checklistPage.select({project_id: "alpha", request_id: "req-server"}); });
  await new Promise(done => setTimeout(done, 600));
  assert.deepEqual([(await drawn()).length, state.reads.filter(path => path.includes("lantern")).length], [3, 0]);
});

test("the app can lead to a row without opening it, wherever that row is", {skip}, async () => {
  await openApp({requests: many(140)});
  const far = 'request:["alpha","req-m130"]', isInView = () => tab.run(() => { const list = document.querySelector(".ask-list").getBoundingClientRect(), row = document.activeElement.getBoundingClientRect(); return row.top >= list.top - 1 && row.bottom <= list.bottom + 1; });
  await select({project_id: "alpha", request_id: "req-m1", opens: false});
  assert.deepEqual([await bench.focused(), await opened()], ['request:["alpha","req-m1"]', null]);
  await bench.write("search", "lantern");
  await until("no match", () => document.querySelector(".ask-empty"));
  await select({project_id: "alpha", request_id: "req-m130", opens: false});
  assert.deepEqual([await bench.focused(), await isInView(), await opened(), await tab.run(() => document.querySelector("#detail").checkVisibility()), await tab.run(() => document.querySelector("[data-key='search']").value)], [far, true, null, false, ""]);
  await select({project_id: "alpha", request_id: "req-gone", opens: false});
  assert.deepEqual([await bench.focused(), await opened()], ["main-heading", null], "nothing else takes the place of a request that is not there");
});

/** The requests of a list: `count` in each state, the open ones first. */
const states3 = count => ({requests: ["open", "snoozed", "answered"].flatMap((status, part) => Array.from({length: count}, (_, at) => request(`${status}${at}`, `The ${status} one ${at}`, [field("t", "What?", "text")], {summary: {status, created_at: minutesAgo(part * count + at + 1)}})))});

for (const [shown, state3, wanted] of [["answered", "answered", "Answered"], ["snoozed", "snoozed", "Snoozed"], ["all", "answered", "All"], ["all", "snoozed", "All"], ["all", "open", "All"], ["open", "answered", "All"], ["open", "snoozed", "All"], ["snoozed", "open", "Open"], ["answered", "snoozed", "All"]]) {
  test(`the app leads to an ${state3} row from the list “${shown}”, and that list or a wider one is shown`, {skip}, async () => {
    const desk = await openApp(states3(3)), key = `request:["alpha","req-${state3}1"]`, pressed = async () => (await bench.text(".pill[aria-pressed='true']")).map(text => text.replace(/ \d+$/, ""));
    if (shown !== "open") await bench.press(`status:${shown}`);
    await until("the list", (wantedStatus, count) => window.page.list.isRead && window.page.filter.status === wantedStatus && document.querySelectorAll(".ask-row").length === count, shown, shown === "all" ? 9 : 3);
    await select({project_id: "alpha", request_id: `req-${state3}1`, opens: false});
    assert.deepEqual([await bench.focused(), await opened(), await pressed()], [key, null, [wanted]]);
    assert.deepEqual([await tab.run(() => document.querySelector("#detail").checkVisibility()), desk.kinds("request_selection").length], [false, 0], "nothing is opened, in the page or in the app");
  });
}

test("the way to an answered row sets a search and a project aside, reads as far as the row, and shows it", {skip}, async () => {
  await openApp(states3(60));
  await bench.press("status:all");
  await bench.write("search", "the open one 1");
  await until("the matches", () => document.querySelectorAll(".ask-row").length === 11);
  await select({project_id: "alpha", request_id: "req-answered55", opens: false});
  const isInView = await tab.run(() => { const list = document.querySelector(".ask-list").getBoundingClientRect(), row = document.activeElement.getBoundingClientRect(); return row.top >= list.top - 1 && row.bottom <= list.bottom + 1; });
  assert.deepEqual([await bench.focused(), isInView, await tab.run(() => [window.page.filter, window.page.typed])], ['request:["alpha","req-answered55"]', true, [{status: "all", project: "", text: ""}, ""]]);
});

test("a row whose state cannot be read for now is looked for among all, and a canceled request stands in no list", {skip}, async () => {
  const given = states3(2);
  given.requests.push(request("off", "The canceled one", [field("t", "What?", "text")], {summary: {status: "canceled"}}));
  await openApp(given);
  state.refuse = path => (path.includes("/requests/") ? 503 : null);
  await select({project_id: "alpha", request_id: "req-answered1", opens: false});
  assert.deepEqual([await bench.focused(), await bench.text(".pill[aria-pressed='true']")], ['request:["alpha","req-answered1"]', ["All"]]);
  state.refuse = () => null;
  await select({project_id: "alpha", request_id: "req-off", opens: false});
  await until("the open ones", () => window.page.filter.status === "open" && document.querySelectorAll(".ask-row").length === 2);
  assert.deepEqual([await bench.focused(), await opened()], ["main-heading", null]);
});

/** The first request changes on the server, with what can still be done with it. */
function change(status) {
  const [one] = state.requests;
  Object.assign(one.summary, {status, revision: "908"});
  one.actions = status === "snoozed" ? one.actions.map(name => (name === "snooze" ? "unsnooze" : name)) : [];
}

/** The app leads to a row that a search shows. The list without the search is on its way, and not here yet. */
async function beginWay() {
  await openApp(states.choice.given());
  await bench.write("search", "release date");
  await until("the match", () => document.querySelectorAll(".ask-row").length === 1);
  state.held = [];
  await select({project_id: "alpha", request_id: "req-day", opens: false}, false);
  await bench.holds(1);
}

for (const [status, wanted, pill] of [["answered", day, "All"], ["snoozed", day, "All"], ["canceled", "main-heading", "Open"]]) {
  test(`the way to a row that becomes ${status} meanwhile looks once more, in the list that has it now`, {skip}, async () => {
    await beginWay();
    change(status);
    const before = state.reads.length;
    bench.release("", true);
    await until("the end of the way", key => (document.activeElement.dataset.key ?? document.activeElement.id) === key && window.page.list.isRead && !window.page.list.isLoading, wanted);
    await tab.run(() => new Promise(done => setTimeout(done, 200)));
    assert.deepEqual([await bench.focused(), await opened(), (await bench.text(".pill[aria-pressed='true']"))[0].replace(/ \d+$/, "")], [wanted, null, pill]);
    assert.equal(state.reads.slice(before).filter(path => path.includes("/requests/")).length, 1, "it asks for the state once more, and not again and again");
  });
}

test("somebody who goes on during the second look keeps the focus", {skip}, async () => {
  await beginWay();
  change("answered");
  bench.release("/v1/workspace");
  await until("the second look", () => window.page.list.isRead && !window.page.list.isLoading);
  await bench.holds(1);
  await tab.run(() => document.querySelector("[data-key='search']").focus());
  bench.release("", true);
  await tab.run(() => new Promise(done => setTimeout(done, 300)));
  assert.deepEqual([await bench.focused(), await tab.run(() => window.page.filter.status)], ["search", "open"]);
});

const falseWords = () => tab.run(() => window.said.filter(text => /no longer|unavailable/.test(text)));
const ticketRow = 'ticket:["alpha","tick-41"]', done = 'request:["alpha","req-done"]';
const stand = key => tab.run(wanted => { [...document.querySelectorAll("[data-key]")].find(node => node.dataset.key === wanted).focus(); window.said.length = 0; }, key);

for (const [name, start, chosen, wanted] of [
  ["the row of the request that is open already", async () => { await states.answered.steps(bench); await bench.key("Escape"); await stand(done); }, {project_id: "alpha", request_id: "req-done"}, "detail-heading"],
  ["one of Your tickets", async () => { await bench.press("segment:tickets"); await stand(ticketRow); }, {project_id: "alpha", request_id: "req-done"}, "detail-heading"],
  ["one of Your tickets, to a row", async () => { await bench.press("segment:tickets"); await stand(ticketRow); }, {project_id: "alpha", request_id: "req-page", opens: false}, 'request:["alpha","req-page"]'],
  ["a request, to the tickets", async () => { await stand('request:["alpha","req-page"]'); }, {segment: "tickets"}, "main-heading"],
  ["the search field, to the tickets", () => stand("search"), {segment: "tickets"}, "main-heading"],
  ["the row of an open request, to the tickets", async () => { await states.answered.steps(bench); await bench.key("Escape"); await stand(done); }, {segment: "tickets"}, "main-heading"],
]) {
  test(`the app leads away from ${name}, the focus goes along, and nobody hears that something is gone`, {skip}, async () => {
    await openApp(states.answered.given());
    await start();
    await select(chosen);
    await until("the end of the way", key => (document.activeElement.dataset.key ?? document.activeElement.id) === key, wanted);
    await tab.run(() => new Promise(finish => setTimeout(finish, 200)));
    assert.deepEqual([await bench.focused(), await falseWords()], [wanted, []]);
    if (wanted === "detail-heading") assert.equal((await bench.text(".ask-answer")).length, 3);
  });
}

test("an alert for the request in which somebody writes leaves the focus in the field, and find leads out of the tickets", {skip}, async () => {
  await openApp(states.form.given());
  await bench.press('request:["alpha","req-server"]');
  await until("the fields", () => { const area = document.querySelector("[data-key='field:window:text']"); return area && !area.readOnly; });
  await bench.write("field:window:text", "Night");
  await bench.press("status:all");
  await until("all of them", () => window.page.filter.status === "all" && window.page.list.isRead);
  await stand("field:window:text");
  await select({project_id: "alpha", request_id: "req-server"});
  assert.deepEqual([await bench.focused(), await falseWords()], ["field:window:text", []]);
  await bench.press("segment:tickets");
  await stand(ticketRow);
  await tab.run(() => { window.__checklistPage.find(); });
  assert.deepEqual([await bench.focused(), await falseWords()], ["search", []]);
});

test("a search that was typed and not begun leaves the field too when the row is in view already", {skip}, async () => {
  await openApp(states3(2));
  await bench.press("status:answered");
  await until("the answered ones", () => document.querySelector(".ask-row")?.dataset.key.includes("answered"));
  await bench.write("search", "lantern");
  await select({project_id: "alpha", request_id: "req-answered0", opens: false});
  const field = () => tab.run(() => [document.querySelector("[data-key='search']").value, window.page.typed, window.page.filter.text]);
  assert.deepEqual([await bench.focused(), await field()], ['request:["alpha","req-answered0"]', ["", "", ""]]);
  await tab.run(() => new Promise(finish => setTimeout(finish, 600)));
  assert.deepEqual([await field(), state.reads.filter(path => path.includes("lantern"))], [["", "", ""], []]);
});

test("a slow way to a row does not take the focus from somebody who went on", {skip}, async () => {
  await openApp({requests: many(140)});
  for (const id of ["req-m130", "req-m5"]) {
    await bench.write("search", "lantern");
    await until("no match", () => document.querySelector(".ask-empty"));
    state.held = [];
    await select({project_id: "alpha", request_id: id, opens: false}, false);
    await bench.holds(1);
    await tab.run(() => document.querySelector("[data-key='search']").focus());
    bench.release("", true);
    await until("the rows", () => document.querySelectorAll(".ask-row").length >= 50);
    await tab.run(() => new Promise(done => setTimeout(done, 200)));
    assert.equal(await bench.focused(), "search", id);
  }
  state.held = [];
  await select({project_id: "alpha", request_id: "req-m130", opens: false}, false);
  await select({project_id: "alpha", request_id: "req-m2", opens: false}, false);
  bench.release("", true);
  await tab.run(() => new Promise(done => setTimeout(done, 300)));
  assert.equal(await bench.focused(), 'request:["alpha","req-m2"]', "the newer way counts");
});

test("somebody who goes on while the list is read keeps the focus too", {skip}, async () => {
  await openApp(states3(3));
  state.held = [];
  await select({project_id: "alpha", request_id: "req-answered1", opens: false}, false);
  await bench.holds(1);
  bench.release("/requests/");
  await bench.holds(1);
  await tab.run(() => document.querySelector("[data-key='search']").focus());
  bench.release("", true);
  await until("all of them", () => document.querySelectorAll(".ask-row").length === 9);
  await tab.run(() => new Promise(done => setTimeout(done, 200)));
  assert.equal(await bench.focused(), "search");
});

test("a page that opens at a request does not take over the filter of the page before", {skip}, async () => {
  const place = JSON.stringify({segment: "tickets", status: "answered", project: "beta", request: null, isOpen: false, anchors: []});
  const desk = new ScriptedApp(bench);
  await desk.open(states.form.given(), {place, start: {project: "alpha", id: "req-server"}});
  assert.deepEqual([await opened(), (await drawn()).length, await bench.text(".pill[aria-pressed='true']")], ['request:["alpha","req-server"]', 3, ["Open"]]);
});

const titleCount = title => tab.run(wanted => [...document.querySelectorAll(".ask-title, #detail-heading, .ask-receipt, #detail-body *")].filter(node => node.checkVisibility() && !node.closest(".visually-hidden") && [...node.childNodes].some(part => part.nodeType === Node.TEXT_NODE && part.textContent.includes(wanted))).length, title);

test("a receipt beside its request does not say the title again, and names it as soon as another one is open", {skip}, async () => {
  await bench.open(states.choice.given());
  await rarer.recorded.steps(bench);
  assert.deepEqual([await titleCount("Which release date?"), await bench.text(".ask-receipt"), await tab.run(repeats), await tab.run(hiddenRepeats)], [2, ["Answer recorded"], [], []]);
  await bench.press('request:["alpha","req-page"]');
  assert.deepEqual([await bench.text(".ask-receipt"), await titleCount("Which release date?")], [["Answered · Which release date?"], 2]);
  await bench.open(states.form.given());
  await rarer.asked.steps(bench);
  assert.deepEqual([await titleCount("Set up the test server"), await bench.text(".ask-receipt")], [2, ["Question sent"]]);
  await bench.press("status:all");
  await bench.press("action:snooze");
  await until("the state", () => document.querySelector(".ask-state"));
  assert.deepEqual([await bench.text(".ask-receipt"), await bench.text(".ask-state"), await titleCount("Set up the test server")], [["Snooze recorded"], ["Snoozed"], 2]);
});

test("the size of the file stands with the file, and not again in the list of what was submitted", {skip}, async () => {
  await bench.open(states.review.given());
  await rarer.submitted.steps(bench);
  assert.deepEqual([(await bench.text("#detail-body"))[0].split("24 KB").length - 1, (await bench.text(".ask-files li")).map(text => text.replace(/ Look| Download/, ""))], [1, ["The file above", "notes.pdf 1.2 MB", "menu.png 8 KB"]]);
});

const turned = "North \u202eABC\u202c South", hebrew = "\u05de\u05d4 \u05d4\u05ea\u05d0\u05e8\u05d9\u05da \u05e9\u05dc \u05d4\u05e9\u05d7\u05e8\u05d5\u05e8?";

test("marks that turn letters around are left out of every text, and a command is copied as it stands there", {skip}, async () => {
  const command = {text: `make\u200b ${turned}\n\tcheck`, expected: turned, reason: turned, has_folder: false};
  await bench.open({requests: [request("abc", turned, [choice("side", `${turned}?`, [turned, "South"], {command: {...command, text: "rm \u2066x\u2069"}})], {command, description: turned, task_title: turned, lists: {submitted: [{...file("page.png"), name: turned}]}, file_totals: {submitted: "1", earlier_request: "0", earlier_review: "0"}, summary: {requester: turned},
    answers: [answer("ans-1", [{field_id: "side", choice_ids: ["opt-side-0"]}], {explanation: turned})], answer_total: "1", every: [{}]})]});
  await bench.press("answers");
  await bench.press("file:submitted");
  await until("the file", () => document.querySelector(".ask-files li"));
  await tab.run(() => { Object.defineProperty(navigator, "clipboard", {value: {writeText: async text => { window.copied = text; }}}); });
  await bench.press("check:copy");
  const shown = "make North ABC South\n\tcheck";
  assert.deepEqual(await tab.run(() => [window.copied, document.querySelector("code").textContent, document.querySelector("code").innerText]), [shown, shown, shown]);
  await bench.press("check:side:copy");
  assert.equal(await tab.run(() => window.copied), "rm x");
  assert.equal((await bench.text(".ask-check > p")).filter(text => text === "This command had characters that nobody can see. They were left out.").length, 2);
  assert.doesNotMatch(await tab.run(() => document.documentElement.outerHTML), /\p{Bidi_Control}/u);
  const places = await tab.run(() => { const [node] = document.querySelector("code").childNodes; return [..."ABC"].map(letter => { const at = node.textContent.indexOf(letter), range = document.createRange(); range.setStart(node, at); range.setEnd(node, at + 1); return range.getBoundingClientRect().left; }); });
  assert.deepEqual(places, places.toSorted((one, other) => one - other), "what is read from left to right is what was written");
  await bench.press("field:side:opt-side-0");
  await bench.press("action:answer");
  await until("the command", () => window.page.receipt.text);
  assert.deepEqual(state.commands[0].args.answers, [{question_id: "side", option_ids: ["opt-side-0"]}]);
});

test("an ordinary text from right to left stays letter by letter, and an ordinary command has no remark", {skip}, async () => {
  await bench.open({requests: [request("abc", hebrew, [field("t", hebrew, "text")], {description: hebrew, command: {text: `echo ${hebrew}`, expected: null, reason: null, has_folder: false}})]});
  assert.deepEqual(await tab.run(() => [".ask-title", "#detail-heading", ".ask-text-body p", "code"].map(part => document.querySelector(part).textContent)), [hebrew, hebrew, hebrew, `echo ${hebrew}`]);
  assert.deepEqual(await bench.text(".ask-check > p"), []);
});

test("a list of files that comes late changes nothing, and the next presentation begins anew", {skip}, async () => {
  const desk = await openApp({requests: [request("file", "Attach a file", [field("doc", "Proof", "file")])]}), list = (seen, name) => { desk.files = {doc: {seen, items: [{name, size: "75", state: "added"}]}}; return desk.tell(); };
  await until("the form", () => document.querySelector("[data-key='field:doc:choose']:enabled"));
  await list(8, "current.txt");
  await list(7, "older.txt");
  await bench.press("field:doc:remove_file:0");
  assert.deepEqual([await bench.text(".ask-files .ask-file-name"), desk.kinds("remove_file").at(-1).files_seen], [["current.txt"], "8"]);
  await list(8, "checked.txt");
  assert.deepEqual(await bench.text(".ask-files .ask-file-name"), ["checked.txt"], "the state of a file can change within a version");
  desk.files = {};
  state.requests[0].summary.revision = "908";
  await bench.live();
  await until("the next presentation", () => window.page.pane.draft.presentation === "p2");
  assert.deepEqual([await bench.text(".ask-files"), await tab.run(() => document.querySelector("[data-key^='field:doc:remove_file']"))], [[], null], "a file of the presentation before is not offered any more");
  await list(1, "fresh.txt");
  await until("the fresh list", () => /fresh\.txt/.test(document.querySelector(".ask-files")?.innerText));
  await bench.press("field:doc:remove_file:0");
  const {presentation, files_seen: seen} = desk.kinds("remove_file").at(-1);
  assert.deepEqual([presentation, seen], ["p2", "1"]);
});
