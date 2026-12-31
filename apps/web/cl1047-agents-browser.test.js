import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {fill, openPage, press, project, skip, submit} from "./testing/owner-browser.js";
import {validateCapabilities, validateMachine} from "./agents-enrollment.js";

const scope = {project_id: project, task_id: "ticket-one"};
const target = {issuer_id: "machine-2", fingerprint: "a".repeat(64), purpose: "machine_attestation"};
function binding(i, binding_scope = "gemini_container") {
  return {id: "workspace-" + i, project_id: project, root_ref: "root-" + i, root_fingerprint: "b".repeat(64),
    binding_scope, permission: "write", capabilities: ["task_create", "task_edit"]};
}
const proposal = machine => ({purpose: "machine_enroll", target, machine});
const agent = "sess-unlinked";
const status = {project_id: project, task: {id: scope.task_id, project_id: project, revision: 1, status_category: "active"}};

async function clickKey(tab, selector) {
  await tab.until(selector, query => {
    const item = document.querySelector(query);
    item?.click();
    return Boolean(item);
  }, selector);
}

async function stubReceipts(tab) {
  await tab.run(() => {
    if (window.stubReceipts) return;
    window.stubReceipts = true;
    const real = window.fetch;
    window.fetch = (url, init) => String(url).includes("/received?")
      ? Promise.resolve(Response.json({data: {schema_version: 1, project_id: null, parent_id: null,
        rows: [], has_more: false, next_cursor: null}})) : real(url, init);
  });
}

async function select(tab, id = agent) {
  await stubReceipts(tab);
  await clickKey(tab, '.agent-row[data-key*="' + id + '"]');
  await tab.until("current conversation", () => document.querySelector('#detail [data-key="session:send"]'));
}

function message() {
  return {project_id: project, message_id: "20000000-0000-4000-8000-000000000002", delivery_status: "queued",
    deliveries: [{id: "30000000-0000-4000-8000-000000000003", recipient_session_id: agent, state: "queued"}]};
}

for (const chrome of [undefined, "app"]) {
  test(`${chrome ?? "web"} opens a verified agent message directly from the roster`, {skip}, async t => {
    const {tab, media, sent} = await openPage(t, "agents", chrome);
    media.command = message;
    await stubReceipts(tab);
    await tab.send("Emulation.setDeviceMetricsOverride", {width: 320, height: 660, mobile: false, deviceScaleFactor: 1});
    const shortcut = '.agent-message[data-key*="sess-unlinked"]';
    await tab.until("Message", selector => document.querySelector(selector)?.offsetHeight >= 44, shortcut);
    await clickKey(tab, shortcut);
    assert.ok(await tab.run(() => document.activeElement.name === "body" && document.querySelector("dialog").innerText.includes("Unlinked Worker")));
    assert.deepEqual(sent, []);
    await submit(tab, {body: "How is it going?"});
    assert.deepEqual(sent[0].args.recipient, {kind: "session", session_id: agent});
    assert.equal(sent[0].args.task_id, undefined);
    assert.deepEqual(tab.problems, []);
  });
}

test("Read-only desktop lists work without offering to send", {skip}, async t => {
  const {tab, sent} = await openPage(t, "agents", "app", {actions: []});
  await tab.until("agents", () => document.querySelector(".agent-row"));
  assert.equal(await tab.run(() => !!document.querySelector(".agent-message")), false);
  assert.deepEqual(sent, []);
});

test("Chromium sends to a selected Gemini conversation without an open ticket and refuses a switched recipient", {skip}, async t => {
  const {tab, media, sent} = await openPage(t, "agents");
  media.command = message;
  await select(tab);
  assert.match(await tab.run(() => document.querySelector(".session-head").innerText), /Gemini/);
  await clickKey(tab, '[data-key="session:send"]');
  await submit(tab, {body: "Please check."});
  assert.deepEqual(sent[0].args.recipient, {kind: "session", session_id: agent});
  assert.equal(sent[0].args.task_id, undefined);
  await clickKey(tab, '[data-key="session:send"]');
  await select(tab, "sess-orch");
  await fill(tab, {body: "For the first session only"});
  await tab.until("recipient warning", () => document.querySelector("dialog[open] [role=alert]").innerText.includes("conversation changed"));
  assert.equal(sent.length, 1);
});

