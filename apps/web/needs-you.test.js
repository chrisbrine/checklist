/* The rules of the Needs You page without a browser: the arguments of a command, the drafts, the reads with an older server, and what a note about the place may hold. */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";

installDom();
const {actionOf, answerWord, browserActions, commandFor, dateText, deliveryWord, leaves, optionsOf, receiptText, rulesOf, sizeText, valueTexts, withheldText} = await import("./needs-you-model.js");
const {HostDraft, PageDraft} = await import("./needs-you-draft.js");
const {formPart} = await import("./needs-you-form.js");
const {PageHost} = await import("./needs-you-host.js");
const {readPlace} = await import("./needs-you-place.js");
const {RequestRead, answerList, fileList, ownTickets, receiverList, requestList} = await import("./needs-you-reads.js");
const {ReadRefused, TemporaryReadFailure} = await import("./read.js");
const {passesEdge} = await import("./testing/edge.js");
const {core, skip} = await loadWebCore();
const {cases} = JSON.parse(readFileSync(new URL("../macos/Tests/Shared/request-cases.json", import.meta.url), "utf8"));
const text = {id: "q", label: "Where?", kind: "text", required: true, multiple: false, allow_custom: false, options: []};
const pick = {...text, id: "c", kind: "choice", allow_custom: true, options: [{id: "a", label: "North"}, {id: "b", label: "South"}]};
const settled = () => new Promise(done => setImmediate(done));

test("a browser sends what the shared cases say, and never a file or a look", {skip}, () => {
  const names = [];
  for (const {name, detail, draft, expected, action, method, arguments: args} of cases) {
    const rules = rulesOf(core, detail, draft);
    assert.deepEqual([rules.answers, rules.missing, rules.actions], [expected.answers, expected.missing, expected.actions], name);
    if (!args || detail.files?.length || detail.fields.some(field => ["file", "directory", "either"].includes(field.kind))) continue;
    const command = commandFor(action, detail, rules.answers, draft.explanation ?? ""), {request_id: id, expected_revision: revision, form_revision: form, form_identity: identity, ...sent} = command.args;
    const {files, inspected_evidence: _looks, ...wanted} = args;
    assert.deepEqual([command.method, id, revision, form], [method, detail.summary.id, Number(detail.summary.revision), Number(detail.summary.form_revision)], name);
    if (method === "human_request_answer") assert.equal(identity, detail.form_identity, name);
    assert.deepEqual([sent, files ?? []], [Object.fromEntries(Object.entries(wanted).filter(([key, value]) => key !== "explanation" || value)), []], name);
    assert.equal(actionOf(command), action, name);
    names.push(name);
  }
  assert.deepEqual(names.map(name => name.split(" ")[0]).filter((name, at, every) => every.indexOf(name) === at), ["text", "one", "own", "several", "approved", "passed", "cannot_do", "clarification", "snooze", "unsnooze", "cancel"]);
});

test("a browser offers nothing that the service would refuse", {skip}, () => {
  const summary = {id: "r", project_id: "p", task_id: "t", revision: "4", form_revision: "2", status: "open"}, old = {summary, fields: [text], answers: [], target: null}, all = () => true;
  assert.deepEqual([...browserActions(old, all)], ["answer", "partial", "clarification", "cannot_do", "snooze", "cancel"], "an older server names no actions");
  assert.deepEqual([...browserActions({...old, target: {sha256: "x"}}, all)], [], "nor does it say that a request is protected");
  assert.deepEqual([...browserActions({...old, summary: {...summary, task_id: null, status: "snoozed"}}, all)], ["unsnooze", "cancel"]);
  assert.deepEqual([...browserActions({...old, fields: [{...text, kind: "file"}]}, all)], ["snooze", "cancel"]);
  assert.deepEqual([...browserActions({...old, protected: true, actions: []}, all)], []);
  assert.deepEqual([...browserActions({...old, actions: ["answer", "snooze"]}, grant => grant === "human_request_snooze")], ["snooze"]);
  assert.deepEqual([...browserActions({...old, summary: {...summary, status: "canceled"}}, all)], []);
});

