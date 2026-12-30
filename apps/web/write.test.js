import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {join} from "node:path";
import {test} from "node:test";
import {pathToFileURL} from "node:url";
import {WebHost, useHost} from "./host.js";
import {BrowserSession, ReadRefused} from "./read.js";
import {projectSelector} from "./routes.js";
import {packageDirectory} from "./testing/web-core.js";

/** Element stand-in for the text-only renderers: children, attributes, dataset, value and listeners. */
class Element {
  children = [];
  attrs = {};
  dataset = {};
  handlers = {};
  value = "";
  #text = "";
  constructor(tag) { this.tag = tag; }
  set className(value) { this.attrs.class = value; }
  get className() { return this.attrs.class ?? ""; }
  set textContent(value) { this.#text = String(value); this.children = []; }
  get textContent() { return this.#text + this.children.map(child => child.textContent).join(""); }
  setAttribute(name, value) { this.attrs[name] = value; }
  addEventListener(name, handler) { this.handlers[name] = handler; }
  append(...nodes) { this.children.push(...nodes); }
  all() { return this.children.flatMap(child => [child, ...child.all()]); }
  find(test) { return this.all().find(test) ?? null; }
}
globalThis.document = {createElement: tag => new Element(tag)};
const {OwnerWrites, commandId, composer, failure, receiptText, requestArgs, unresolvedNotice} = await import("./write-view.js");
const {browserActions, commandFor, rulesOf} = await import("./needs-you-model.js");

const directory = packageDirectory();
assert.ok(directory, "run apps/web/build.sh first to produce the Milestone 4 WebAssembly package");
const core = await import(pathToFileURL(join(directory, "checklist_web_core.js")).href);
core.initSync({module: readFileSync(join(directory, "checklist_web_core_bg.wasm"))});

const project = "project-a";
const csrf = `${"C".repeat(42)}A`;
const allActions = ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"];
const signal = () => new AbortController().signal;

function requestReceipt(id, result = {}) {
  return {command_id: id, status: "succeeded", proof_kind: "browser_authelia_session",
    result: {project_id: project, request_id: "ask", state: "pending", revision: "5", owner_snoozed: true, ...result}};
}

function messageReceipt(id) {
  return {command_id: id, status: "succeeded", proof_kind: "browser_authelia_session",
    result: {project_id: project, message_id: "20000000-0000-4000-8000-000000000002", delivery_status: "queued",
      deliveries: [{id: "30000000-0000-4000-8000-000000000003", recipient_session_id: "s1", state: "queued"}]}};
}

/** An app with an open browser session over the real WASM core; `answer(body, call)` scripts the gateway. */
async function owner(t, answer) {
  const calls = [];
  const refusals = [];
  t.mock.method(globalThis, "fetch", async (path, init) => {
    if (path === "/v1/web/session") return Response.json({data: {csrf_token: csrf}});
    if (path === "/v1/workspace/bootstrap") return Response.json({data: {projects: []}, events_covered: false, event_cursor: null});
    const body = JSON.parse(init.body);
    calls.push({path, init, body});
    return answer(body, calls.length);
  });
  useHost(new WebHost());
  t.after(() => useHost(null));
  const session = new BrowserSession(() => { refusals.push("wipe"); });
  await session.bootstrap(signal(), core.decodeBootstrap);
  const app = {core, session, state: {projects: [{id: project, writable_actions: allActions}]},
    run: (lane, operation) => lane.run(s => session.protect(s, () => operation(s)))};
  return {writes: new OwnerWrites(app), calls, refusals, session};
}

const snoozeArgs = {request_id: "ask", expected_revision: 4, form_revision: 2, snoozed: true};
const failureBody = code => Response.json({error: {code}}, {status: code === "INVALID_INPUT" ? 422 : 409});
const capability = () => new Response('{"error":{"code":"CAPABILITY_FORBIDDEN"}}', {status: 403, headers: {"Content-Type": "application/json"}});

test("the rebuilt core keeps sorted writable actions and decodes only this command's scoped receipt", () => {
  const row = {id: project, selector: projectSelector(project), name: "A", tickets_readable: true};
  const other = {...row, id: "project-b", selector: projectSelector("project-b"), name: "B"};
  const wildcard = ["*", ...allActions];
  const decoded = JSON.parse(core.decodeProjects(JSON.stringify({data: {projects: [{...row, writable_actions: wildcard}, other]}})));
  assert.deepEqual(decoded.projects.map(item => item.writable_actions), [wildcard, []]);
  assert.throws(() => core.decodeProjects(JSON.stringify({data: {projects: [row, {...row}]}})), "duplicate project ids are refused");
  assert.throws(() => core.decodeProjects(JSON.stringify({data: {projects: [{...row, writable_actions: ["codex_thread_start"]}]}})));
  const id = commandId();
  const scope = method => JSON.stringify({project_id: project, method, command_id: id});
  assert.equal(JSON.parse(core.decodeCommandReceipt(JSON.stringify(requestReceipt(id)), scope("human_request_snooze"))).command_id, id);
  const created = {command_id: id, status: "succeeded", proof_kind: "browser_authelia_session", result: {id: "t1", project_id: project, title: "New"}};
  assert.equal(JSON.parse(core.decodeCommandReceipt(JSON.stringify(created), scope("task_create"))).command_id, id);
  assert.throws(() => core.decodeCommandReceipt(JSON.stringify(requestReceipt(id)), scope("message_send")));
  assert.throws(() => core.decodeCommandReceipt(JSON.stringify(requestReceipt(commandId())), scope("human_request_snooze")));
});

test("a confirmed write clears the draft and the next intent gets a new command ID", async t => {
  const {writes, calls} = await owner(t, body => Response.json(requestReceipt(body.command_id)));
  const state = writes.form("k");
  state.draft.reason = "keep until sent";
  const receipt = await writes.submit("k", "human_request_snooze", project, snoozeArgs, () => {});
  assert.equal(receipt.result.owner_snoozed, true);
  assert.deepEqual([state.tone, state.message, state.draft], ["done", "Request snoozed.", {}]);
  assert.deepEqual(calls[0].body, {project_id: project, args: snoozeArgs, command_id: calls[0].body.command_id});
  assert.equal(calls[0].path, "/v1/commands/human_request_snooze");
  assert.equal(calls[0].init.headers["X-Checklist-CSRF"], csrf);
  await writes.submit("k", "human_request_snooze", project, snoozeArgs, () => {});
  assert.notEqual(calls[1].body.command_id, calls[0].body.command_id);
});

test("temporary, network and unconfirmed outcomes keep the exact command for an explicit retry", async t => {
  const outcomes = [() => new Response(null, {status: 503}), () => Promise.reject(new TypeError("offline")),
    body => Response.json(requestReceipt(commandId())), () => new Response(null, {status: 429}),
    body => Response.json(requestReceipt(body.command_id))];
  const {writes, calls, refusals} = await owner(t, (body, count) => outcomes[count - 1](body));
  const state = writes.form("k");
  for (let attempt = 0; attempt < 4; attempt += 1) {
    assert.equal(await writes.submit("k", "human_request_snooze", project, snoozeArgs, () => {}), null);
    assert.deepEqual([state.retry, state.tone], [true, "warning"]);
    assert.match(state.message, /retry is safe/);
  }
  assert.ok(await writes.submit("k", "human_request_snooze", project, {...snoozeArgs}, () => {}));
  assert.equal(new Set(calls.map(call => call.body.command_id)).size, 1, "every attempt reused one command ID");
  assert.ok(calls.every(call => JSON.stringify(call.body.args) === JSON.stringify(snoozeArgs)));
  assert.deepEqual(refusals, []);
});

test("changed arguments are a new intent with a new command ID", async t => {
  const {writes, calls} = await owner(t, () => new Response(null, {status: 502}));
  await writes.submit("k", "human_request_snooze", project, snoozeArgs, () => {});
  await writes.submit("k", "human_request_snooze", project, {...snoozeArgs, snoozed: false}, () => {});
  assert.notEqual(calls[0].body.command_id, calls[1].body.command_id);
});

test("a scoped capability refusal keeps the session and the draft", async t => {
  const {writes, refusals, session} = await owner(t, capability);
  const state = writes.form("note");
  state.draft.body = "My draft";
  assert.equal(await writes.submit("note", "message_send", project, {task_id: "t", body: "My draft"}, () => {}), null);
  assert.deepEqual(refusals, []);
  assert.equal(session.active, true);
  assert.equal(state.draft.body, "My draft");
  assert.match(state.message, /not allowed/);
  assert.equal(state.retry, false);
});

test("a bare or other 403 and a 401 end the session at once", async t => {
  for (const response of [() => new Response(null, {status: 403}), () => Response.json({error: {code: "FORBIDDEN"}}, {status: 403}),
    () => new Response(null, {status: 401})]) {
    const {writes, refusals, session} = await owner(t, response);
    assert.equal(await writes.submit("k", "human_request_cancel", project, snoozeArgs, () => {}), null);
    assert.deepEqual(refusals, ["wipe"]);
    assert.equal(session.active, false);
    assert.equal(session.csrfToken, null);
    t.mock.restoreAll();
  }
});

test("coded refusals explain the problem, keep the session and the draft, and drop the intent", async t => {
  const {writes, calls, refusals} = await owner(t, (body, count) => failureBody(count === 1 ? "REQUEST_CHANGED" : "INVALID_INPUT"));
  const state = writes.form("k");
  state.draft.explanation = "draft";
  await writes.submit("k", "human_request_answer", project, {request_id: "ask"}, () => {});
  assert.match(state.message, /changed since you opened it/);
  await writes.submit("k", "human_request_answer", project, {request_id: "ask"}, () => {});
  assert.match(state.message, /did not accept this input/);
  assert.notEqual(calls[0].body.command_id, calls[1].body.command_id);
  assert.deepEqual([refusals, state.draft.explanation, state.retry], [[], "draft", false]);
  assert.match(failure(new ReadRefused(413, null)).text, /too long/);
  assert.equal(failure(new ReadRefused(404, null)).text, "This item is no longer available.");
});

test("receipt text reports delivery honestly and never claims acknowledgment", () => {
  const delivered = messageReceipt("x").result;
  assert.equal(receiptText("message_send", delivered, {recipient: {}}), "Message queued for pickup. The agent has not acknowledged it yet.");
  assert.match(receiptText("message_send", {...delivered, delivery_status: "saved_for_pickup", deliveries: []}, {}), /waits for pickup/);
  assert.equal(receiptText("message_send", delivered, {task_id: "t"}), "Note saved to the ticket history.");
  assert.equal(receiptText("human_request_answer", {state: "answered"}, {}), "Answer sent.");
  assert.equal(receiptText("human_request_cancel", {state: "canceled"}, {}), "Request canceled.");
  assert.equal(receiptText("human_request_snooze", {owner_snoozed: false}, {}), "Request is back in Needs You.");
});

const field = (id, kind, extra = {}) => ({id, label: `Q ${id}`, kind, required: true, multiple: false, allow_custom: false, options: [], explains_file: false, ...extra});
const options = [{id: "a", label: "Alpha"}, {id: "b", label: "Beta"}];
function request(fields, extra = {}) {
  return {summary: {id: "ask", project_id: project, status: "open", revision: "7", form_revision: "3", blocking: true, task_id: "ticket",
    kind: "request", target_id: null, round_id: null, title: "Question", created_at: "2026-12-26T09:00:00Z", purpose: "question", withheld: []},
    description: "", fields, answers: [], target: null, protected: false, actions: ["answer", "partial", "clarification", "cannot_do", "snooze", "cancel"],
    files: [], file_totals: {submitted: "0", earlier_request: "0", earlier_review: "0"}, forms: [], answer_total: "0", withheld: [], ...extra};
}
const byKey = (nodes, key) => nodes.filter(Boolean).flatMap(node => [node, ...node.all()]).find(node => node.dataset.key === key);

test("shared request rules and commandFor follow the native human_request_answer contract", () => {
  const detail = request([field("t", "text"), field("c", "choice", {multiple: true, allow_custom: true, options}),
    field("ap", "approval"), field("opt", "check", {required: false})]);
  assert.deepEqual(rulesOf(core, detail, {}).missing.map(item => item.field_id), ["t", "c", "ap"]);
  const draft = {text: {t: "Yes", c: " more "}, selections: {c: ["a", "b"], ap: ["not_checked"]}, files: {}, explanation: "", inspected: []};
  assert.equal(rulesOf(core, detail, draft).actions.answer, "note");
  const ready = rulesOf(core, detail, {...draft, explanation: " checked later "});
  assert.equal(ready.actions.answer, null);
  assert.deepEqual(commandFor("answer", detail, ready.answers, " checked later ").args, {
    request_id: "ask", expected_revision: 7, form_revision: 3, response: "answered", explanation: "checked later",
    answers: [{question_id: "t", text: "Yes"}, {question_id: "c", option_ids: ["a", "b"], custom_text: "more"},
      {question_id: "ap", result: "not_checked"}],
  });
  const canAll = action => allActions.includes(action);
  assert.equal(browserActions(detail, canAll).has("answer"), true);
  assert.equal(browserActions(request([field("f", "either")]), canAll).has("answer"), false);
  assert.equal(browserActions(request([field("t", "text")], {protected: true, actions: []}), canAll).size, 0);
  const notice = request([], {actions: ["snooze", "cancel"]});
  notice.summary.task_id = null;
  assert.deepEqual([...browserActions(notice, canAll)].sort(), ["cancel", "snooze"]);
  assert.equal(browserActions(notice, action => action === "human_request_answer").size, 0);
});

test("the composer refuses an empty body, sends trimmed text and keeps its draft on failure", async () => {
  const writes = new OwnerWrites({state: {projects: []}});
  const sent = [];
  const ctx = {key: "note:x", label: "Owner note", action: "Post note", writes, render: () => {}, send: async body => { sent.push(body); return null; }};
  const form = composer(ctx);
  await form.handlers.submit({preventDefault() {}});
  assert.match(writes.form("note:x").message, /Write something/);
  byKey([form], "note:x-body").handlers.input({currentTarget: {value: "  hello  "}});
  await form.handlers.submit({preventDefault() {}});
  assert.deepEqual(sent, ["hello"]);
  assert.equal(writes.form("note:x").draft.body, "  hello  ");
  assert.equal(composer(ctx).find(node => node.tag === "textarea").value, "  hello  ");
});

test("an agent message reports queued delivery from the decoded receipt", async t => {
  const {writes, calls} = await owner(t, body => Response.json(messageReceipt(body.command_id)));
  const args = {recipient: {kind: "session", session_id: "s1"}, body: "Please look"};
  const receipt = await writes.submit("m", "message_send", project, args, () => {});
  assert.equal(receipt.result.deliveries[0].state, "queued");
  assert.deepEqual(calls[0].body.args, args);
  assert.equal(writes.form("m").message, "Message queued for pickup. The agent has not acknowledged it yet.");
});

test("unresolvedNotice preserves exact Retry and explicit Discard for unconfirmed request commands", async t => {
  const outcomes = [() => Promise.reject(new TypeError("reply lost")), () => Promise.reject(new TypeError("reply lost")),
    body => Response.json(requestReceipt(body.command_id, {state: "answered"}))];
  const {writes, calls} = await owner(t, (body, count) => outcomes[count - 1](body));
  const manageKey = "request:project-a:ask:manage", answerKey = "request:project-a:ask:answer";
  const ctx = {writes, render: () => {}, retry: key => writes.retry(key, () => {})};
  await writes.submit(manageKey, "human_request_snooze", project, requestArgs({id: "ask", revision: "1", form_revision: "1"}, {snoozed: true}), () => {});
  const original = {command_id: calls[0].body.command_id, args: calls[0].body.args};
  const notice = unresolvedNotice(manageKey, ctx);
  assert.equal(notice.attrs["aria-label"], "Unconfirmed snooze");
  await byKey([notice], `${manageKey}:retry`).handlers.click();
  assert.deepEqual({command_id: calls[1].body.command_id, args: calls[1].body.args}, original);
  byKey([notice], `${manageKey}:discard`).handlers.click();
  assert.equal(writes.unresolved(manageKey), null);
  assert.equal(unresolvedNotice(manageKey, ctx), null);
  await writes.submit(answerKey, "human_request_answer", project, {request_id: "ask", expected_revision: 1, form_revision: 1, response: "answered", answers: [{question_id: "t", text: "Yes"}]}, () => {});
  assert.equal(calls[2].path, "/v1/commands/human_request_answer");
  assert.equal(writes.unresolved(answerKey), null);
});

test("the Home Screen manifest is fetched with the session cookie", () => {
  const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
  const links = html.match(/<link\b[^>]*\brel="manifest"[^>]*>/g);
  assert.equal(links?.length, 1);
  assert.match(links[0], /\bhref="\/manifest\.webmanifest"/);
  assert.match(links[0], /\bcrossorigin="use-credentials"/);
});

test("desktop composer warns on refused saves and clears only the submitted raw version", async t => {
  const old = globalThis.window;
  t.after(() => { globalThis.window = old; });
  let stored = "older", finish;
  const cleared = [];
  globalThis.window = {checklistDrafts: {
    set(key, text) {
      if (text.length > 16384) throw new Error("full");
      stored = text;
    },
    clear(key, text) { cleared.push(text); if (stored === text) stored = null; },
  }};
  const {writes, calls} = await owner(t, body => new Promise(resolve => {
    finish = () => resolve(Response.json(messageReceipt(body.command_id)));
  }));
  const key = "note:desktop";
  const ctx = {key, label: "Note", action: "Send", writes, render() {},
    send: body => writes.submit(key, "message_send", project, {task_id: "ticket", body}, ctx.render)};
  const form = composer(ctx);
  const warning = form.find(node => node.dataset.draftWarning);
  globalThis.document.querySelectorAll = () => [warning];
  t.after(() => { delete globalThis.document.querySelectorAll; });
  const input = form.find(node => node.tag === "textarea");
  const edit = value => input.handlers.input({currentTarget: {value}});
  await edit("x".repeat(16385));
  assert.equal(stored, "older");
  assert.match(warning.textContent, /not saved/);
  assert.match(composer(ctx).textContent, /not saved/);
  const raw = "   note with whitespace \n";
  for (const later of [null, "later edit"]) {
    await edit(raw);
    assert.equal(warning.hidden, true);
    const sending = form.handlers.submit({preventDefault() {}});
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(calls.at(-1).body.args.body, raw.trim());
    if (later) await edit(later);
    finish();
    await sending;
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(cleared.at(-1), raw);
    assert.equal(stored, later);
    assert.equal(writes.form(key).draft.body ?? null, later);
  }
});