test("Unsent ticket messages stay with the specific agent and ticket until confirmed", {skip}, async t => {
  const {tab, sent, media} = await openPage(t, "agents");
  media.readOwner = () => status;
  media.command = message;
  await select(tab);
  const scoped = '[data-key="agent-note:ticket-one"]';
  await clickKey(tab, scoped);
  await tab.send("Input.insertText", {text: "Ticket only"});
  await press(tab, "Close");
  await clickKey(tab, '[data-key="session:send"]');
  assert.equal(await tab.run(() => document.querySelector("dialog[open] textarea").value), "");
  await press(tab, "Close");
  await clickKey(tab, scoped);
  assert.equal(await tab.run(() => document.querySelector("dialog[open] textarea").value), "Ticket only");
  assert.deepEqual(sent, []);
  await submit(tab, {});
  await clickKey(tab, scoped);
  assert.equal(await tab.run(() => document.querySelector("dialog[open] textarea").value), "");
  assert.equal(sent.length, 1);
});

test("Chromium refuses a closed ticket before admission and replays only the original lost receipt after closure", {skip}, async t => {
  const {tab, sent, media} = await openPage(t, "agents");
  const context = structuredClone(status);
  context.task.status_category = "done";
  media.readOwner = () => context;
  media.command = () => sent.length === 1 ? {} : message();
  await select(tab);
  await clickKey(tab, '[data-key="agent-note:ticket-one"]');
  await tab.until("direct note", () => Boolean(document.querySelector("dialog[open] [name=body]")));
  await fill(tab, {body: "Ready?"});
  await tab.until("closed", () => document.querySelector("dialog[open] [role=alert]")?.innerText.includes("closed"));
  assert.equal(sent.length, 0);
  context.task.status_category = "active";
  await fill(tab, {body: "Reopened"});
  await tab.until("unconfirmed", () => document.querySelector('dialog[open] [type="submit"]').textContent === "Retry exact request");
  context.task.status_category = "done";
  await submit(tab, {});
  assert.deepEqual(sent[0], sent[1]);
  assert.equal(sent[0].args.task_id, scope.task_id);
});

test("Chromium resolves the computer issuer from the selected session and refreshes quiet agents on activation", {skip}, async t => {
  const {tab, sent} = await openPage(t, "agents");
  // AnswerServer matches the work view first, even for a plain request. Serve the stored plain answer here.
  const stored = JSON.parse(readFileSync(new URL("../macos/Tests/Shared/page-answers.json", import.meta.url)));
  await tab.run(data => {
    const real = window.fetch;
    window.fetch = (url, init) => String(url).startsWith("/v1/agents?project_id=")
      ? Promise.resolve(Response.json({data})) : real(url, init);
  }, stored.answers["browser_workspace_people agents?project_id={project}&limit=50"].data);
  await select(tab, "sess-recent");
  await clickKey(tab, '[data-key="session:details"]');
  await press(tab, "Grant full access…");
  await press(tab, "Grant full access");
  await tab.until("grant receipt", () => !document.querySelector("dialog[open]"));
  assert.equal(sent[0].url, "/v1/auth/issuers/machine-reported-905/grants");
  assert.deepEqual(sent[0].args, {capabilities: ["full"], all_projects: true});
  await tab.run(() => {
    const real = window.fetch;
    window.roster = [];
    window.fetch = (url, init) => {
      if (String(url).includes("agents/roster")) window.roster.push(String(url));
      return real(url, init);
    };
  });
  await clickKey(tab, '[data-key="scope:quiet"]');
  await tab.until("quiet agents", () => window.roster.some(path => path.includes("include_quiet=true")));
  await tab.run(() => { window.roster = []; window.dispatchEvent(new Event("focus")); });
  await tab.until("refreshed", () => window.roster.some(path => path.includes("include_quiet=true")));
});

