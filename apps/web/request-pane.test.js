import assert from "node:assert/strict";
import {test} from "node:test";
import {WebHost, useHost} from "./host.js";
import {projectSelector} from "./routes.js";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";

/*
 * Needs You request detail through the real App, DetailPane, owner writes and WebAssembly decoders: an
 * unconfirmed action keeps its exact Retry/Discard choice across refreshes that remove the request or its
 * eligibility.
 */
installDom();
const {App} = await import("./app.js");
const {ui} = await import("./layout.js");
const {core, skip} = await loadWebCore();

const project = "project";
const digest = "a".repeat(64);
const wrap = data => JSON.stringify({data});
const summary = {id: "ask", project_id: project, task_id: "ticket", revision: "1", form_revision: "1", kind: "request",
  target_id: null, round_id: null, title: "Question", status: "open", blocking: true, created_at: "2026-12-01T00:00:00Z"};
const ownerActions = ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"];
const textField = {id: "f", label: "Pick", kind: "text", required: true, multiple: false, allow_custom: false, options: []};
const requestBody = (extra = {}) => wrap({schema_version: 1, item: {summary, description: "Choose", target: null,
  fields: [textField], answers: [], ...extra}});
const jsonReply = (body, status = 200) => new Response(body, {status, headers: {"Content-Type": "application/json"}});
const cancelReceipt = id => Response.json({command_id: id, status: "succeeded", proof_kind: "browser_authelia_session",
  result: {project_id: project, request_id: "ask", state: "canceled", revision: "2", owner_snoozed: false}});
const requestKey = `request:${project}:ask`;

/** A real App with an open browser session; opens request `ask` by default, or Needs You when `inbox` is true. */
async function requestPane(t, answer, {inbox = false} = {}) {
  const posts = [];
  t.mock.method(globalThis, "fetch", async (path, init) => {
    if (path === "/v1/web/session") return Response.json({data: {csrf_token: `${"D".repeat(42)}A`}});
    if (path === "/v1/workspace/bootstrap") return Response.json({data: {projects: []}, events_covered: false, event_cursor: null});
    if (init?.method === "POST") posts.push({path, body: JSON.parse(init.body)});
    return answer(path, posts);
  });
  useHost(new WebHost());
  t.after(() => useHost(null));
  const app = new App(core, () => {});
  await app.session.bootstrap(new AbortController().signal, core.decodeBootstrap);
  app.state.projects = [{id: project, selector: projectSelector(project), name: "Project", tickets_readable: true,
    writable_actions: ownerActions}];
  if (inbox) {
    await app.go({surface: "inbox"});
    return {app, posts};
  }
  app.main.load = async () => true;
  app.detail.view = {kind: "request", project, id: "ask", title: "Question", row: {kind: "request"}};
  assert.equal(await app.detail.load("enter"), true);
  return {app, posts};
}

const shown = key => ui.detailBody.querySelector(`[data-key="${key}"]`);
const press = (key, event = "click") => shown(key).listeners.get(event)[0]({preventDefault() {}});

/** Cancel request `ask` from its detail; every command POST answers with `outcomes[n]`, then the request is gone. */
async function lostCancel(t, outcomes) {
  const pane = await requestPane(t, (path, posts) => {
    if (path.startsWith("/v1/commands/")) return outcomes[posts.length - 1](posts.at(-1).body);
    return posts.length ? jsonReply('{"error":{"code":"NOT_FOUND"}}', 404) : jsonReply(requestBody());
  });
  await press(`${requestKey}:cancel`);
  await press(`${requestKey}:cancel-confirm`);
  assert.equal(await pane.app.detail.load("passive"), true, "a missing request is settled, not retried");
  assert.match(ui.detailBody.textContent, /This item is no longer available\./);
  assert.match(ui.detailBody.textContent, /Previous cancel was not confirmed/);
  assert.equal(shown(`${requestKey}:manage:unresolved`).getAttribute("aria-label"), "Unconfirmed cancel");
  return pane;
}

