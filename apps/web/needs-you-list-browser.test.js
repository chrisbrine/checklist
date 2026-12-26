/* The list of the Needs You page and what stands around one request, in a real browser: filters, search, long lists, live changes, lost access, slow reads and older servers. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {answer, choice, digest, field, file, minutesAgo, receiver, request, skip, ticket, useBench} from "./needs-you-bench.test.js";
import {rarer, states} from "./needs-you-states.test.js";

let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

const many = (count, more = () => ({})) => Array.from({length: count}, (_, at) => request(`m${at}`, `Request number ${at + 1}`, [field("t", `What about ${at + 1}?`, "text")], {summary: {created_at: minutesAgo(at + 1)}, ...more(at)}));
const day = 'request:["alpha","req-day"]';
const titles = () => bench.text(".ask-title");
const until = (what, work, ...args) => tab.until(what, work, ...args);
const reads = part => state.reads.filter(path => path.includes(part));

test("filters, project and search narrow the list, and the count of open requests stays", {skip}, async () => {
  const given = states.choice.given();
  given.requests[1].summary.status = "snoozed";
  await bench.open(given);
  assert.deepEqual([await titles(), await bench.text(".pill")], [["Which release date?", given.requests[2].summary.title], ["Open", "Snoozed 1", "Answered", "All"]]);
  await bench.press("status:snoozed");
  await until("the snoozed one", () => document.querySelector(".ask-title")?.innerText === "Approve the new start page");
  assert.deepEqual(await bench.text(".ask-segments button"), ["Requests 2", "Your tickets 3"]);
  await bench.press("status:all");
  await until("all of them", () => document.querySelectorAll(".ask-title").length === 3);
  await tab.run(() => { const pick = document.querySelector("[data-key='scope:project']"); pick.value = "beta"; pick.dispatchEvent(new Event("change", {bubbles: true})); });
  await until("one project", () => document.querySelectorAll(".ask-title").length === 1);
  assert.doesNotMatch((await bench.text(".ask-meta")).join(), /Harbor/, "the choice above names the project");
  await bench.write("search", "release");
  await until("no match", () => /No request matches “release”/.test(document.querySelector(".ask-list").innerText));
  assert.deepEqual([await bench.focused(), (await bench.text(".ask-segments button"))[0]], ["search", "Requests 1"]);
  await bench.press("search:clear");
  await until("the project again", () => document.querySelectorAll(".ask-title").length === 1);
  assert.equal(await tab.run(() => document.querySelector("[data-key='search']").value), "");
});

test("a long list brings its next page by itself and keeps every row once", {skip}, async () => {
  await bench.open({requests: many(120)});
  assert.equal((await titles()).length, 50);
  for (const count of [100, 120]) {
    await tab.run(() => { const list = document.querySelector(".ask-list"); list.scrollTop = list.scrollHeight; });
    await until(`${count} rows`, wanted => document.querySelectorAll(".ask-title").length === wanted, count);
  }
  assert.equal(new Set(await titles()).size, 120);
  assert.equal(await tab.run(() => document.querySelector("[data-key='list:more']")), null);
});

test("the page opens where there is something to do: one request, else the tickets, else nothing", {skip}, async () => {
  await bench.open({requests: many(1)});
  assert.deepEqual([await tab.run(() => document.querySelector("#detail-heading").textContent), await bench.focused()], ["Request number 1", ""], "it takes no focus by itself");
  await bench.open({tickets: [ticket(4, "Water the plants")]});
  assert.deepEqual([await titles(), await bench.text(".ask-segments [aria-pressed='true']")], [["Water the plants"], ["Your tickets 1"]]);
  await bench.press('ticket:["alpha","tick-4"]');
  assert.deepEqual(await bench.asked(), [["ticket", "alpha", "tick-4"]]);
  await bench.open({requests: many(2)});
  assert.equal(await tab.run(() => document.querySelector("#detail").checkVisibility()), false, "no empty box stands beside the list");
});

test("a live change keeps the text, the focus and the place, and shows what is new", {skip}, async () => {
  await bench.open({requests: many(60)});
  await bench.press('request:["alpha","req-m30"]');
  await bench.write("field:t:text", "Half a sentence");
  const place = () => tab.run(() => { const row = document.querySelector("[aria-current].ask-row"); row.scrollIntoView({block: "nearest"}); return Math.round(row.getBoundingClientRect().top); }), before = await place();
  state.requests.unshift(...many(1).map(one => { one.summary.id = "req-new"; one.summary.title = "Brand new"; return one; }));
  state.version = 2;
  assert.equal(await bench.live(), "current");
  assert.deepEqual([await bench.focused(), await tab.run(() => document.activeElement.value), (await titles())[0]], ["field:t:text", "Half a sentence", "Brand new"]);
  assert.ok(Math.abs(await tab.run(() => Math.round(document.querySelector("[aria-current].ask-row").getBoundingClientRect().top)) - before) < 70, "the open row stays near its place");
});

test("a failed refresh keeps everything on the page and offers one more try", {skip}, async () => {
  await bench.open(states.answered.given());
  await states.answered.steps(bench);
  state.refuse = () => 503;
  assert.equal(await bench.live(), "TemporaryReadFailure");
  assert.deepEqual([(await titles()).length, (await bench.text(".ask-answer")).length, await bench.text(".ask-trouble p")], [1, 3, ["Not up to date"]], "said once");
  state.refuse = () => null;
  await bench.press("list:retry");
  await until("a current page", () => !document.querySelector(".ask-trouble"));
});

test("a read that never ends says so after its deadline, with a way on", {skip}, async () => {
  await bench.open(states.choice.given(), {isSlow: true});
  state.held = [];
  await bench.press(day);
  assert.match((await bench.text("#detail-body")).join(), /Loading/);
  await until("the deadline", () => /temporarily unavailable/.test(document.querySelector("#detail-body").innerText));
  assert.deepEqual([await bench.text("#detail-body button"), await tab.run(() => window.failures)], [["Try now"], ["TemporaryReadFailure"]]);
  state.held = null;
  await bench.press("request:retry");
  await until("the request", () => document.querySelector(".ask-form"));
});

test("lost access clears the request and its rows at once, also when a late answer still comes", {skip}, async () => {
  await bench.open(states.review.given());
  await bench.press('request:["alpha","req-review"]');
  await until("the picture", () => document.querySelector(".ask-picture"));
  state.held = [];
  await tab.run(() => { void window.live(); window.app.state.projects = window.app.state.projects.filter(project => project.id === "beta"); void window.page.applyGrants().catch(() => {}); });
  assert.deepEqual([(await titles()).length, await bench.text("#detail-body"), await tab.run(() => document.images.length)], [1, [], 0]);
  assert.doesNotMatch(await tab.run(() => document.body.innerHTML), /start-page|goes live/);
  state.held.splice(0).forEach(answerNow => answerNow());
  await until("the other project", () => document.querySelectorAll(".ask-title").length === 1);
});

test("a refused list, a refused request and withheld parts each say so, and never look empty", {skip}, async () => {
  await bench.open(states.choice.given());
  state.refuse = path => (/requests\//.test(path) ? 403 : null);
  await bench.press(day);
  await until("the refusal", () => /^Your access does not include this request\.$/.test(document.querySelector("#detail-body").innerText));
  const less = request("less", "Which release date?", [choice("d", "Which one?", ["A", "B"])], {withheld: ["ticket", "requester", "files", "recipients"], task_title: null, file_totals: null, files: null, summary: {task_key: null, requester: null, withheld: ["ticket", "requester"]},
    answers: [answer("ans-1", [{field_id: "d", choice_ids: ["opt-d-0"]}], {recipients: [receiver(1, null, "queued")], recipient_total: "1"})], every: [{}], answer_total: "1"});
  await bench.open({requests: [less]});
  await bench.press("answers");
  const words = (await bench.text("#detail-body"))[0];
  for (const part of [/^Example Your access does not include the ticket and who asked\./, /Your access does not include the files of this ticket\./, /A receiver · Queued/, /Your access does not include who received the answer\./]) assert.match(words, part);
});

test("an older server shows what it has, without labels of another form and without a lie", {skip}, async () => {
  const given = states.answered.given();
  await bench.open({...given, isOld: true});
  await bench.press("status:answered");
  await bench.press('request:["alpha","req-done"]');
  await until("the answers", () => document.querySelectorAll(".ask-answer").length === 3);
  const words = (await bench.text("#detail-body"))[0];
  assert.match(words, /Friday 8 January/);
  assert.match(words, /Earlier answers need a newer server\./);
  assert.doesNotMatch(words, /No value|Your access|Did the tests pass/);
  assert.equal((await bench.text(".ask-answer")).filter(text => /The question of this answer was not kept/.test(text)).length, 2);
  await bench.press("status:open");
  await bench.press('request:["alpha","req-page"]');
  await bench.press("field:ok:approved");
  await bench.press("action:answer");
  await until("the receipt", () => /Answered/.test(document.querySelector(".ask-receipt")?.innerText));
  assert.deepEqual([Object.hasOwn(state.commands[0].args, "form_identity"), reads("more=1").length, reads("/files").length], [false, 1, 0]);
});

test("every answer, every receiver and every file can be read to the last one", {skip}, async () => {
  const every = Array.from({length: 62}, (_, at) => answer(`ans-${at}`, [{field_id: "t", text: `Answer ${62 - at}`}], {created_at: minutesAgo(at + 5), recipients: [receiver(1, "Painter", "queued")], recipient_total: "120"}));
  const files = Array.from({length: 70}, (_, at) => file(`page-${at}.png`));
  const long = request("long", "How is it going?", [field("t", "And now?", "text")], {every, answers: every.slice(0, 5), answer_total: "62", lists: {submitted: files}, file_totals: {submitted: "70", earlier_request: "0", earlier_review: "0"},
    receivers: Object.fromEntries(every.map(({id}) => [id, Array.from({length: 120}, (_, at) => receiver(at + 1, `${id} reader ${at + 1}`, "queued"))]))});
  await bench.open({requests: [long]});
  assert.deepEqual([reads("/files").length, reads("/answers").length], [0, 0], "an ordinary request costs one read");
  await bench.press("answers");
  await bench.press("answers:all");
  await until("50 answers", () => document.querySelectorAll(".ask-answer").length === 50);
  await bench.press("answers:all:more");
  await until("62 answers", () => document.querySelectorAll(".ask-answer").length === 62);
  assert.match((await bench.text(".ask-answer")).at(-1), /Answer 1\b/);
  await bench.press("receivers:ans-61:all");
  for (const count of [100, 120]) { await bench.press("receivers:ans-61:more"); await until(`${count} receivers`, wanted => document.querySelectorAll("[data-item='answer:ans-61'] .ask-receivers li").length === wanted, count); }
  assert.equal(await tab.run(() => document.querySelectorAll("[data-item='answer:ans-60'] .ask-receivers li").length), 1, "the others keep theirs");
  await bench.press("file:submitted");
  await until("50 files", () => document.querySelectorAll(".ask-files li").length === 50);
  await bench.press("file:submitted:more");
  await until("70 files", () => document.querySelectorAll(".ask-files li").length === 70);
});

test("a file that was recorded without a name does not show its ID", {skip}, async () => {
  const lost = file("9f1c2ab0-77aa-4e35-a5c0-1d2e3f405060", {attachment_id: "9f1c2ab0-77aa-4e35-a5c0-1d2e3f405060", version: null, sha256: null, size: null, kept: false, recorded_at: minutesAgo(9000)});
  await bench.open({requests: [request("old", "Look once more", [field("ok", "Is it fine?", "approval")], {files: [file("page.png")], lists: {earlier_request: [], earlier_review: [], submitted: [lost]}, file_totals: {submitted: "1", earlier_request: "0", earlier_review: "0"}})]});
  await bench.press("file:submitted");
  await until("the file", () => document.querySelector(".ask-files li"));
  assert.match((await bench.text(".ask-files li"))[0], /^A file without a name This earlier file was not kept\. · /);
});

test("a press looks at the file, one press compares it with the version before, and the focus comes back", {skip}, async () => {
  await bench.open(states.review.given());
  await bench.press('request:["alpha","req-review"]');
  await until("the see-through picture", () => document.querySelector(".ask-picture.clear"));
  assert.equal(await tab.run(() => getComputedStyle(document.querySelector(".ask-picture")).backgroundColor), "rgb(148, 148, 148)", "on the gray that shows black and white outlines");
  await bench.press("file:compare");
  await until("both", () => [...document.querySelectorAll(".ask-stage img")].filter(image => image.complete && image.naturalWidth > 0).length === 2);
  assert.deepEqual([await bench.text(".ask-stage figcaption"), await tab.run(() => new Set([...document.querySelectorAll(".ask-stage img")].map(image => Math.round(image.getBoundingClientRect().width))).size)], [["Now", "Before"], 1]);
  await bench.key("Escape");
  await until("the page again", () => !document.querySelector("dialog"));
  assert.equal(await bench.focused(), "file:compare");
  await bench.press("file:look");
  assert.deepEqual([await bench.text(".ask-viewer h2"), await tab.run(() => document.querySelector(".ask-viewer").innerText.includes("SHA"))], [["start-page.png"], false]);
  await bench.press("viewer:close");
  await until("the page", () => !document.querySelector("dialog"));
  assert.equal(await tab.run(() => document.querySelector(".ask-stage")), null);
});

test("a canceled request opens by its ID, can only be read, and stands in no list", {skip}, async () => {
  await bench.open(rarer.canceled.given(), rarer.canceled.how);
  assert.deepEqual([await bench.text(".ask-state p"), (await bench.text(".ask-choices")).length, (await titles()).length], [["Canceled. Nothing can be sent."], 1, 2]);
  await bench.press("request:next");
  await until("the next one", () => document.querySelector("#detail-heading").textContent === "Approve the new start page");
});

test("keys: down and up in the list, Return, Escape, slash, and the list of keys with its switch", {skip}, async () => {
  await bench.open(states.choice.given());
  await tab.run(() => document.querySelector(".ask-row").focus());
  await bench.key("ArrowDown");
  assert.equal(await bench.focused(), 'request:["alpha","req-page"]');
  await bench.key("Enter");
  await until("the request", () => document.querySelector(".ask-form"));
  assert.equal(await bench.focused(), "detail-heading");
  await bench.key("Escape");
  assert.equal(await bench.focused(), 'request:["alpha","req-page"]');
  await bench.key("/");
  assert.equal(await bench.focused(), "search");
  await tab.run(() => document.querySelector(".ask-row").focus());
  await bench.key("?");
  assert.match((await bench.text(".keys-help"))[0], /Keys.*Next or previous request.*Single-key shortcuts/);
  await bench.press("keys:single");
  await bench.press("keys:close");
  await tab.run(() => document.querySelector(".ask-row").focus());
  await bench.key("/");
  assert.notEqual(await bench.focused(), "search", "turned off");
  await tab.run(() => localStorage.clear());
});

test("text of a request is text: no markup, no link and no picture comes out of it", {skip}, async () => {
  const bad = '<img src=x onerror="window.hit=1"><a href="javascript:window.hit=1">x</a>';
  await bench.open({requests: [request("bad", bad, [choice("c", bad, [bad, "b"])], {description: bad, task_title: bad, summary: {requester: bad}, command: {text: bad, expected: bad, reason: bad, has_folder: true}, answers: [answer("ans-1", [{field_id: "c", custom_text: bad}], {explanation: bad, recipients: [receiver(1, bad, "queued")], recipient_total: "1"})], every: [{}], answer_total: "1"})]});
  await bench.press("answers");
  assert.deepEqual(await tab.run(() => [window.hit ?? null, document.querySelectorAll("#main :is(img, a), #detail :is(img, a)").length]), [null, 0]);
  await tab.run(() => { Object.defineProperty(navigator, "clipboard", {value: {writeText: async text => { window.copied = text; }}}); });
  state.requests[0].command.text = "make check";
  await bench.live();
  await bench.press("check:copy");
  assert.equal(await tab.run(() => window.copied), "make check", "the copy is what stands there now");
  state.requests[0].command.text = bad;
  await bench.live();
  assert.match((await bench.text(".ask-check"))[0], /^Run this check.*Copy command.*Expected:.*Why:.*The folder is shown in the desktop app\.$/);
  assert.deepEqual([tab.problems, digest("x").length], [[], 64]);
});