test("words say what is known and nothing more", () => {
  assert.deepEqual(["saved_for_pickup", "queued", "acknowledged", "delivered", "failed", "something_new"].map(deliveryWord), ["Saved for pickup", "Queued", "Acknowledged", "Delivered", "Delivery unavailable", "Delivery unavailable"]);
  assert.deepEqual([{action: "answered", complete: true}, {action: "answered", complete: false}, {action: "clarification"}, {action: "cannot_do"}, {}].map(answerWord), ["Answered", "Part of an answer", "Question to the agent", "Cannot do", "Answered"]);
  assert.deepEqual(valueTexts({text: null, choice_ids: ["a", "gone"], result: null, custom_text: "Up"}, pick), ["North", "A choice whose words were not kept", "Up"], "an ID never stands for a word");
  assert.deepEqual(valueTexts({text: "Up", choice_ids: [], custom_text: "Up"}, pick), ["Up"], "the server gives an own answer in the field of before too");
  assert.deepEqual([withheldText(undefined, ["files"]), withheldText([], ["files"]), withheldText(["files", "ticket"], ["files"])], [null, null, "Your access does not include the files of this ticket."]);
  assert.deepEqual([sizeText("0"), sizeText("1204300"), sizeText("48200"), sizeText(null)], ["0 bytes", "1.2 MB", "48 KB", null]);
  assert.deepEqual([dateText("no date"), /2025/.test(dateText("2025-03-01T10:00:00Z", new Date("2026-12-26T10:00:00Z")))], [null, true]);
  assert.deepEqual(optionsOf({...text, kind: "approval", options: [{id: "approved", label: "x"}]}), [["approved", "Approve"]]);
  const told = {action: "partial", title: "Title", missing: ["Size"]};
  assert.deepEqual([receiptText(told, true), receiptText(told, false)], ["Part sent. Still to answer: “Size”", "Part sent · Title. Still to answer: “Size”"]);
  assert.deepEqual([true, false].map(isHere => receiptText({action: "answer", title: "Title", missing: []}, isHere)), ["Answer recorded", "Answered · Title"]);
  assert.equal(receiptText({action: "cancel", title: "", missing: []}, false), "Canceled · a request that you can no longer see");
  assert.deepEqual([leaves("open", {state: "pending", owner_snoozed: false}), leaves("open", {state: "pending", owner_snoozed: true}), leaves("snoozed", {state: "pending", owner_snoozed: false}), leaves("all", {state: "canceled"})], [false, true, true, false]);
});

test("an own answer and an option exclude each other, and a new form keeps only the texts of unchanged questions", () => {
  const form = {draft: {}}, draft = new PageDraft(form);
  assert.equal(draft.begin("one", [text, pick]), null);
  draft.write(pick, {chosen: ["a"]});
  draft.write(pick, {text: "Up"});
  assert.deepEqual([draft.text("c"), draft.chosen("c")], ["Up", []]);
  draft.write(pick, {chosen: ["b"]});
  draft.write(text, {text: "West"});
  draft.note = "Soon";
  assert.deepEqual([draft.text("c"), draft.chosen("c"), draft.isEmpty], ["", ["b"], false]);
  const lost = new PageDraft(form).begin("two", [text, {...pick, label: "Which way?"}]), after = new PageDraft(form);
  assert.deepEqual([after.text("q"), after.chosen("c"), after.note, lost.get("c")], ["West", [], "Soon", "South"]);
});

/** An app that writes down each request at once and answers when the test says so. */
function scripted(capabilities = ["draft_edit"]) {
  const asked = [], port = {version: 1, capabilities, request: (kind, fields) => new Promise((done, fail) => { asked.push({kind, fields, done, fail}); })};
  return {asked, host: new PageHost({__checklistHost: port})};
}

test("each key reaches the app in its own event, and late replies change nothing in the field", async () => {
  const {asked, host} = scripted(), news = [], draft = new HostDraft(host, [text], {isTyping: () => true, onNews: (_id, words) => news.push(words)});
  draft.present("one");
  for (const value of ["W", "We", "Wes"]) {
    draft.write(text, {text: value});
    assert.equal(asked.at(-1).fields.value, value, "handed over before the event ends");
  }
  assert.deepEqual(asked.map(({fields}) => fields.seen), ["0", "0", "0"]);
  asked[2].done({version: "3", state: "held"});
  asked[0].done({version: "1", state: "saved"});
  asked[1].done({version: "2", state: "saved"});
  await settled();
  assert.deepEqual([draft.text("q"), draft.mark("q").state], ["Wes", "held"], "an earlier reply says nothing about the newest text");
  draft.take({presentation: "one", fields: {q: {value: "We", version: "2", state: "saved"}}});
  assert.deepEqual([draft.text("q"), draft.mark("q").state], ["Wes", "held"]);
  draft.take({presentation: "one", fields: {q: {value: "Wes", version: "3", state: "saved"}}});
  assert.equal(draft.mark("q").state, "saved");
  draft.take({presentation: "zero", fields: {q: {value: "Other", version: "9", state: "saved"}}});
  assert.equal(draft.text("q"), "Wes", "a draft of another presentation belongs to another request");
});

