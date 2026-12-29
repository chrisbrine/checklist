import assert from "node:assert/strict";
import {test} from "node:test";
import {WebHost, useHost} from "./host.js";
import {projectSelector} from "./routes.js";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";

/*
 * Needs You through the real App, MainPane, NeedsYouPage, OwnerWrites and WebAssembly decoders:
 * unconfirmed actions keep exact Retry/Discard across refreshes, answers and snoozes update the queue,
 * and pending Media review takes stay in Media review.
 */
installDom();
const {App} = await import("./app.js");
const {ui} = await import("./layout.js");
const {setNeedsYouLoader} = await import("./list-page.js");
const {core, skip} = await loadWebCore();

const project = "project";
const digest = "a".repeat(64);
const wrap = data => JSON.stringify({data});
const summary = {id: "ask", project_id: project, task_id: "ticket", revision: "1", form_revision: "1", kind: "request",
  target_id: null, round_id: null, title: "Question", status: "open", blocking: true, created_at: "2026-12-01T00:00:00Z"};
const ownerActions = ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"];
const textField = {id: "f", label: "Pick", kind: "text", required: true, multiple: false, allow_custom: false, options: []};
const emptyTickets = wrap({schema_version: 1, tickets_page: {project_id: null, has_more: false, next_cursor: null,
  facets: {statuses: [], tags: [], epics: [], triages: []}, units: [], counts: {scoped: "0", matched: "0", categories: []}}});
const inboxBody = (rows, counts = {}) => wrap({schema_version: 1, project_id: counts.project ?? null, parent_id: null, has_more: false, next_cursor: null,
  rows, open_count: String(counts.open ?? rows.length), snoozed_count: String(counts.snoozed ?? 0), answered_count: String(counts.answered ?? 0)});
const requestBody = (extra = {}) => wrap({schema_version: 1, item: {summary, description: "Choose", target: null,
  fields: [textField], answers: [], protected: false, form_identity: digest, actions: ["answer", "partial", "clarification", "cannot_do", "snooze", "cancel"],
  withheld: [], task_title: "Ticket", command: null, files: [], file_totals: {submitted: "0", earlier_request: "0", earlier_review: "0"},
  forms: [], answer_total: "0", ...extra}});
const jsonReply = (body, status = 200) => new Response(body, {status, headers: {"Content-Type": "application/json"}});
const cancelReceipt = id => Response.json({command_id: id, status: "succeeded", proof_kind: "browser_authelia_session",
  result: {project_id: project, request_id: "ask", state: "canceled", revision: "2", owner_snoozed: false}});
const requestKey = `request:${project}:ask`;

async function setupApp(t, answer, writable = ownerActions) {
  const posts = [];
  t.mock.method(globalThis, "fetch", async (path, init) => {
    if (path === "/v1/web/session") return Response.json({data: {csrf_token: `${"D".repeat(42)}A`}});
    if (path === "/v1/workspace/bootstrap") return Response.json({data: {projects: []}, events_covered: false, event_cursor: null});
    if (path.startsWith("/v1/tickets")) return jsonReply(emptyTickets);
    if (init?.method === "POST") posts.push({path, body: JSON.parse(init.body)});
    return answer(path, posts);
  });
  useHost(new WebHost());
  t.after(() => useHost(null));
  const app = new App(core, () => {});
  t.after(() => app.main.clear());
  await app.session.bootstrap(new AbortController().signal, core.decodeBootstrap);
  app.state.projects = [{id: project, selector: projectSelector(project), name: "Project", tickets_readable: true, writable_actions: writable}];
  return {app, posts};
}

async function inboxApp(t, answer) {
  const {app, posts} = await setupApp(t, answer);
  await app.go({surface: "inbox"});
  await app.main.needsYou.open(`request:${JSON.stringify([project, "ask"])}`);
  return {app, page: app.main.needsYou, posts};
}

const shown = key => ui.detailBody.querySelector(`[data-key="${key}"]`);

test("a link from ticket details opens the named request even when it is off the first page", {skip}, async t => {
  const {openRequestInInbox} = await import("./detail-links.js");
  const {app} = await setupApp(t, path => path.startsWith("/v1/workspace?")
    ? jsonReply(inboxBody([], {project})) : jsonReply(requestBody()));
  await openRequestInInbox(app.detail, summary);
  assert.equal(app.state.surface, "inbox");
  assert.equal(app.main.needsYou.pane.detail.summary.id, "ask");
  assert.match(ui.detailBody.textContent, /Choose/);
});

