import assert from "node:assert/strict";
import {existsSync, readFileSync, readdirSync, statSync} from "node:fs";
import {join, resolve} from "node:path";
import {test} from "node:test";
import {fileURLToPath, pathToFileURL} from "node:url";
import {WebHost, useHost} from "./host.js";
import {BrowserSession, ReadRefused} from "./read.js";
import {projectSelector} from "./routes.js";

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
const {OwnerWrites, commandId, composer, failure, receiptText, requestArgs} = await import("./write-view.js");
const {answerArgs, browserAnswerable, requestDetail} = await import("./inbox-view.js");

function packageDirectory() {
  if (process.env.CHECKLIST_WEB_PACKAGE) return process.env.CHECKLIST_WEB_PACKAGE;
  const root = join(resolve(fileURLToPath(new URL("../../server", import.meta.url)), process.env.CARGO_TARGET_DIR ?? "target"),
    "wasm32-unknown-unknown", "web-packages");
  const built = existsSync(root) ? readdirSync(root).filter(name => !name.startsWith(".")).map(name => join(root, name)) : [];
  return built.filter(path => existsSync(join(path, "write-view.js")))
    .sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0] ?? null;
}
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
  const decoded = JSON.parse(core.decodeProjects(JSON.stringify({data: {projects: [{...row, writable_actions: allActions}, other]}})));
  assert.deepEqual(decoded.projects.map(item => item.writable_actions), [allActions, []]);
  assert.throws(() => core.decodeProjects(JSON.stringify({data: {projects: [row, {...row}]}})), "duplicate project ids are refused");
  assert.throws(() => core.decodeProjects(JSON.stringify({data: {projects: [{...row, writable_actions: ["task_create"]}]}})));
  const id = commandId();
  const scope = method => JSON.stringify({project_id: project, method, command_id: id});
  assert.equal(JSON.parse(core.decodeCommandReceipt(JSON.stringify(requestReceipt(id)), scope("human_request_snooze"))).command_id, id);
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

const field = (id, kind, extra = {}) => ({id, label: `Q ${id}`, kind, required: true, multiple: false, allow_custom: false, options: [], ...extra});
const options = [{id: "a", label: "Alpha"}, {id: "b", label: "Beta"}];
function request(fields, extra = {}) {
  return {summary: {id: "ask", project_id: project, status: "open", revision: "7", form_revision: "3", blocking: true, task_id: "ticket",
    created_at: null}, description: "", fields, answers: [], target: null, ...extra};
}

test("answer arguments follow the native human_request_answer contract", () => {
  const detail = request([field("t", "text"), field("c", "choice", {multiple: true, allow_custom: true, options}),
    field("ap", "approval"), field("opt", "check", {required: false})]);
  assert.deepEqual(answerArgs(detail, {}).missing, ["Q t", "Q c", "Q ap"]);
  const draft = {t: "Yes", c: ["a", "b"], "c:custom": " more ", ap: "not_checked"};
  assert.deepEqual(answerArgs(detail, draft).missing, ["Explanation for Not checked"]);
  assert.deepEqual(answerArgs(detail, {...draft, explanation: " checked later "}).args, {
    request_id: "ask", expected_revision: 7, form_revision: 3, explanation: "checked later",
    answers: [{question_id: "t", text: "Yes"}, {question_id: "c", option_ids: ["a", "b"], custom_text: "more"},
      {question_id: "ap", result: "not_checked"}],
  });
  assert.ok(browserAnswerable(detail));
  assert.equal(browserAnswerable(request([field("f", "file")])), false);
  assert.equal(browserAnswerable(request([field("t", "text")], {target: {sha256: "a"}})), false);
  const notice = request([]);
  notice.summary.task_id = null;
  assert.equal(browserAnswerable(notice), false);
});

function context(granted, calls = []) {
  const writes = new OwnerWrites({state: {projects: [{id: project, writable_actions: granted}]}});
  return {writes, projectName: () => "Project", can: action => writes.allowed(project, action), render: () => calls.push("render"),
    answer: args => calls.push(["answer", args]), snooze: value => calls.push(["snooze", value]), cancel: reason => calls.push(["cancel", reason])};
}

const text = nodes => nodes.filter(Boolean).map(node => node.textContent).join("\n");
const byKey = (nodes, key) => nodes.filter(Boolean).flatMap(node => [node, ...node.all()]).find(node => node.dataset.key === key);

