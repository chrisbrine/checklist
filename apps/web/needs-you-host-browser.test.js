/* The Needs You page inside a desktop app, against a scripted one: what it hands over, what it says about a text, and what the app may ask of it. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {ScriptedApp, ready} from "./needs-you-app.test.js";
import {choice, field, request, skip, useBench} from "./needs-you-bench.test.js";
import {look, rooms} from "./needs-you-layout-browser.test.js";
import {states} from "./needs-you-states.test.js";
import {wait} from "./testing/browser.js";

const server = 'request:["alpha","req-server"]', backup = "field:window:text";
let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

let desk;

async function open(given, how) {
  desk = new ScriptedApp(bench);
  await desk.open(given, how);
}

test("keys before the first reply, late replies and a word that is still being composed change nothing in the field", {skip}, async () => {
  await open();
  await bench.press(server);
  await ready(tab);
  desk.held = [];
  await bench.write(backup, "a");
  await tab.send("Input.insertText", {text: "b"});
  await tab.send("Input.imeSetComposition", {text: "ç", selectionStart: 1, selectionEnd: 1});
  assert.deepEqual(desk.kinds("draft_edit").map(({value, seen}) => [value, seen]), [["a", "0"], ["ab", "0"], ["abç", "0"]]);
  for (const send of desk.held.reverse()) await send();
  desk.held = null;
  assert.equal(await tab.run(() => document.activeElement.value), "abç");
  await tab.send("Input.insertText", {text: "ça"});
  assert.deepEqual([await tab.run(() => document.activeElement.value), desk.fields.window.value], ["abça", "abça"]);
});

test("the page says Saved only beside the field in use, and Not saved at once and everywhere", {skip}, async () => {
  await open();
  await bench.press(server);
  await ready(tab);
  const safety = () => tab.run(() => [...document.querySelectorAll(".ask-safety > p:first-child")].filter(node => node.checkVisibility({visibilityProperty: true}) && node.innerText).map(node => node.innerText));
  await bench.write(backup, "Night");
  await tab.until("Saved", () => /Saved/.test(document.querySelector(".ask-question:focus-within .ask-safety")?.innerText));
  await tab.run(() => document.activeElement.blur());
  assert.deepEqual(await safety(), []);
  desk.held = [];
  await bench.write(backup, "s");
  await wait(300);
  assert.deepEqual(await safety(), [], "a quick save needs no word");
  await tab.until("Saving", () => /Saving…/.test(document.querySelector(".ask-question:focus-within .ask-safety")?.innerText));
  Object.assign(desk, {held: null, verdict: {state: "unsaved", reason: "full"}});
  await tab.send("Input.insertText", {text: "!"});
  await tab.until("Not saved", () => /The store for drafts on this computer is full/.test(document.querySelector("#detail").innerText));
  await tab.run(() => document.activeElement.blur());
  assert.deepEqual([await safety(), (await tab.run(() => window.said)).filter(text => text === "Not saved")], [["Not saved. The store for drafts on this computer is full. If Checklist stops, this text is lost."], ["Not saved"]]);
});

test("text of another window stands beside the field, the app keeps both, and either one can stay", {skip}, async () => {
  for (const [button, wanted] of [["drop", "Mine too"], ["use", "Theirs"]]) {
    await open();
    await bench.press(server);
    await ready(tab);
    await bench.write(backup, "Mine");
    await desk.elsewhere("window", "Theirs");
    assert.deepEqual([await tab.run(() => document.activeElement.value), (await bench.text(".ask-other"))[0]], ["Mine", "Also written in another window: “Theirs” Use this Remove"]);
    await tab.send("Input.insertText", {text: " too"});
    assert.deepEqual([desk.fields.window.value, desk.fields.window.second], ["Theirs", "Mine too"], "typing on loses neither");
    await desk.tell();
    assert.deepEqual([await tab.run(() => document.activeElement.value), (await bench.text(".ask-other"))[0]], ["Mine too", "Also written in another window: “Theirs” Use this Remove"]);
    await bench.press(`field:window:${button}`);
    assert.deepEqual([desk.fields.window.value, desk.fields.window.second, await bench.text(".ask-other"), await tab.run(() => document.querySelector("[data-key='field:window:text']").value)], [wanted, null, [], wanted]);
  }
});

test("a choice of another window shows here too, and one made here is handed over as its options", {skip}, async () => {
  await open();
  await bench.press(server);
  await ready(tab);
  await bench.press("field:region:opt-region-0");
  assert.deepEqual([desk.kinds("draft_edit").at(-1).value, desk.fields.region.value], ['{"option_ids":["opt-region-0"]}', {selections: ["opt-region-0"], text: ""}]);
  await desk.elsewhere("region", {selections: ["opt-region-2"], text: ""});
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll(".ask-option :checked")].map(node => node.dataset.key)), ["field:region:opt-region-2"]);
});

test("the strip answers: a short form is not on the page, the title stands once, and nothing there can send", {skip}, async () => {
  await open(states.choice.given());
  await bench.press('request:["alpha","req-day"]');
  await tab.until("the selection", () => window.asked.some(([kind]) => kind === "request_selection"));
  assert.deepEqual([await bench.text(".ask-form"), await bench.text(".ask-bar"), await tab.run(() => document.querySelector("#detail .pane-head").getBoundingClientRect().height)], [[], [], 1]);
  assert.equal((await tab.run(() => document.querySelector("#detail").innerText.match(/Which release date/g)))?.length ?? 0, 1, "only its hidden name is there");
  await bench.press('request:["beta","req-limit"]');
  await tab.until("the selection", () => window.asked.filter(([kind]) => kind === "request_selection").length === 2);
  assert.ok(await tab.run(() => document.querySelector("#detail .pane-head").getBoundingClientRect().height) > 20, "the row had to cut this title, so the request has it");
  assert.deepEqual(desk.kinds("request_selection").map(({project_id, request_id, revision, form_revision}) => [project_id, request_id, revision, form_revision]), [["alpha", "req-day", "907", "731"], ["beta", "req-limit", "907", "731"]]);
  assert.equal(desk.kinds("deselect").length, 1);
  await bench.press("status:answered");
  await bench.press("sheet:media_receipts");
  assert.deepEqual([desk.kinds("native_sheet"), state.commands, state.reads.some(path => path.includes("commands"))], [[{kind: "native_sheet", sheet: "media_receipts"}], [], false]);
});

test("a new form changes nothing until the app shows it, and the next one gets a presentation of its own", {skip}, async () => {
  await open();
  await bench.press(server);
  await ready(tab);
  const one = state.requests[0];
  one.fields = [...one.fields.slice(0, 3), field("window", "When may it restart?", "text")];
  Object.assign(one, {form_identity: "2".repeat(64)});
  Object.assign(one.summary, {form_revision: "732", revision: "908"});
  await bench.live();
  assert.deepEqual([(await bench.text(".ask-question")).length, desk.kinds("request_selection").length], [5, 1]);
  await tab.run(() => window.__checklistPage.select({project_id: "alpha", request_id: "req-server"}));
  await ready(tab);
  assert.deepEqual([(await bench.text(".ask-prompt")).at(-1), desk.kinds("request_selection").at(-1).form_revision], ["When may it restart?", "732"]);
  one.summary.revision = "909";
  await bench.live();
  await tab.until("a third selection", () => window.asked.filter(([kind]) => kind === "request_selection").length === 3);
});

test("files are chosen, named and removed by the app, and a look carries the number of the file", {skip}, async () => {
  const key = request("key", "Send the key", [field("key", "The public key", "file", {explains_file: true}), choice("who", "For whom?", ["Ana", "Ben"]), field("folder", "The whole folder", "directory", {required: false})]);
  await open({requests: [key, ...states.review.given().requests]});
  await bench.press('request:["alpha","req-key"]');
  await tab.until("the form", () => document.querySelector("[data-key='field:key:choose']:enabled"));
  desk.files = {
    key: {seen: 4, items: [{name: "deploy.pub", size: "1100", state: "added", local: true, kind: "file"}, {name: "old.pub", size: "900", state: "beside"}, {name: "new.pub", size: "900", state: "unsure"}]},
    folder: {seen: 1, items: [{name: "assets", size: "4096", state: "added", local: true, kind: "directory"}]},
  };
  await desk.tell();
  assert.deepEqual(await bench.text(".ask-files li"), [
    "deploy.pub 1.1 KB · stays on this Mac Find the file again… Remove",
    "old.pub 900 bytes · Not added, because the list changed Use it here Remove",
    "new.pub 900 bytes · Not certain that this file arrived Check again Remove",
    "assets 4.1 KB · stays on this Mac Find the folder again… Remove",
  ]);
  for (const button of ["choose", "relink_file:0", "choose_file:1", "check_file:2", "remove_file:0"]) await bench.press(`field:key:${button}`);
  await bench.press("field:folder:choose");
  await bench.press("field:folder:relink_file:0");
  const same = {presentation: "p1", field_id: "key", files_seen: "4"};
  const sameFolder = {presentation: "p1", field_id: "folder", files_seen: "1"};
  assert.deepEqual(desk.asked.filter(({kind}) => kind.endsWith("_file")), [
    {kind: "choose_file", ...same}, {kind: "relink_file", ...same, file: "0"}, {kind: "choose_file", ...same, file: "1"},
    {kind: "check_file", ...same, file: "2"}, {kind: "remove_file", ...same, file: "0"},
    {kind: "choose_file", ...sameFolder}, {kind: "relink_file", ...sameFolder, file: "0"},
  ]);
  desk.files.key.seen = 5;
  await desk.tell();
  await bench.press("field:key:choose");
  assert.equal(desk.asked.at(-1).files_seen, "5", "the button names the list of this moment, although it looks the same");
  await bench.press('request:["alpha","req-review"]');
  await tab.until("the selection", () => window.asked.filter(([kind]) => kind === "request_selection").length === 2);
  for (const button of ["file:look", "file:compare"]) await bench.press(button);
  await tab.until("the earlier files", () => document.querySelector("[data-key='compare:earlier_request:0']"));
  await bench.press("compare:earlier_request:0");
  assert.deepEqual(desk.asked.filter(({kind}) => kind === "look" || kind === "compare"), [{kind: "look", presentation: "p2", list: "target", file: "0"}, {kind: "compare", presentation: "p2", list: "earlier_request", file: "0"}]);
  assert.equal(await tab.run(() => document.querySelector("dialog")), null, "the page opens no viewer of its own there");
});

test("the app moves, finds, shows a field and brings the page back to its place", {skip}, async () => {
  await open();
  await bench.press("segment:tickets");
  assert.equal(await tab.run(() => document.querySelector("#detail").checkVisibility()), false);
  await tab.run(() => window.__checklistPage.select({project_id: "alpha", request_id: "req-page"}));
  assert.deepEqual([await bench.text(".ask-segments [aria-pressed='true']"), await bench.focused()], [["Requests 3"], "detail-heading"]);
  await tab.run(() => window.__checklistPage.move(-1));
  assert.equal(await bench.focused(), "detail-heading");
  await tab.run(() => window.__checklistPage.find());
  assert.equal(await bench.focused(), "search");
  await ready(tab);
  await tab.run(() => window.__checklistPage.show_field("window"));
  assert.equal(await bench.focused(), backup);
  await desk.tell({drafts: [{project_id: "alpha", request_id: "req-page"}]});
  assert.match((await bench.text(".ask-row"))[1], /Draft$/);
  await tab.run(() => window.__checklistPage.select({segment: "tickets"}));
  assert.deepEqual([await bench.text(".ask-segments [aria-pressed='true']"), await bench.text(".ask-title"), await bench.text("#detail-body")], [["Your tickets 3"], ["Write down how a backup is restored", "Choose the pictures for the start page", "Check the invoice of the host"], []]);
  await tab.run(() => window.__checklistPage.select({project_id: "alpha", request_id: "req-page", opens: false}));
  assert.deepEqual([await bench.focused(), await tab.run(() => document.querySelector("#detail").checkVisibility()), desk.kinds("deselect").length], ['request:["alpha","req-page"]', false, desk.kinds("request_selection").length], "it leads to the row and opens nothing");
  await bench.press(server);
  await ready(tab);
  await bench.write("search", "server");
  await tab.until("the match", () => document.querySelectorAll(".ask-title").length === 1);
  await wait(200);
  const {place} = desk.kinds("place").at(-1);
  assert.doesNotMatch(place, /server"[^}]*typed|"text"/);
  assert.deepEqual([JSON.parse(place).request, JSON.parse(place).isOpen], [{project: "alpha", id: "req-server"}, true]);
  await open(states.form.given(), {place});
  await ready(tab);
  assert.deepEqual([await tab.run(() => document.querySelector("#detail-heading").textContent), await tab.run(() => document.querySelector("[data-key='search']").value)], ["Set up the test server", ""]);
});

test("Overview opens the filtered list without a detail, pending search or saved text", {skip}, async () => {
  await open();
  await bench.press(server);
  await ready(tab);
  const list = () => tab.run(() => [window.page.filter, window.page.typed, window.page.pane.key]);
  await tab.run(() => {
    window.page.search("older text");
    return window.__checklistPage.select({segment: "requests", opens: false, project_id: "beta", query: "server"});
  });
  await wait(400);
  const scoped = [{status: "open", project: "beta", text: "server"}, "server", null];
  assert.deepEqual(await list(), scoped);
  assert.deepEqual(await bench.text(".ask-row"), []);
  await tab.run(() => window.__checklistPage.refresh());
  await tab.run(() => window.__checklistPage.select({segment: "requests", opens: false, project_id: "lost", query: "other"}));
  await tab.run(() => window.__checklistPage.select({segment: "requests", opens: false, query: "é".repeat(2001)}));
  assert.deepEqual(await list(), scoped);
  assert.doesNotMatch(desk.kinds("place").at(-1).place, /"text"|"typed"|"query"/);
  await tab.run(() => window.__checklistPage.select({segment: "requests", opens: false, query: "server"}));
  assert.deepEqual(await list(), [{status: "open", project: "", text: "server"}, "server", null]);
  assert.deepEqual(await bench.text(".ask-title"), ["Set up the test server"]);
  await tab.run(() => window.__checklistPage.select({segment: "requests", opens: false}));
  assert.deepEqual(await list(), [{status: "open", project: "", text: ""}, "", null]);
  assert.equal(desk.kinds("request_selection").length, 1);
});

const presses = {
  "the list alone": [states.choice, async () => {}], "the tickets": [states.tickets, states.tickets.steps], "a short form": [states.choice, () => bench.press('request:["alpha","req-day"]')], "a review": [states.review, states.review.steps],
  "the long form": [states.form, async () => {
    await bench.press(server);
    await ready(tab);
    desk.verdict = {state: "unsaved", reason: "disk"};
    await bench.write(backup, "Night");
    await tab.until("Not saved", () => /The disk refused it/.test(document.querySelector("#detail").innerText));
  }],
};
for (const [name, room] of Object.entries(rooms)) {
  test(`inside the window of the app, ${name}: every part has its place, is whole, readable and said once`, {skip}, async () => {
    for (const [state, [{given}, steps]] of Object.entries(presses)) {
      await open(given(), room);
      await steps(bench);
      assert.deepEqual([state, await tab.run(() => document.documentElement.dataset.chrome), (await look(tab, room)).faults], [state, "host", []]);
    }
  });
}
