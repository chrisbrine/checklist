/* Leaving the Needs You page in a real browser while something is still on its way: a read, a picture, a command, a clock or an answer of the app. Whatever ends later changes
 * nothing in the window of the next page, takes no focus and reads nothing. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {ScriptedApp, ready} from "./needs-you-app.test.js";
import {field, minutesAgo, request, skip, useBench} from "./needs-you-bench.test.js";
import {states} from "./needs-you-states.test.js";

const rowOf = name => `request:["alpha","req-${name}"]`;
const many = count => ({requests: Array.from({length: count}, (_, at) => request(`m${at}`, `Request number ${at + 1}`, [field("t", "What?", "text")], {summary: {created_at: minutesAgo(at + 1)}}))});
const nextWords = ["Next tools", "Next list", "Next heading", "Next words"];

let bench, state, tab;
useBench(given => { ({bench, state, tab} = given); });

/** The next page takes the window, puts its words there, and writes down every later change. Its heading has the focus, as after each change of the page, and two of its parts
 * have the names of parts of this page. */
const leave = () => tab.run(words => {
  window.page.clear();
  ["toolbar", "list", "detail-heading", "detail-body"].forEach((id, at) => { document.getElementById(id).textContent = words[at]; });
  document.getElementById("detail-body").innerHTML = '<p data-item="question:window">Next </p><p data-item="bar">words</p>';
  document.getElementById("main-heading").focus();
  Object.assign(window, {touched: [], said: Object.assign(window.said, {length: 0})});
  new MutationObserver(changes => { for (const {type, target, attributeName} of changes) window.touched.push(`${type} ${attributeName ?? ""} ${target.id || target.parentElement?.id}`); }).observe(document.getElementById("shell"), {subtree: true, childList: true, attributes: true, characterData: true});
}, nextWords);

/** Holds everything that the server is asked for from now on, starts something, and waits for so many of its reads. */
async function begin(count, start) {
  state.held = [];
  await start();
  await bench.holds(count);
}

async function openReview() {
  await bench.open(states.review.given());
  await bench.press(rowOf("review"));
  await tab.until("the picture", () => document.querySelector(".ask-picture.clear"));
}

async function openAnswered() {
  await bench.open(states.answered.given());
  await states.answered.steps(bench);
}

async function openInApp() {
  const desk = new ScriptedApp(bench), replies = [], reply = desk.reply.bind(desk);
  await desk.open(states.form.given());
  /** From now on no answer of the app leaves. */
  const hold = () => { desk.reply = (...given) => { replies.push(() => reply(...given)); return Promise.resolve(); }; };
  return {desk, hold, answer: () => Promise.all(replies.splice(0).map(send => send()))};
}

const pending = {
  "the first read of the page": async () => {
    await bench.open(states.choice.given());
    await begin(2, () => tab.run(() => { void window.page.enter().catch(() => {}); }));
  },
  "the first read of one request": async () => {
    await bench.open(states.choice.given());
    await begin(3, () => tab.run(() => { void window.page.enter({project: "alpha", id: "req-day"}).catch(() => {}); }));
  },
  "a live change": async () => {
    await bench.open(states.choice.given());
    await bench.press(rowOf("day"));
    await begin(3, () => tab.run(() => { void window.live(); }));
  },
  "a change of the projects": async () => {
    await bench.open(states.choice.given());
    await bench.press(rowOf("day"));
    await begin(2, () => tab.run(() => { window.app.state.projects = window.app.state.projects.slice(1); void window.page.applyGrants().catch(() => {}); }));
  },
  "a request that was just pressed": async () => {
    await bench.open(states.choice.given());
    await begin(1, () => bench.press(rowOf("day")));
  },
  "the next rows": async () => {
    await bench.open(many(120));
    await begin(1, () => tab.run(() => { void window.page.more(); }));
  },
  "all receivers": async () => {
    await openAnswered();
    await begin(1, () => bench.press("receivers:ans-3:all"));
  },
  "all answers": async () => {
    const given = states.answered.given();
    given.requests[0].answer_total = "62";
    await bench.open(given);
    await states.answered.steps(bench);
    await begin(1, () => bench.press("answers:all"));
  },
  "the submitted files": async () => {
    await openReview();
    await begin(1, () => bench.press("file:submitted"));
  },
  "the file of before, for a comparison": async () => {
    await openReview();
    await begin(1, () => bench.press("file:compare"));
  },
  "a picture": async () => {
    await bench.open(states.review.given());
    await begin(1, () => bench.press(rowOf("review")));
    bench.release("/requests/");
    await tab.until("the empty picture", () => document.querySelector(".ask-picture"));
    await bench.holds(1);
  },
  "the state of a row that the app leads to": async () => {
    await bench.open(many(120));
    await begin(1, () => tab.run(() => { void window.page.steps.select({project_id: "alpha", request_id: "req-m110", opens: false}); }));
  },
  "the list of a row that the app leads to": async () => {
    await bench.open(many(120));
    await begin(1, () => tab.run(() => { void window.page.steps.select({project_id: "alpha", request_id: "req-m110", opens: false}); }));
    bench.release("/requests/");
    await bench.holds(2);
  },
  "a search that is still being typed": async () => {
    await bench.open(states.choice.given());
    await bench.write("search", "lantern");
  },
};