test("request detail shows only granted owner actions and the honest Mac notice", () => {
  assert.match(text(requestDetail(request([field("t", "text")]), context([]))), /Read-only\. This browser session cannot change/);
  const files = text(requestDetail(request([field("f", "either")]), context(allActions)));
  assert.match(files, /File uploads and protected approvals require the Mac app\./);
  assert.doesNotMatch(files, /Send answer/);
  assert.match(text(requestDetail(request([field("t", "text")], {target: {sha256: "a"}}), context(allActions))), /require the Mac app/);
  const snoozed = request([field("t", "text")]);
  snoozed.summary.status = "snoozed";
  const nodes = requestDetail(snoozed, context(["human_request_snooze"]));
  assert.match(text(nodes), /Unsnooze/);
  assert.doesNotMatch(text(nodes), /Send answer|Cancel request/);
  assert.doesNotMatch(text(requestDetail({...snoozed, summary: {...snoozed.summary, status: "answered"}}, context(allActions))), /Snooze|Send answer/);
  const notice = request([]);
  notice.summary.task_id = null;
  const noticeText = text(requestDetail(notice, context(allActions)));
  assert.match(noticeText, /Snooze/);
  assert.match(noticeText, /Cancel request/);
  assert.doesNotMatch(noticeText, /Send answer|require the Mac app/);
  assert.match(text(requestDetail(notice, context(["human_request_answer"]))), /Read-only/);
});

test("the answer form validates required questions before sending and submits typed answers", () => {
  const calls = [];
  const ctx = context(allActions, calls);
  const detail = request([field("t", "text"), field("c", "choice", {options})]);
  const key = "request:project-a:ask:answer";
  const form = requestDetail(detail, ctx).find(node => node?.tag === "form");
  form.handlers.submit({preventDefault() {}});
  assert.match(ctx.writes.form(key).message, /Answer the required questions first: Q t; Q c\./);
  const nodes = [form];
  const textArea = byKey(nodes, `${key}-t`);
  textArea.handlers.input({currentTarget: {value: "Ship it"}});
  byKey(nodes, `${key}-c-b`).handlers.change({currentTarget: {checked: true}});
  form.handlers.submit({preventDefault() {}});
  assert.deepEqual(calls.at(-1), ["answer", {request_id: "ask", expected_revision: 7, form_revision: 3,
    answers: [{question_id: "t", text: "Ship it"}, {question_id: "c", option_ids: ["b"]}]}]);
  assert.equal(byKey(nodes, `${key}-c-b`).attrs.type, "radio");
});

