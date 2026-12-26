/* Answering from a browser, in a real one: the presses that it takes, what is sent, what a lost reply leaves, and what happens when the request changes meanwhile. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {choice, digest, field, file, request, skip, useBench} from "./needs-you-bench.test.js";
import {states} from "./needs-you-states.test.js";

let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

const day = 'request:["alpha","req-day"]', page = 'request:["alpha","req-page"]', server = 'request:["alpha","req-server"]';
const heading = () => tab.run(() => document.querySelector("#detail-heading").textContent);
const only = async (what, work, ...args) => tab.until(what, work, ...args);
const sent = () => state.commands.at(-1);

test("one choice takes two presses, and the page goes on to the next request", {skip}, async () => {
  await bench.open(states.choice.given());
  await bench.press(day);
  await bench.press("field:day:opt-day-1");
  await bench.press("action:answer");
  await only("the next request", () => document.querySelector("#detail-heading").textContent === "Approve the new start page");
  assert.deepEqual([sent().method, sent().args], ["human_request_answer", {request_id: "req-day", expected_revision: 907, form_revision: 731, form_identity: digest(JSON.stringify(state.requests[0].fields)), response: "answered", answers: [{question_id: "day", option_ids: ["opt-day-1"]}]}]);
  assert.deepEqual([await bench.text(".ask-receipt"), await bench.focused()], [["Answered · Which release date?"], "detail-heading"]);
  assert.match((await tab.run(() => window.said)).join("\n"), /Answered · Which release date\?\. Next: Approve the new start page/);
  await only("the new count", () => document.querySelector(".ask-segments button").innerText.replace(/\s+/g, " ").trim() === "Requests 2");
  assert.deepEqual([await bench.text(".ask-segments button"), state.commands.length], [["Requests 2", "Your tickets 3"], 1]);
});

test("after the last answer the page says that nothing waits", {skip}, async () => {
  await bench.open({requests: [request("page", "Approve the new start page", [field("ok", "Is this the page?", "approval")])]});
  assert.equal(await heading(), "Approve the new start page", "the only request is open at once");
  await bench.press("field:ok:not_checked");
  await bench.press("action:answer");
  assert.deepEqual([state.commands.length, await bench.focused()], [0, "note"], "something that was not checked needs a reason");
  await tab.send("Input.insertText", {text: "The page is down."});
  await bench.key("Enter", 2);
  await only("nothing more", () => document.querySelector(".ask-empty")?.innerText === "Nothing needs you.");
  assert.deepEqual([sent().args.answers, sent().args.explanation], [[{question_id: "ok", result: "not_checked"}], "The page is down."]);
});

test("each field keeps its own words when a part of the form comes, goes or changes", {skip}, async () => {
  const fields = [choice("a", "Region", ["Europe", "Asia"], {allow_custom: true}), field("b", "Backup window", "text"), choice("c", "Who may log in?", ["Ana", "Ben"], {multiple: true}), field("d", "Anything else?", "text", {required: false})];
  await bench.open({requests: [request("mix", "Set up the test server", fields)]});
  await bench.write("field:b:text", "Sunday night");
  await bench.write("field:d:text", "It needs two disks");
  await bench.press("action:note");
  await tab.send("Input.insertText", {text: "Soon, please"});
  const values = () => tab.run(() => [...document.querySelectorAll("#detail textarea")].map(node => `${node.dataset.key}=${node.value}`)), rest = ["field:b:text=Sunday night", "field:d:text=It needs two disks", "note=Soon, please"];
  for (const key of ["field:a:opt-a-0", "field:c:opt-c-1", "field:a:opt-a-1"]) {
    await bench.press(key);
    assert.deepEqual(await values(), rest, key);
  }
  await bench.press("field:a:other");
  assert.deepEqual(await values(), ["field:a:text=", ...rest]);
  await tab.send("Input.insertText", {text: "On the moon"});
  assert.deepEqual(await values(), ["field:a:text=On the moon", ...rest]);
  await bench.press("field:a:opt-a-0");
  assert.deepEqual(await values(), ["field:a:text=", ...rest]);
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll(".ask-option input")].map(node => node.getAttribute("value")).filter(Boolean)), [], "no choice got a text of the owner either");
  await bench.live();
  await bench.press("action:answer");
  await only("the receipt", () => /Answered/.test(document.querySelector(".ask-receipt")?.innerText));
  assert.deepEqual([sent().args.answers, sent().args.explanation], [[{question_id: "a", option_ids: ["opt-a-0"]}, {question_id: "b", text: "Sunday night"}, {question_id: "c", option_ids: ["opt-c-1"]}, {question_id: "d", text: "It needs two disks"}], "Soon, please"]);
});

test("a text that is too long is not sent, and the page says why", {skip}, async () => {
  await bench.open({requests: [request("free", "Tell me more", [field("t", "What happened?", "text")])]});
  await bench.write("field:t:text", "é".repeat(8001));
  await bench.press("action:answer");
  assert.deepEqual([state.commands.length, await bench.text(".ask-missing")], [0, ["One text is too long. At most 16,000 characters fit into an answer."]]);
});

test("a part can be sent, and the page says what is still missing and goes there", {skip}, async () => {
  await bench.open(states.form.given());
  await states.form.steps(bench);
  assert.deepEqual(await bench.text(".ask-missing"), ["Still to answer: “Backup window”"]);
  await bench.press("action:answer");
  assert.deepEqual([state.commands.length, await bench.focused()], [0, "field:window:text"]);
  await bench.press("action:partial");
  await only("the receipt", () => /Part sent/.test(document.querySelector(".ask-receipt")?.innerText));
  assert.deepEqual([sent().args.partial, sent().args.answers.length, await heading()], [true, 3, "Set up the test server"], "the request stays");
  assert.deepEqual(await bench.text(".ask-receipt"), ["Part sent. Still to answer: “Backup window”"]);
});

test("a question back shows what goes along, and the same text serves each way of answering", {skip}, async () => {
  await bench.open(states.form.given());
  await states.form.steps(bench);
  await bench.press("action:question");
  await tab.send("Input.insertText", {text: "Which is cheaper?"});
  assert.match((await bench.text(".ask-mode")).join(), /Your question to Painter.*Also sent: Region “Europe” · Size “Small” · Who may log in\? “Ana”, “The build agent”/);
  assert.deepEqual(await bench.text(".ask-form"), [], "it stands in the place of the form");
  await bench.press("action:back");
  await bench.press("action:more");
  await bench.press("more:cannot_do");
  assert.equal(await tab.run(() => document.querySelector("[data-key='note']").value), "Which is cheaper?");
  await bench.press("action:cannot_do");
  await only("the receipt", () => /Sent: cannot do/.test(document.querySelector(".ask-receipt")?.innerText));
  assert.deepEqual([sent().args.response, sent().args.explanation, sent().args.answers.length], ["cannot_do", "Which is cheaper?", 3]);
});

test("snooze takes one press, a cancellation three, and an own answer takes the place of the options", {skip}, async () => {
  const own = request("own", "Where to?", [choice("way", "Where to?", ["North", "South"], {allow_custom: true})]);
  await bench.open({requests: [own, ...states.choice.given().requests]});
  await bench.press('request:["alpha","req-own"]');
  await bench.press("field:way:opt-way-0");
  await bench.press("field:way:other");
  await tab.send("Input.insertText", {text: "Up"});
  assert.equal(await tab.run(() => document.querySelectorAll(".ask-option :checked").length), 0);
  await bench.press("action:answer");
  await only("the next request", () => document.querySelector("#detail-heading").textContent === "Which release date?");
  assert.deepEqual(sent().args.answers, [{question_id: "way", option_ids: [], custom_text: "Up"}]);
  await bench.press("action:snooze");
  await only("the request after it", () => document.querySelector("#detail-heading").textContent === "Approve the new start page");
  assert.deepEqual([sent().method, sent().args.snoozed], ["human_request_snooze", true]);
  await bench.press("action:more");
  await bench.press("more:cancel");
  await tab.send("Input.insertText", {text: "No longer needed"});
  await bench.press("action:cancel");
  await only("the last request", () => /^How many/.test(document.querySelector("#detail-heading").textContent));
  assert.deepEqual([sent().method, sent().args.reason, await tab.run(() => document.querySelector("[data-key='note']"))], ["human_request_cancel", "No longer needed", null]);
  assert.deepEqual([...new Set(state.commands.map(({method}) => method))], ["human_request_answer", "human_request_snooze", "human_request_cancel"]);
});

for (const [name, lose] of [["was recorded", () => "lost"], ["never arrived", null]]) {
  test(`an answer whose reply was lost keeps its exact Retry and Discard, when it ${name}`, {skip}, async () => {
    await bench.open(states.choice.given());
    await bench.press(day);
    await bench.press("field:day:opt-day-0");
    if (lose) state.answerCommand = lose;
    else state.refuse = path => (path.startsWith("/v1/commands/") ? "drop" : null);
    await bench.press("action:answer");
    await only("Retry", () => document.querySelector("[data-key$=':answer:retry']"));
    assert.deepEqual([await bench.text(".ask-form"), (await bench.text(".unresolved p")).slice(0, 1)], [[], ["Previous answer was not confirmed. Retry the exact request to check its receipt, or discard to start a new action."]]);
    await bench.live();
    assert.equal(await tab.run(() => document.querySelectorAll("[data-key$=':answer:retry']").length), 1, "a live change keeps it");
    Object.assign(state, {answerCommand: () => null, refuse: () => null});
    const before = state.commands[0];
    await bench.press("request:alpha:req-day:answer:retry");
    await only("the receipt", () => /Answered/.test(document.querySelector(".ask-receipt")?.innerText));
    assert.deepEqual([sent().args.answers, sent().isRepeat, sent().id === (before ?? sent()).id], [[{question_id: "day", option_ids: ["opt-day-0"]}], Boolean(lose), true]);
  });
}

test("Discard gives the form back with everything in it", {skip}, async () => {
  await bench.open(states.choice.given());
  await bench.press(day);
  await bench.press("field:day:opt-day-0");
  state.refuse = path => (path.startsWith("/v1/commands/") ? "drop" : null);
  await bench.press("action:answer");
  await bench.press("request:alpha:req-day:answer:discard");
  assert.equal(await tab.run(() => document.querySelector(".ask-option :checked").dataset.key), "field:day:opt-day-0");
});

test("a new form of the agent waits until the owner wants it, keeps the texts and says what was chosen", {skip}, async () => {
  await bench.open(states.form.given());
  await states.form.steps(bench);
  await bench.write("field:window:text", "Sunday night");
  const one = state.requests[0];
  one.fields = [choice("region", "Region", ["Europe", "Africa"]), one.fields[3]];
  Object.assign(one, {form_identity: digest("new")});
  Object.assign(one.summary, {form_revision: "732", revision: "908"});
  await bench.live();
  assert.deepEqual([await bench.text(".ask-changed p"), (await bench.text(".ask-question")).length], [["The agent changed this request. Nothing was sent."], 5], "nothing moves under the pointer");
  assert.equal(await tab.run(() => document.querySelector("[data-key='action:answer']")), null);
  await bench.press("request:newer");
  assert.deepEqual([await bench.text(".ask-question"), await tab.run(() => document.querySelector("[data-key='field:window:text']").value)], [["Region Europe Africa Before: Europe", "Backup window"], "Sunday night"]);
  await bench.press("field:region:opt-region-1");
  await bench.press("action:answer");
  await only("the next request", () => document.querySelector("#detail-heading").textContent === "Approve the new start page");
  assert.deepEqual([sent().args.form_revision, sent().args.form_identity], [732, digest("new")]);
});

test("a refusal keeps every word and says what is wrong, and a busy form sends once", {skip}, async () => {
  await bench.open(states.choice.given());
  await bench.press(day);
  await bench.press("field:day:opt-day-1");
  await bench.press("action:note");
  await tab.send("Input.insertText", {text: "Keep Thursday free"});
  state.answerCommand = () => ({status: 409, code: "REVISION_CONFLICT"});
  await bench.press("action:answer");
  await only("the reason", () => document.querySelector(".form-status.warning"));
  assert.deepEqual(await tab.run(() => [document.querySelector("[data-key='note']").value, document.querySelectorAll(".ask-option :checked").length]), ["Keep Thursday free", 1]);
  assert.match((await bench.text(".form-status.warning"))[0], /changed since you opened it/);
  Object.assign(state, {answerCommand: () => null, held: []});
  await tab.run(() => { const send = document.querySelector("[data-key='action:answer']"); send.click(); send.click(); });
  await only("Sending", () => document.querySelector("[data-key='action:answer']").innerText === "Sending…");
  assert.equal(await tab.run(() => document.querySelector("[data-key='note']").readOnly), true);
  await bench.holds(1, "/v1/commands/");
  const waiting = state.held.filter(({url}) => url.startsWith("/v1/commands/")).length;
  state.held.forEach(answerNow => answerNow());
  state.held = null;
  await only("the receipt", () => /Answered/.test(document.querySelector(".ask-receipt")?.innerText));
  assert.deepEqual([waiting, state.commands.length], [1, 1]);
});

test("a protected request, one with a file, and a reader without rights have no button that would be refused", {skip}, async () => {
  const keys = () => tab.run(() => [...document.querySelectorAll("#detail-body [data-key^='action:']")].map(node => node.dataset.key));
  await bench.open({...states.review.given()});
  await bench.press('request:["alpha","req-review"]');
  assert.deepEqual([await keys(), await bench.text(".ask-reason")], [[], ["Answer this in the Checklist desktop app."]]);
  await bench.open({requests: [request("lost", "Look once more", [field("ok", "Is it fine?", "approval")], {protected: true, files: [file("a.png", {kept: false, version: null, sha256: null})]})]});
  assert.deepEqual([await keys(), await bench.text(".ask-reason")], [[], ["The file of this request changed. Answer it in the Checklist desktop app."]]);
  await bench.open({requests: [request("moved", "Is the review still needed?", [field("ok", "Is it fine?", "approval")], {protected: true, file_totals: {submitted: "2", earlier_request: "0", earlier_review: "0"}})]});
  assert.deepEqual(await bench.text(".ask-reason"), ["Answer this in the Checklist desktop app."], "a request for a review has no file of its own that could have changed");
  await bench.open({requests: [request("key", "Send the key", [field("key", "The public key", "file")])]});
  assert.deepEqual([await keys(), await bench.text(".ask-reason")], [["action:snooze", "action:more"], ["Answer this in the Checklist desktop app."]]);
  await bench.open(states.choice.given(), {grants: []});
  await bench.press(page);
  assert.deepEqual([await keys(), await bench.text(".ask-reason")], [[], ["This browser can read this request and not change it."]]);
  await bench.open({requests: [request("note", "Two containers have one name", [], {summary: {task_id: null, task_key: null, purpose: "notice"}})]});
  assert.deepEqual([await keys(), await bench.text(".ask-reason")], [["action:snooze", "action:more"], []]);
});

test("a request that is gone or canceled keeps what was written and what is uncertain", {skip}, async () => {
  await bench.open(states.form.given());
  await bench.press(server);
  await bench.write("field:window:text", "Sunday night");
  Object.assign(state.requests[0].summary, {status: "canceled", revision: "908"});
  state.requests[0].actions = [];
  await bench.live();
  assert.deepEqual([await bench.text(".ask-state p"), await bench.text(".ask-left"), await bench.text(".ask-bar")], [["Canceled. Nothing can be sent."], ["Not sent Sunday night"], []]);
  state.requests.shift();
  await bench.live();
  assert.match((await bench.text("#detail-body"))[0], /^This request is no longer available\. Not sent Sunday night Next request$/);
  await bench.press("request:next");
  assert.equal(await heading(), "Approve the new start page");
});