test("a canceled request whose reply was lost settles its 404 and keeps the exact Retry or Discard", {skip}, async t => {
  const lost = () => Promise.reject(new TypeError("reply lost"));
  let outcomes = [lost, body => cancelReceipt(body.command_id)];
  const {page, posts} = await inboxApp(t, (path, sent) => {
    if (path.startsWith("/v1/commands/")) return outcomes[sent.length - 1](sent.at(-1).body);
    if (path.startsWith("/v1/workspace")) return jsonReply(inboxBody(sent.length ? [] : [summary]));
    return sent.length ? jsonReply('{"error":{"code":"NOT_FOUND"}}', 404) : jsonReply(requestBody());
  });
  await page.pane.commands.send("cancel");
  assert.deepEqual(posts[0].body.args, {request_id: "ask", expected_revision: 1, form_revision: 1});
  assert.equal(await page.load("passive"), true);
  assert.match(ui.detailBody.textContent, /This request is no longer available\./);
  assert.match(ui.detailBody.textContent, /Previous cancel was not confirmed/);
  await page.pane.commands.retry(`${requestKey}:manage`);
  assert.deepEqual(posts[1], posts[0], "Retry resends the exact command ID, method and arguments");
  assert.equal(page.app.writes.unresolved(`${requestKey}:manage`), null);
});

test("unconfirmed answer and snooze keep Retry when a refresh revokes grants, binds a target or adds a file", {skip}, async t => {
  let body = requestBody();
  const {app, page, posts} = await inboxApp(t, path => {
    if (path.startsWith("/v1/commands/")) return Promise.reject(new TypeError("reply lost"));
    if (path.startsWith("/v1/workspace")) return jsonReply(inboxBody([summary]));
    return jsonReply(body);
  });
  await page.pane.commands.send("snooze");
  page.pane.write("f", {text: "Yes"});
  await page.pane.commands.send("answer");
  assert.deepEqual(posts.map(post => post.path), ["/v1/commands/human_request_snooze", "/v1/commands/human_request_answer"]);
  const [snooze, answer] = posts.map(post => post.body);
  const variants = [
    () => { app.state.projects[0].writable_actions = []; },
    () => { app.state.projects[0].writable_actions = ownerActions; body = requestBody({protected: true, actions: [], target: {manifest_id: "m", attachment_id: null, sha256: digest}}); },
    () => { body = requestBody({fields: [textField, {...textField, id: "file", kind: "file"}]}); },
  ];
  for (const change of variants) {
    change();
    assert.equal(await page.load("passive"), true);
    assert.equal(shown(`${requestKey}:manage:unresolved`).getAttribute("aria-label"), "Unconfirmed snooze");
    assert.equal(shown(`${requestKey}:answer:unresolved`).getAttribute("aria-label"), "Unconfirmed answer");
    await page.pane.commands.retry(`${requestKey}:manage`);
    await page.pane.commands.retry(`${requestKey}:answer`);
    assert.deepEqual(posts.slice(-2).map(post => post.body), [snooze, answer], "each Retry resends its exact command");
  }
  app.writes.discard(`${requestKey}:manage`);
  app.writes.discard(`${requestKey}:answer`);
  page.draw();
  assert.doesNotMatch(ui.detailBody.textContent, /not confirmed/);
});

const takeRow = {...summary, id: "take", task_id: null, kind: "media", target_id: "target", round_id: "round", title: "Fishing idle", blocking: false};

test("a pending take lists in Media review and opens there", {skip}, async t => {
  const reads = [];
  const {app} = await setupApp(t, path => {
    reads.push(path);
    if (!path.startsWith("/v1/workspace")) return jsonReply('{"error":{"code":"NOT_FOUND"}}', 404);
    return jsonReply(inboxBody(path.includes("owner_inbox_kind=media") ? [takeRow] : [], {project: path.includes("project_id=") ? project : null}));
  }, []);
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
  const {page, posts} = await inboxApp(t, (path, sent) => {
    if (path === "/v1/commands/human_request_answer") {
      answered = true;
      return Response.json({command_id: sent.at(-1).body.command_id, status: "succeeded", proof_kind: "browser_authelia_session",
        result: {project_id: project, request_id: "ask", state: "answered", revision: "2", owner_snoozed: false}});
    }
    if (path.startsWith("/v1/workspace")) return jsonReply(inboxBody(answered ? [] : [summary], {answered: answered ? 1 : 0}));
    return jsonReply(requestBody({fields: [customChoice, approvalField]}));
  });
  page.pane.write("route", {chosen: ["opt_a"]});
  page.pane.write("route", {text: "Pick the cleanest option"});
  assert.deepEqual(page.pane.draft.chosen("route"), []);
  page.pane.write("approve", {chosen: ["approved"]});
  await page.pane.commands.send("answer");
  assert.deepEqual(posts[0].body.args.answers, [
    {question_id: "route", option_ids: [], custom_text: "Pick the cleanest option"},
    {question_id: "approve", result: "approved"},
  ]);
  assert.equal(page.pane.row, null);
  assert.equal(ui.shell.dataset.view, "list");
  assert.match(ui.list.textContent, /Nothing needs you/);
});