/** Nothing of the window changed, the focus stands where the next page put it, and nothing was read. */
async function assertUntouched(before) {
  const after = await tab.run(() => ({touched: window.touched, focus: document.activeElement.id, words: ["toolbar", "list", "detail-heading", "detail-body"].map(id => document.getElementById(id).textContent), dialog: document.querySelector("dialog")}));
  assert.deepEqual({...after, reads: state.reads.slice(before)}, {touched: [], focus: "main-heading", words: nextWords, dialog: null, reads: []});
  assert.deepEqual(tab.problems, [], "nothing breaks either");
}

const rest = time => tab.run(wanted => new Promise(done => setTimeout(done, wanted)), time);

for (const [name, start] of Object.entries(pending)) {
  test(`leaving while ${name} is on the way touches nothing of the next page`, {skip}, async () => {
    await start();
    const before = state.reads.length;
    await leave();
    await rest(30);
    if (state.held) bench.release("", true);
    await rest(300);
    await assertUntouched(before);
    assert.deepEqual(await tab.run(() => window.said), []);
  });
}

for (const [name, answer, words] of [["recorded", () => null, /^Answered · Which release date\?$/], ["refused", () => ({status: 409, code: "REVISION_CONFLICT"}), /changed since you opened it/]]) {
  test(`an answer that is ${name} after the owner left is told, and touches nothing of the next page`, {skip}, async () => {
    await bench.open(states.choice.given());
    await bench.press(rowOf("day"));
    await bench.press("field:day:opt-day-1");
    state.answerCommand = answer;
    await begin(1, () => bench.press("action:answer"));
    const before = state.reads.length;
    await leave();
    bench.release("", true);
    await tab.until("the words", () => window.said.length > 0);
    await tab.run(() => { window.page.draw(); }); // As the receipt does when its eight seconds are over.
    await rest(100);
    await assertUntouched(before);
    assert.match((await tab.run(() => window.said)).join(), words);
  });
}

test("answers of the app that come after the page was left touch nothing of the next one", {skip}, async () => {
  const {desk, hold, answer} = await openInApp();
  hold();
  await bench.press(rowOf("server"));
  await tab.until("the question to the app", () => window.asked.some(([kind]) => kind === "request_selection"));
  let before = state.reads.length;
  await leave();
  await answer();
  await rest(100);
  await assertUntouched(before);
  const again = await openInApp();
  await bench.press(rowOf("server"));
  await ready(tab);
  again.hold();
  await bench.write("field:window:text", "Night");
  await tab.until("the edit", () => window.asked.some(([kind]) => kind === "draft_edit"));
  before = state.reads.length;
  await leave();
  await rest(1_100); // A save that takes long gets a word after a second.
  await again.answer();
  await rest(100);
  await assertUntouched(before);
  assert.equal(desk.kinds("deselect").length + again.desk.kinds("deselect").length, 2, "the strip of the app was told each time");
});

test("the app asks a page that was left in vain, and a page that is entered again works as before", {skip}, async () => {
  const {desk} = await openInApp();
  await bench.press(rowOf("server"));
  await ready(tab);
  let before = state.reads.length;
  await leave();
  await tab.run(async () => {
    const {refresh, move, select, find, show_field: show, draft} = window.__checklistPage;
    await Promise.all([refresh(), move(1), select({project_id: "alpha", request_id: "req-page"}), select({project_id: "alpha", request_id: "req-page", opens: false}), select({segment: "tickets"}), find(), show("window"), draft({presentation: "p1", drafts: [{project_id: "alpha", request_id: "req-page"}]})]);
    await window.page.applyGrants();
    window.page.clear();
  });
  await rest(100);
  await assertUntouched(before);
  before = desk.kinds("request_selection").length;
  await tab.run(() => { window.touched = null; return window.page.enter().then(() => null); });
  assert.deepEqual([await bench.text(".ask-title"), await bench.text(".ask-segments button")], [["Set up the test server", "Approve the new start page", "How many projects may one window show at the same time before the list is split into pages?"], ["Requests 3", "Your tickets 3"]]);
  await tab.run(() => { void window.__checklistPage.select({project_id: "alpha", request_id: "req-server"}); });
  await ready(tab);
  assert.equal(desk.kinds("request_selection").length, before + 1);
});

test("Compare says what happened: the read failed, or the owner went on to another request", {skip}, async () => {
  await openReview();
  state.refuse = path => (path.includes("/files?") ? 503 : null);
  await bench.press("file:compare");
  await tab.until("the words", () => window.said.includes("The earlier version could not be read. Try once more."));
  state.refuse = () => null;
  await begin(1, () => bench.press("file:compare"));
  await tab.run(() => { window.said.length = 0; });
  await bench.press(rowOf("day"));
  bench.release("", true);
  await tab.until("the other request", () => window.page.pane.detail?.summary.id === "req-day");
  await rest(100);
  assert.deepEqual([await tab.run(() => window.said.filter(text => /version/.test(text))), await tab.run(() => document.querySelector("dialog"))], [[], null]);
});

test("double-clicking Compare during a slow files load never announces No earlier version was kept", {skip}, async () => {
  await openReview();
  await tab.run(() => { window.said.length = 0; });
  await begin(1, () => bench.press("file:compare"));
  await bench.press("file:compare");
  await rest(50);
  assert.deepEqual(await tab.run(() => window.said.filter(text => /No earlier version/.test(text))), []);
  bench.release("", true);
  await tab.until("both versions", () => document.querySelectorAll(".ask-stage img").length === 2);
  assert.deepEqual(await tab.run(() => window.said.filter(text => /No earlier version/.test(text))), []);
});