test("cancel needs an explicit second step and sends the optional reason", () => {
  const calls = [];
  const ctx = context(allActions, calls);
  const detail = request([field("t", "text")]);
  const key = "request:project-a:ask";
  byKey(requestDetail(detail, ctx), `${key}:cancel`).handlers.click();
  assert.equal(calls.filter(call => call[0] === "cancel").length, 0);
  const confirming = requestDetail(detail, ctx);
  byKey(confirming, `${key}-cancel-reason`).handlers.input({currentTarget: {value: " duplicate "}});
  byKey(confirming, `${key}:cancel-confirm`).handlers.click();
  assert.deepEqual(calls.at(-1), ["cancel", "duplicate"]);
  byKey(requestDetail(detail, ctx), `${key}:snooze`).handlers.click();
  assert.deepEqual(calls.at(-1), ["snooze", true]);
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

/** A request detail wired to real owner writes, as the detail pane wires it; `current()` is the latest read. */
function wiredContext(writes, current) {
  const key = "request:project-a:ask";
  const send = (form, method, args) => writes.submit(`${key}:${form}`, method, project, args, () => {});
  return {writes, projectName: () => "Project", can: () => true, render: () => {},
    retry: formKey => writes.retry(formKey, () => {}),
    answer: args => send("answer", "human_request_answer", args),
    snooze: snoozed => send("manage", "human_request_snooze", requestArgs(current().summary, {snoozed})),
    cancel: reason => send("manage", "human_request_cancel", requestArgs(current().summary, reason ? {reason} : {}))};
}

function revised(revision, status) {
  const detail = request([field("t", "text")]);
  detail.summary = {...detail.summary, revision: String(revision), form_revision: "1", status};
  return detail;
}

test("an unconfirmed snooze survives a passive refresh and resends its exact command until discarded", async t => {
  const {writes, calls} = await owner(t, () => Promise.reject(new TypeError("reply lost")));
  const key = "request:project-a:ask";
  let current = revised(1, "open");
  const ctx = wiredContext(writes, () => current);
  await byKey(requestDetail(current, ctx), `${key}:snooze`).handlers.click();
  const original = {command_id: calls[0].body.command_id, args: {request_id: "ask", expected_revision: 1, form_revision: 1, snoozed: true}};
  assert.deepEqual(calls[0].body.args, original.args);

  current = revised(2, "snoozed");
  const refreshed = requestDetail(current, ctx);
  assert.doesNotMatch(text(refreshed), /Unsnooze/, "the refresh does not flip the unresolved snooze");
  assert.equal(byKey(refreshed, `${key}:snooze`), undefined);
  assert.match(text(refreshed), /Previous snooze was not confirmed\. Retry the exact request to check its receipt, or discard/);
  assert.equal(byKey(refreshed, `${key}:manage:unresolved`).attrs["aria-label"], "Unconfirmed snooze");
  assert.deepEqual({command_id: writes.unresolved(`${key}:manage`).commandId, args: writes.unresolved(`${key}:manage`).args}, original);

  await byKey(refreshed, `${key}:manage:retry`).handlers.click();
  assert.deepEqual({command_id: calls[1].body.command_id, args: calls[1].body.args}, original, "the retry is the exact command");
  assert.equal(calls[1].path, "/v1/commands/human_request_snooze");

  byKey(requestDetail(current, ctx), `${key}:manage:discard`).handlers.click();
  assert.equal(writes.unresolved(`${key}:manage`), null);
  const fresh = requestDetail(current, ctx);
  assert.doesNotMatch(text(fresh), /not confirmed/);
  await byKey(fresh, `${key}:snooze`).handlers.click();
  assert.notEqual(calls[2].body.command_id, original.command_id, "only an explicit discard starts a new command");
  assert.deepEqual(calls[2].body.args, {request_id: "ask", expected_revision: 2, form_revision: 1, snoozed: false});
  assert.equal(calls.length, 3);
});

test("an unconfirmed answer replaces the answer form until its exact retry confirms the receipt", async t => {
  const outcomes = [() => new Response(null, {status: 503}), body => Response.json(requestReceipt(body.command_id, {state: "answered"}))];
  const {writes, calls} = await owner(t, (body, count) => outcomes[count - 1](body));
  const key = "request:project-a:ask:answer";
  const ctx = wiredContext(writes, () => revised(1, "open"));
  await ctx.answer({...requestArgs(revised(1, "open").summary), answers: [{question_id: "t", text: "Yes"}]});
  const closed = requestDetail(revised(2, "answered"), ctx);
  assert.match(text(closed), /Previous answer was not confirmed/, "the notice stays after the request closed");
  assert.equal(closed.find(node => node?.tag === "form"), undefined);
  assert.ok(await byKey(closed, `${key}:retry`).handlers.click());
  assert.equal(calls[1].body.command_id, calls[0].body.command_id);
  assert.deepEqual(calls[1].body.args, calls[0].body.args);
  assert.equal(writes.unresolved(key), null);
  assert.match(text(requestDetail(revised(2, "answered"), ctx)), /Answer sent\./);
});

test("single-select allow_custom clears radio on custom text, clears custom on radio, and updates validation live", () => {
  const calls = [];
  const ctx = context(allActions, calls);
  const detail = request([field("c", "choice", {allow_custom: true, options}), field("ap", "approval")]);
  const key = "request:project-a:ask:answer";
  const form = requestDetail(detail, ctx).find(node => node?.tag === "form");
  const radioA = byKey([form], `${key}-c-a`);
  const radioB = byKey([form], `${key}-c-b`);
  const custom = byKey([form], `${key}-c:custom`);
  radioA.handlers.change({currentTarget: {checked: true}});
  assert.deepEqual(ctx.writes.form(key).draft.c, ["a"]);
  custom.handlers.input({currentTarget: {value: "Do what you think is best"}});
  assert.deepEqual(ctx.writes.form(key).draft.c, []);
  assert.equal(radioA.checked, false);
  assert.equal(radioA.attrs.checked, undefined);
  form.handlers.submit({preventDefault() {}});
  assert.match(ctx.writes.form(key).message, /Answer the required questions first: Q ap\./);
  const rerendered = requestDetail(detail, ctx).find(node => node?.tag === "form");
  assert.equal(byKey([rerendered], `${key}-c-a`).attrs.checked, undefined);
  assert.equal(byKey([rerendered], `${key}-c:custom`).value, "Do what you think is best");
  byKey([rerendered], `${key}-ap-approved`).handlers.change({currentTarget: {checked: true}});
  assert.equal(ctx.writes.form(key).message, null);
  rerendered.handlers.submit({preventDefault() {}});
  assert.deepEqual(calls.at(-1), ["answer", {request_id: "ask", expected_revision: 7, form_revision: 3,
    answers: [{question_id: "c", option_ids: [], custom_text: "Do what you think is best"}, {question_id: "ap", result: "approved"}]}]);
  byKey([rerendered], `${key}-c-b`).handlers.change({currentTarget: {checked: true}});
  assert.deepEqual(ctx.writes.form(key).draft.c, ["b"]);
  assert.equal(ctx.writes.form(key).draft["c:custom"], "");
  assert.equal(byKey([rerendered], `${key}-c:custom`).value, "");
  assert.deepEqual(answerArgs(detail, {c: ["a"], "c:custom": "Override", ap: "approved"}).args.answers[0],
    {question_id: "c", option_ids: [], custom_text: "Override"});
  assert.equal(radioB.attrs.type, "radio");
});

test("the Home Screen manifest is fetched with the session cookie", () => {
  const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
  const links = html.match(/<link\b[^>]*\brel="manifest"[^>]*>/g);
  assert.equal(links?.length, 1);
  assert.match(links[0], /\bhref="\/manifest\.webmanifest"/);
  assert.match(links[0], /\bcrossorigin="use-credentials"/);
});