test("a list of files that comes late changes nothing, for each question alone, and a new presentation counts anew", () => {
  const files = [{...text, id: "one", kind: "file"}, {...text, id: "two", kind: "file"}], draft = new HostDraft({ask: () => new Promise(() => {})}, files, {isTyping: () => false, onNews() {}});
  const tell = (presentation, id, seen, name) => draft.take({presentation, files: {[id]: {seen, items: [{name}]}}}), names = () => files.map(({id}) => [draft.files(id).seen, ...draft.files(id).items.map(({name}) => name)]);
  draft.present("a");
  for (const [id, seen, name] of [["one", "8", "current"], ["two", "2", "other"], ["one", "7", "older"], ["two", "3", "newer"]]) tell("a", id, seen, name);
  assert.deepEqual(names(), [[8, "current"], [3, "newer"]]);
  tell("a", "one", "10", "ten");
  tell("a", "one", "9", "nine");
  assert.deepEqual(names()[0], [10, "ten"], "versions are numbers, not words");
  draft.present("a");
  assert.deepEqual(names()[0], [10, "ten"], "the same presentation keeps its files");
  draft.present("b");
  assert.deepEqual(names(), [[0], [0]], "a new one has none until the app tells them");
  tell("a", "one", "11", "of the old presentation");
  draft.take({presentation: "b", files: {}});
  assert.deepEqual(names(), [[0], [0]]);
  tell("b", "one", "1", "begun anew");
  tell("b", "one", "0", "late again");
  assert.deepEqual(names()[0], [1, "begun anew"]);
});

test("text of another window stands beside the field until the owner chooses, and the app can keep both", async () => {
  const {asked, host} = scripted(), draft = new HostDraft(host, [text], {isTyping: () => true, onNews() {}});
  draft.present("one");
  draft.write(text, {text: "Mine"});
  asked[0].done({version: "1", state: "saved"});
  await settled();
  draft.take({presentation: "one", fields: {q: {value: "Theirs", version: "2", state: "saved"}}});
  assert.deepEqual([draft.text("q"), draft.mark("q").other], ["Mine", "Theirs"]);
  draft.write(text, {text: "Mine too"});
  assert.equal(asked.at(-1).fields.seen, "1", "the other text does not count as seen, so the app finds the conflict");
  asked.at(-1).done({version: "2", state: "held"});
  await settled();
  draft.take({presentation: "one", fields: {q: {value: "Theirs", version: "2", second: "Mine too", state: "saved"}}});
  assert.deepEqual([draft.text("q"), draft.mark("q").other, draft.mark("q").state], ["Mine too", "Theirs", "saved"], "the owner's own words are never shown as those of the other window");
  draft.settle("q", true);
  assert.deepEqual([draft.text("q"), draft.mark("q").other], ["Theirs", null]);
  assert.deepEqual([asked.at(-1).fields.value, asked.at(-1).fields.seen], ["Theirs", "2"]);
});

test("a refused key is handed over again with the next presentation, and choices go as one value", async () => {
  const {asked, host} = scripted(), news = [], draft = new HostDraft(host, [text, pick], {isTyping: () => false, onNews: (_id, words) => news.push(words)});
  assert.equal(draft.isReady, false);
  draft.present("one");
  draft.write(text, {text: "West"});
  asked[0].fail(new Error("old presentation"));
  await settled();
  assert.deepEqual([draft.mark("q").state, news.at(-1), draft.text("q")], ["unsaved", "Not saved", "West"]);
  draft.present("two");
  assert.deepEqual([asked.at(-1).fields.presentation, asked.at(-1).fields.value], ["two", "West"]);
  asked.at(-1).done({version: "1", state: "unsaved", reason: "full"});
  await settled();
  assert.deepEqual([draft.mark("q").state, draft.mark("q").reason], ["unsaved", "full"]);
  draft.write(pick, {chosen: ["b"]});
  assert.equal(asked.at(-1).fields.value, '{"option_ids":["b"]}');
  draft.write(pick, {text: "Up"});
  assert.deepEqual([asked.at(-1).fields.value, draft.chosen("c")], ['{"custom_text":"Up"}', []], "the part that changed, and the app clears the other one");
  draft.take({presentation: "two", fields: {q: {value: "", version: "0"}, c: {value: {selections: ["a", 7], text: ""}, version: "9"}}});
  assert.deepEqual(draft.chosen("c"), [], "an edit is still open");
  draft.take({presentation: "two", fields: {q: {value: "Elsewhere", version: "5", state: "saved"}}});
  assert.equal(draft.text("q"), "Elsewhere", "nobody is typing there");
});