test("a canceled request whose reply was lost settles its 404 and keeps the exact Retry or Discard", {skip}, async t => {
  const lost = () => Promise.reject(new TypeError("reply lost"));
  const {posts} = await lostCancel(t, [lost, body => cancelReceipt(body.command_id)]);
  assert.deepEqual(posts[0].body.args, {request_id: "ask", expected_revision: 1, form_revision: 1});
  await press(`${requestKey}:manage:retry`);
  assert.deepEqual(posts[1], posts[0], "Retry resends the exact command ID, method and arguments");
  assert.match(ui.detailBody.textContent, /This item is no longer available\.[\s\S]*Request canceled\./);
  assert.doesNotMatch(ui.detailBody.textContent, /not confirmed/);
  t.mock.restoreAll();

  const discarded = await lostCancel(t, [lost]);
  press(`${requestKey}:manage:discard`);
  assert.equal(discarded.app.writes.unresolved(`${requestKey}:manage`), null);
  assert.match(ui.detailBody.textContent, /This item is no longer available\./);
  assert.doesNotMatch(ui.detailBody.textContent, /not confirmed|Retry exact request/);
  assert.equal(discarded.posts.length, 1);
});

test("unconfirmed answer and snooze keep Retry when a refresh revokes grants, binds a target or adds a file", {skip}, async t => {
  let body = requestBody();
  const {app, posts} = await requestPane(t, path => path.startsWith("/v1/commands/")
    ? Promise.reject(new TypeError("reply lost")) : jsonReply(body));
  await press(`${requestKey}:snooze`);
  shown(`${requestKey}:answer-f`).listeners.get("input")[0]({currentTarget: {value: "Yes"}});
  await ui.detailBody.querySelector("form").listeners.get("submit")[0]({preventDefault() {}});
  assert.deepEqual(posts.map(post => post.path), ["/v1/commands/human_request_snooze", "/v1/commands/human_request_answer"]);
  const [snooze, answer] = posts.map(post => post.body);
  const variants = [
    () => { app.state.projects[0].writable_actions = []; },
    () => { app.state.projects[0].writable_actions = ownerActions; body = requestBody({target: {manifest_id: "m", attachment_id: null, sha256: digest}}); },
    () => { body = requestBody({fields: [textField, {...textField, id: "file", kind: "file"}]}); },
  ];
  for (const change of variants) {
    change();
    assert.equal(await app.detail.load("passive"), true);
    assert.equal(shown(`${requestKey}:manage:unresolved`).getAttribute("aria-label"), "Unconfirmed snooze");
    assert.equal(shown(`${requestKey}:answer:unresolved`).getAttribute("aria-label"), "Unconfirmed answer");
    await press(`${requestKey}:manage:retry`);
    await press(`${requestKey}:answer:retry`);
    assert.deepEqual(posts.slice(-2).map(post => post.body), [snooze, answer], "each Retry resends its exact command");
  }
  press(`${requestKey}:manage:discard`);
  press(`${requestKey}:answer:discard`);
  assert.doesNotMatch(ui.detailBody.textContent, /not confirmed/);
});

const takeRow = {...summary, id: "take", task_id: null, kind: "media", target_id: "target", round_id: "round",
  title: "Fishing idle", blocking: false};
const inboxBody = (rows, counts = {}) => wrap({schema_version: 1, project_id: counts.project ?? null, parent_id: null, has_more: false, next_cursor: null,
  rows, open_count: String(counts.open ?? rows.length), snoozed_count: String(counts.snoozed ?? 0),
  answered_count: String(counts.answered ?? 0)});

test("a pending take lists in Media review and opens there", {skip}, async t => {
  const reads = [];
  t.mock.method(globalThis, "fetch", async path => {
    reads.push(path);
    if (!path.startsWith("/v1/workspace")) return jsonReply('{"error":{"code":"NOT_FOUND"}}', 404);
    return jsonReply(inboxBody(path.includes("owner_inbox_kind=media") ? [takeRow] : [], {project: path.includes("project_id=") ? project : null}));
  });
  useHost(new WebHost());
  t.after(() => useHost(null));
  const app = new App(core, () => {});
  app.state.projects = [{id: project, selector: projectSelector(project), name: "Project", tickets_readable: true, writable_actions: []}];
  await app.go({surface: "inbox"});
  assert.match(ui.list.textContent, /Nothing needs you/);
  await app.go({surface: "project", project, tab: "media"});
  assert.equal(ui.mainHeading.textContent, "Project · Media review");
  assert.match(ui.list.textContent, /Fishing idle/);
  assert.equal(ui.status.textContent, "1 review · 1 item");
  const before = reads.length;
  await app.select(takeRow, {dataset: {key: "take"}});
  assert.match(ui.detailBody.textContent, /Decide in the Checklist Mac app/);
  assert.equal(reads.length, before, "the media detail needs no request read");
});