test("Chromium prepares a selected continuation, independent review and Triage instruction without dispatch", {skip}, async t => {
  const {tab, sent, media} = await openPage(t, "agents");
  const gate = {id: "r", gate: "review", manifest_id: "package", state: "queued", revision: 2};
  const queries = {task_context: {...status, open_review_requests: [gate]},
    policy_get: {policy: {allowed_providers: ["gemini"], roles: {implementer: {providers: ["gemini"]}, reviewer: {providers: ["gemini"]}}}},
    review_prepare: {provider: "gemini", task: status.task, review_request: gate, instruction: "Review independently."},
    triage_overview: {project_id: project, triage: {id: "triage-main"}}};
  media.readOwner = name => queries[name];
  await select(tab);
  for (const [label, text] of [["Prepare continuation", "task_context"], ["Prepare independent review", "Review independently."],
    ["Prepare Triage instruction", "triage_overview"]]) {
    if (label.includes("Triage")) await select(tab, "sess-orch");
    await press(tab, "Conversation actions…");
    if (!label.includes("Triage")) await press(tab, label);
    if (label.includes("independent")) await press(tab, "Prepare instruction");
    await tab.until(text, word => document.querySelector("dialog[open] pre")?.innerText.includes(word), text);
    await press(tab, "Close");
  }
  queries.triage_overview = {project_id: "other-project", triage: {id: "triage-main"}};
  await press(tab, "Conversation actions…");
  await tab.until("foreign triage refused", () => document.querySelector("dialog[open] [role=alert]")?.innerText.includes("Triage changed"));
  await press(tab, "Close");
  assert.equal(sent.length, 0);
});

async function devices(tab) {
  await press(tab, "Settings");
  await press(tab, "Devices and access");
}

test("Chromium refuses overflow, duplicate bindings and unsupported dispatch before confirming all 32 Gemini grants", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await devices(tab);
  await press(tab, "Approve container");
  const rows = Array.from({length: 32}, (_, i) => binding(i));
  const send = workspaces => fill(tab, {proposal: JSON.stringify(proposal({providers: ["gemini"], workspaces}))});
  for (const [bad, warning] of [[[...rows, binding(32)], "32"], [[binding(0), binding(0)], "unique"],
    [[{...binding(1), capabilities: ["t3_thread_start"]}], "Unsupported"], [[{...binding(1), capabilities: ["made_up"]}], "Unsupported"]]) {
    await send(bad);
    await tab.until("refused", word => document.querySelector("dialog[open] [role=alert]").innerText.includes(word), warning);
  }
  await send(rows);
  await tab.until("exact target", () => document.querySelector("dialog[open]").innerText.includes("machine-2"));
  assert.equal(sent.length, 0);
  await press(tab, "Approve enrollment");
  await tab.until("receipt", () => document.querySelector("dialog[open] .owner-result"));
  assert.deepEqual(sent[0].args, proposal({providers: ["gemini"], workspaces: rows}));
});

test("Chromium confirms CLI proposals and pairs a verified Mac only within its approved desktop project", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await devices(tab);
  await press(tab, "Approve CLI machine");
  const cli = proposal({providers: ["codex"], workspaces: [binding(1, "codex_cli")]});
  await fill(tab, {proposal: JSON.stringify(cli)});
  await press(tab, "Approve enrollment");
  await tab.until("receipt", () => document.querySelector("dialog[open] .owner-result"));
  assert.deepEqual(sent[0].args, cli);
  await press(tab, "Close");
  const id = "11111111-2222-4333-8444-555555555555";
  const mac = proposal({providers: ["codex", "gemini"], host: {computer_id: id, platform: "macos", name: "Studio"},
    workspaces: ["codex_desktop", "gemini_mac"].map((scope, i) => ({...binding(i, scope), project_id: id, capabilities: ["full"]}))});
  const changed = structuredClone(mac.machine);
  changed.workspaces[1].project_id = "outside";
  assert.throws(() => validateMachine(changed, "mac"), /same approved workspace/);
  await tab.run(proposal => {
    window.checklistDesktop = {capabilities: {capabilities: ["machine_pairing"]},
      request: () => ({verified: true, channel_verified: true, workspace_verified: true, proposal})};
  }, mac);
  await devices(tab);
  await press(tab, "Pair Mac host");
  await press(tab, "Approve enrollment");
  await tab.until("receipt", () => document.querySelector("dialog[open] .owner-result"));
  assert.deepEqual(sent[1].args, mac);
});

test("Explicit grants include the current worker reads and refuse native dispatch", () => {
  const reads = ["human_request_get", "work_wait_list", "triage_overview", "task_find_related", "integration_list"];
  assert.doesNotThrow(() => validateCapabilities(reads));
  for (const method of ["t3_thread_start", "codex_thread_start", "agent_message_send", "read", "write"]) {
    assert.throws(() => validateCapabilities([method]), /Unsupported capability/);
  }
  assert.throws(() => validateCapabilities(["read", "write"]), /Unsupported capability/);
});