test("the page asks the app only for what the table names, with exactly those fields", async () => {
  const {asked, host} = scripted(["look", "place", "sign", "human_request_answer"]);
  await assert.rejects(host.ask("deselect"), /does not offer/);
  for (const kind of ["sign", "human_request_answer"]) await assert.rejects(host.ask(kind, {}), /does not offer/, `${kind} is no request of this page`);
  host.ask("look", {presentation: "one", list: "target", file: 0, answers: "secret"});
  assert.deepEqual(asked, [{...asked[0], kind: "look", fields: {presentation: "one", list: "target", file: "0"}}]);
  assert.equal(new PageHost({}).can("look"), false);
  assert.equal(new PageHost({__checklistHost: {version: 2, capabilities: ["look"], request() {}}}).can("look"), false);
});

test("a note about the place keeps no search text and trusts nothing", () => {
  assert.deepEqual(readPlace(JSON.stringify({segment: "x", status: "odd", project: "a\u0000", request: {project: "p"}, isOpen: 1, anchors: [{item: 1}, {item: "i", top: 4}], typed: "secret"})),
    {segment: "requests", filter: {status: "open", project: ""}, request: null, isOpen: false, anchors: [{item: "i", top: 4}]});
  for (const bad of ["", "null", "[", "7", JSON.stringify({segment: "x".repeat(9000)})]) assert.equal(readPlace(bad), null);
});

/** A reader that answers each path by a rule. */
function readerApp(answer) {
  const asked = [], json = async (path, decoder, scope) => { asked.push({path, decoder, scope}); return {data: await answer(path)}; };
  return {asked, state: {projects: [{id: "p"}]}, run: (lane, read) => lane.run(read), reader: {json, page: async (build, cursor, decoder, scope) => ({...await json(build(cursor), decoder, scope), cursor, reset: false})}};
}
const item = {summary: {id: "r"}}, refusal = status => new ReadRefused(status, null);

test("a server or an edge without more=1 is asked once without it, and then for the rest of the visit", async () => {
  for (const status of [400, 404]) {
    const app = readerApp(path => { if (path.includes("more=1")) throw refusal(status); return {item}; }), read = new RequestRead(app);
    assert.deepEqual(await read.read({project: "p", id: "r"}), item);
    assert.equal(read.isOld, true);
    await read.read({project: "p", id: "r"});
    assert.deepEqual(app.asked.map(({path}) => path.includes("more=1")), [true, false, false]);
  }
});

test("a request that is gone says nothing about the server, and a failure for now is not asked twice", async () => {
  const gone = new RequestRead(readerApp(() => { throw refusal(404); })), late = readerApp(() => { throw new TemporaryReadFailure("Timed out"); });
  await assert.rejects(gone.read({project: "p", id: "r"}), error => error.status === 404);
  assert.equal(gone.isOld, false);
  await assert.rejects(new RequestRead(late).read({project: "p", id: "r"}), TemporaryReadFailure);
  assert.equal(late.asked.length, 1);
});

test("each long list names what it belongs to, and files and receivers are told apart by what they are", async () => {
  const request = {project: "p", id: "r"}, files = readerApp(() => ({rows: [1, 2, 2].map(version => ({attachment_id: "a", version, form_revision: null, recorded_at: null})), has_more: false})), list = fileList(files, request, "submitted");
  await list.read();
  assert.deepEqual([list.rows.length, files.asked[0].scope], [2, {project_id: "p", parent_id: "r", kind: "submitted"}]);
  const people = readerApp(() => ({rows: [{place: "1", name: null, state: "queued"}, {place: "2", name: null, state: "queued"}], has_more: false})), receivers = receiverList(people, request, "answer/1");
  await receivers.read();
  assert.deepEqual([receivers.rows.length, people.asked[0].scope.answer_id, people.asked[0].path.endsWith("/requests/r/recipients?answer=answer%2F1&limit=50")], [2, "answer/1", true]);
});

test("the list and the tickets go through the edge of today, with the filter of the Mac app", () => {
  const list = requestList(readerApp(() => null), () => ({project: "p", status: "answered", text: "ä b"}), () => {});
  assert.equal(passesEdge(list.path), true, list.path);
  assert.equal(passesEdge(`/v1/tickets?limit=50&filter=${ownTickets}&facets=none`), true);
  assert.deepEqual(JSON.parse(Buffer.from(ownTickets, "base64url").toString()).view, {group_by: "status", order_by: "manual", planned_assignee: "human", status_filter: "all", surface: "tickets", tag_filter: "all"});
});