const customChoice = {id: "route", label: "Choose route", kind: "choice", required: true, multiple: false, allow_custom: true,
  options: [{id: "opt_a", label: "Option A"}, {id: "opt_b", label: "Option B"}]};
const approvalField = {id: "approve", label: "Approve change", kind: "approval", required: true, multiple: false, allow_custom: false, options: []};

test("answering a single-select custom request clears Open Needs You selection and refreshes the queue", {skip}, async t => {
  let answered = false;
  const {app, posts} = await requestPane(t, (path, sent) => {
    if (path === "/v1/commands/human_request_answer") {
      answered = true;
      return Response.json({command_id: sent.at(-1).body.command_id, status: "succeeded", proof_kind: "browser_authelia_session",
        result: {project_id: project, request_id: "ask", state: "answered", revision: "2", owner_snoozed: false}});
    }
    if (path.startsWith("/v1/workspace")) return jsonReply(inboxBody(answered ? [] : [summary], {answered: answered ? 1 : 0}));
    return jsonReply(requestBody({fields: [customChoice, approvalField]}));
  }, {inbox: true});
  await app.select(summary, {dataset: {key: `request:["${project}","ask"]`}});
  shown(`${requestKey}:answer-route-opt_a`).listeners.get("change")[0]({currentTarget: {checked: true}});
  shown(`${requestKey}:answer-route:custom`).listeners.get("input")[0]({currentTarget: {value: "Pick the cleanest option"}});
  assert.equal(shown(`${requestKey}:answer-route-opt_a`).checked, false);
  shown(`${requestKey}:answer-approve-approved`).listeners.get("change")[0]({currentTarget: {checked: true}});
  await ui.detailBody.querySelector("form").listeners.get("submit")[0]({preventDefault() {}});
  assert.deepEqual(posts[0].body.args.answers, [
    {question_id: "route", option_ids: [], custom_text: "Pick the cleanest option"},
    {question_id: "approve", result: "approved"},
  ]);
  assert.equal(app.detail.view, null);
  assert.equal(app.state.selected, null);
  assert.equal(ui.shell.dataset.view, "list");
  assert.match(ui.list.textContent, /Nothing needs you/);
  assert.match(ui.detailBody.textContent, /Select a ticket, request or agent/);
});

test("snoozing or passive resolution clears Open selection while pending Not checked stays open", {skip}, async t => {
  let status = "open";
  const {app} = await requestPane(t, (path, sent) => {
    if (path === "/v1/commands/human_request_answer") {
      return Response.json({command_id: sent.at(-1).body.command_id, status: "succeeded", proof_kind: "browser_authelia_session",
        result: {project_id: project, request_id: "ask", state: "pending", revision: "2", owner_snoozed: false}});
    }
    if (path === "/v1/commands/human_request_snooze") {
      status = "snoozed";
      return Response.json({command_id: sent.at(-1).body.command_id, status: "succeeded", proof_kind: "browser_authelia_session",
        result: {project_id: project, request_id: "ask", state: "pending", revision: "3", owner_snoozed: true}});
    }
    if (path.startsWith("/v1/workspace")) return jsonReply(inboxBody(status === "open" ? [summary] : [], {snoozed: status === "snoozed" ? 1 : 0}));
    return jsonReply(requestBody({summary: {...summary, status}, fields: [approvalField]}));
  }, {inbox: true});
  await app.select(summary, {dataset: {key: `request:["${project}","ask"]`}});
  shown(`${requestKey}:answer-approve-not_checked`).listeners.get("change")[0]({currentTarget: {checked: true}});
  shown(`${requestKey}:answer-explanation`).listeners.get("input")[0]({currentTarget: {value: "Will check tomorrow"}});
  await ui.detailBody.querySelector("form").listeners.get("submit")[0]({preventDefault() {}});
  assert.equal(app.detail.view?.id, "ask", "pending Not checked keeps the request open");
  assert.deepEqual(app.writes.form(`${requestKey}:answer`).draft, {});
  await press(`${requestKey}:snooze`);
  assert.equal(app.detail.view, null, "snoozing clears the Open selection");
  assert.equal(app.state.selected, null);

  status = "open";
  await app.go({surface: "inbox"});
  await app.select(summary, {dataset: {key: `request:["${project}","ask"]`}});
  status = "answered";
  assert.equal(await app.detail.load("passive"), true);
  assert.equal(app.detail.view, null, "passive refresh clears selection once another client resolves it");
  assert.equal(app.state.selected, null);
});