test("snoozing clears Open selection while pending Not checked stays open", {skip}, async t => {
  let status = "open";
  const {page} = await inboxApp(t, (path, sent) => {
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
  });
  page.pane.write("approve", {chosen: ["not_checked"]});
  page.pane.writeNote("Will check tomorrow");
  await page.pane.commands.send("answer");
  assert.equal(page.pane.row?.id, "ask", "pending Not checked keeps the request open");
  await page.pane.commands.send("snooze");
  assert.equal(page.pane.row, null, "snoozing clears the Open selection");
});

test("failed lazy Needs You chunk clears prior surface before await, routes to #failed/onFailed, and retries cleanly", {skip}, async t => {
  const {app} = await setupApp(t, path => {
    if (path.startsWith("/v1/workspace")) return jsonReply(inboxBody([]));
    return jsonReply(requestBody());
  });
  let deckClears = 0, failedErrors = [], rejectLoad, unhandled = 0;
  const onUnhandled = () => { unhandled += 1; };
  process.on("unhandledRejection", onUnhandled);
  t.after(() => { process.off("unhandledRejection", onUnhandled); setNeedsYouLoader(); });
  app.deck = {clear() { deckClears += 1; }, place() {}, wake() {}};
  app.onFailed = error => failedErrors.push(error);
  await app.go({surface: "all"});
  ui.list.append(document.createElement("div"));
  setNeedsYouLoader(() => new Promise((_, reject) => { rejectLoad = reject; }));
  const pending = app.go({surface: "inbox"});
  assert.ok(deckClears >= 1, "prior surface media cleared before dynamic import settles");
  assert.equal(ui.list.childNodes.length, 0, "prior surface DOM cleared before dynamic import settles");
  assert.equal(ui.mainHeading.textContent, "Needs You");
  assert.equal(app.main.page, null);
  rejectLoad(new TypeError("Failed to fetch dynamically imported module"));
  const result = await pending;
  assert.ok(result instanceof Error, "reread receives error instead of unhandled rejection");
  assert.equal(failedErrors.length, 1, "app.onFailed invoked for retry");
  assert.equal(unhandled, 0, "no unhandled promise rejections");
  assert.ok(ui.list.querySelector(".warning"), "warning banner shown on chunk load failure");
  assert.equal(app.main.needsYou, null);
  setNeedsYouLoader();
  await app.reread("enter");
  assert.ok(app.main.needsYou, "retry mounts Needs You after loader recovers");
});

test("overlapping mountNeedsYou calls enter once and navigating away cancels an in-flight chunk load", {skip}, async t => {
  const {app} = await setupApp(t, () => jsonReply(emptyTickets));
  t.after(() => setNeedsYouLoader());
  let constructed = 0, entered = 0, resolveFirst, resolveSecond;
  class StubNeedsYou {
    constructor() { constructed += 1; }
    enter() { entered += 1; return Promise.resolve(true); }
    applyGrants() { return Promise.resolve(true); }
    clear() {}
    paths() { return []; }
  }
  setNeedsYouLoader(() => new Promise(resolve => { resolveFirst = () => resolve({NeedsYouPage: StubNeedsYou}); }));
  const p1 = app.go({surface: "inbox"});
  const p2 = app.main.load("passive");
  const p3 = app.reread("enter");
  resolveFirst();
  await Promise.all([p1, p2, p3]);
  assert.equal(constructed, 1, "NeedsYouPage constructed exactly once");
  assert.equal(entered, 1, "NeedsYouPage.enter called exactly once across overlapping loads");

  app.main.clear();
  setNeedsYouLoader(() => new Promise(resolve => { resolveSecond = () => resolve({NeedsYouPage: StubNeedsYou}); }));
  const stale = app.go({surface: "inbox"});
  await app.go({surface: "all"});
  resolveSecond();
  await stale;
  assert.equal(constructed, 1, "navigating away cancels stale NeedsYouPage construction");
  assert.equal(app.main.needsYou, null);
});

test("failed ensureMedia on legacy media fallback routes through MainPane.#failed and app.onFailed", {skip}, async t => {
  const {app} = await setupApp(t, () => jsonReply(emptyTickets));
  const failedErrors = [];
  let unhandled = 0;
  const onUnhandled = () => { unhandled += 1; };
  process.on("unhandledRejection", onUnhandled);
  t.after(() => process.off("unhandledRejection", onUnhandled));
  app.rounds.isOld = true;
  app.onFailed = error => failedErrors.push(error);
  app.ensureMedia = () => Promise.reject(new TypeError("media chunk 503"));
  const result = await app.go({surface: "project", project, tab: "media"});
  assert.ok(result instanceof Error, "media fallback error routed through #failed");
  assert.equal(failedErrors.length, 1, "app.onFailed invoked on media chunk failure");
  assert.equal(unhandled, 0, "no unhandled rejection on media chunk failure");
  assert.ok(ui.list.querySelector(".warning"), "warning rendered on media chunk failure");
});