/* The rules for these reads in Fleet `stacks/checklist/web-active.caddy.tmpl` (change 86). testing/edge.js gets them when that change is live. */
const page = "(?:limit=(?:[1-9]|[1-4][0-9]|50)|cursor=[A-Za-z0-9_-]+)", one = "^/v1/projects/p1_([0-9a-f]{2})+/requests/(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+";
const newRules = [`${one}[?]more=1$`, `${one}/answers[?]${page}(&${page})?$`, `${one}/files[?](?:${page}&){0,2}kind=(submitted|earlier_request|earlier_review)(?:&${page}){0,2}$`, `${one}/recipients[?](?:${page}&){0,2}answer=[^&;]+(?:&${page}){0,2}$`].map(rule => new RegExp(rule));

test("one request and its three lists fit the new rules of the edge, on the first and on a later page", async () => {
  const request = {project: "p", id: "first question"}, paths = [new RequestRead(readerApp(() => null)).path(request)];
  for (const make of [app => answerList(app, request), app => fileList(app, request, "earlier_review"), app => receiverList(app, request, "0b9f3c1e-7a52-4a1f-9a55-2f0c7d1e8b11")]) {
    const app = readerApp(path => ({rows: [], forms: [], has_more: !path.includes("cursor"), next_cursor: "a-B_9"})), list = make(app);
    await list.read();
    await list.more();
    paths.push(...app.asked.map(({path}) => path));
  }
  assert.equal(paths.length, 7);
  assert.deepEqual(paths.map(path => newRules.findIndex(rule => rule.test(path))), [0, 1, 1, 2, 2, 3, 3], paths.join("\n"));
});

test("folder choice and relink_file show only when the Mac host supports them, with zero host paths", async () => {
  const folderField = {id: "dir", label: "Assets folder", kind: "directory", required: true, multiple: false, allow_custom: false, options: [], explains_file: false};
  const fileField = {id: "doc", label: "Key file", kind: "file", required: true, multiple: false, allow_custom: false, options: [], explains_file: false};
  const basePane = (host, itemsByField) => ({
    host,
    summary: {title: "Send files"},
    detail: {fields: [fileField, folderField], command: null},
    before: new Map(),
    opened: new Set(),
    commands: {isBusy: false},
    draft: {isReady: true, mark: () => null, text: () => "", chosen: () => [], files: id => itemsByField[id] ?? {seen: 0, items: []}},
    asked: [],
    askFile(kind, id, at) { this.asked.push({kind, id, at}); },
  });
  const buttonsOf = node => node.querySelectorAll("button");

  // Browser mode (no relink_file capability): directory keeps fallback text and has no Choose button.
  const browserPane = basePane(new PageHost({}), {});
  const browserTree = formPart(browserPane);
  assert.match(browserTree.textContent, /This needs a folder\. An uploaded copy cannot hold one\./);
  assert.equal(buttonsOf(browserTree).some(b => b.dataset?.key === "field:dir:choose"), false);

  // Mac desktop mode (relink_file capability): directory gets Choose folder button, local items show stays on this Mac + relink.
  const {asked, host} = scripted(["request_selection", "choose_file", "relink_file", "remove_file"]);
  const appPane = basePane(host, {
    doc: {seen: 2, items: [{name: "deploy.pub", size: "1024", state: "added", local: true, kind: "file"}]},
    dir: {seen: 1, items: [{name: "sprites", size: "4096", state: "added", local: true, kind: "directory"}]},
  });
  const appTree = formPart(appPane);
  const rendered = appTree.textContent;
  assert.doesNotMatch(rendered, /An uploaded copy cannot hold one/);
  assert.match(rendered, /stays on this Mac/);
  const keys = buttonsOf(appTree).map(b => [b.dataset?.key, b.textContent]);
  assert.deepEqual(keys, [
    ["field:doc:relink_file:0", "Find the file again…"],
    ["field:doc:remove_file:0", "Remove"],
    ["field:doc:choose", "Choose file…"],
    ["field:dir:relink_file:0", "Find the folder again…"],
    ["field:dir:remove_file:0", "Remove"],
    ["field:dir:choose", "Choose folder on this Mac…"],
  ]);
  const reply = host.ask("relink_file", {presentation: "p1", field_id: "dir", files_seen: 1, file: 0});
  assert.deepEqual(asked.at(-1).fields, {presentation: "p1", field_id: "dir", files_seen: "1", file: "0"});
  asked.at(-1).done({});
  await reply;
});
