import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, project, skip, submit} from "./testing/owner-browser.js";

const scope = {project_id: project, task_id: "ticket-one"};
const gate = {id: "review-id", manifest_id: "package", gate: "review", revision: 7, state: "queued"};
const policy = {allowed_providers: ["gemini", "codex"], roles: {reviewer: {providers: ["gemini"]}, implementer: {providers: ["codex"]}}};
const session = {project_id: project, id: "worker", role: "worker", provider: "gemini", installation: "enrolled",
  state: "connected", authorization_generation: "2", revision: 8};
const address = {task_id: scope.task_id, session_id: session.id, installation: session.installation,
  authorization_generation: session.authorization_generation, expected_revision: session.revision};

async function setup(t, desktop) {
  const result = await openPage(t, "tickets", desktop);
  const {tab, media} = result;
  for (const selector of ['button[data-key^="triage:"]', 'button.ticket[data-key*="ticket-one"]', '#detail [data-segment="work"]']) {
    await tab.until(selector, query => {
      const item = document.querySelector(query);
      item?.click();
      return Boolean(item);
    }, selector);
  }
  const task = {id: scope.task_id, project_id: project, revision: 1, acceptance_revision: 3,
    active_attempt_id: "attempt", acceptance: [{id: "one", text: "Check layout", required_proof: ["test"]}]};
  const attempt = {...scope, id: "attempt", phase: "implementation", state: "active", revision: 5};
  const context = {task, project_id: project, direction_cursor: "directions", open_review_requests: [{...gate}],
    collections: {attempts: [attempt]}};
  const queries = {task_context: context, policy_get: {policy}, session_list: {sessions: [{...session}]},
    work_health_get: {request_id: "check", revision: 1, state: "pending_check", current_target: {session_id: "handler"}},
    review_prepare: {task, review_request: gate, instruction: "Open a fresh enrolled Gemini conversation.", provider: "gemini"},
    delivery_host_status: {...scope, ...address, revision: 8, provider: session.provider, readiness: "unknown", proof_level: "native",
      missing_capability: "current_host_readiness", last_host_observation: {status: "relayed"}}};
  media.readOwner = name => queries[name];
  return {...result, queries, context, attempt};
}

async function start(tab, label, method) {
  await press(tab, "Work and review actions…");
  await press(tab, label);
  await tab.until("loaded " + method, name => Boolean(document.querySelector('dialog form[data-owner="' + name + '"] fieldset:not(:disabled)')), method);
}

test("Chromium desktop scopes active policy acknowledgment, health response and recovery to current revisions", {skip}, async t => {
  const {tab, sent, context} = await setup(t, "app");
  context.task.pending_policy_revision = 11;
  await start(tab, "Acknowledge workflow change", "policy_acknowledge");
  await submit(tab, {reason: "Checkpoint saved"});
  assert.deepEqual(sent.at(-1).args, {task_id: "ticket-one", attempt_id: "attempt", expected_revision: 1,
    expected_attempt_revision: 5, policy_revision: 11, reason: "Checkpoint saved"});
  await start(tab, "Respond to health check", "work_health_respond");
  await fill(tab, {known_wait: "Build running"});
  await tab.until("agent reply", () => document.querySelector("dialog pre")?.textContent.includes("work_health_respond"));
  assert.match(await tab.run(() => document.querySelector("dialog pre").textContent), /"request_id":"check"/);
  assert.equal(sent.length, 1);
  await press(tab, "Close");
  await start(tab, "Recover my claim", "work_claim_recover");
  await submit(tab, {original_command_id: "11111111-2222-4333-8444-555555555555"});
  assert.equal(sent.at(-1).args.expected_attempt_revision, 5);
  await start(tab, "Check stopped handler", "work_recover");
  await submit(tab, {reason: "Both checks complete", observation_refs: '["native"]', file_state_refs: '["clean"]'});
  assert.equal(sent.at(-1).args.expected_attempt_revision, 5);
  assert.equal(sent.at(-1).args.attempt_id, "attempt");
  assert.deepEqual(tab.problems, []);
});

test("Chromium edits proof on a criterion and binds an independent verdict to the claimed request", {skip}, async t => {
  const {tab, sent, attempt} = await setup(t);
  await start(tab, "Edit review requirements", "task_edit");
  await submit(tab, {"0_owner": true});
  assert.deepEqual(sent.at(-1).args.patch.acceptance, [{id: "one", text: "Check layout", required_proof: ["test", "owner"]}]);
  await press(tab, "Work and review actions…");
  await press(tab, "Record independent verdict");
  await tab.until("wrong phase", () => document.querySelector("dialog [role=alert]")?.textContent.includes("different phase"));
  await press(tab, "Close");
  Object.assign(attempt, {phase: "review", gate: gate.gate, manifest_id: gate.manifest_id, review_request_id: gate.id});
  await start(tab, "Record independent verdict", "review_record");
  await submit(tab, {verdict: "reject", reason: "Overflow", final_report: "Tested 320px",
    findings: '[{"client_ref":"one","description":"Overflow","severity":"blocking","evidence_refs":[]}]'});
  const args = sent.at(-1).args;
  assert.equal(args.gate, "review");
  assert.equal(args.target_manifest_id, gate.manifest_id);
  assert.equal(args.review_request_id, gate.id);
  assert.equal(args.direction_cursor, "directions");
  assert.equal(args.findings[0].description, "Overflow");
  assert.equal(sent.length, 2);
});

test("Chromium submits current parsed tests, measures and all playtest roles, then a recorded decision", {skip}, async t => {
  const {tab, sent} = await setup(t);
  const file = artifact_id => ({artifact_id, sha256: "a".repeat(64)});
  const bundle = {build: {...file("build"), version: "1", platform: "linux", build_id: "build1"},
    log: file("log"), scenario: file("scenario"), screenshots: [file("screen")], state_files: [file("state")]};
  const measures = [{name: "Time", unit: "ms", before: 10, after: 5, limit: 8}];
  const report = '<test-run result="Passed"><test-case name="save" result="Passed"/></test-run>';
  await start(tab, "Submit current evidence", "work_submit");
  await tab.run(text => {
    const report = document.querySelector("dialog textarea[name=test_report]");
    report.value = text;
    report.dispatchEvent(new Event("input"));
  }, report);
  await tab.until("test preview", () => document.querySelector(".test-results-counts")?.textContent.includes("1 passed"));
  await submit(tab, {evidence_manifest: '{"kind":"artifact"}', final_report: "Tested",
    acceptance_evidence: '[{"item":0,"evidence_refs":[{"kind":"check","name":"NUnit XML"}]}]',
    measures: JSON.stringify(measures), playtest_bundle: JSON.stringify(bundle)});
  const manifest = sent.at(-1).args.evidence_manifest;
  assert.deepEqual(manifest.playtest_bundle, bundle);
  assert.deepEqual(manifest.measures, measures);
  assert.equal(manifest.checks[0].result, "passed");
  await start(tab, "Submit recorded decision", "work_submit");
  await submit(tab, {decision: "Use blue", final_report: "Approved", acceptance_evidence: '[{"item":0,"observation":"owner"}]'});
  assert.deepEqual(sent.at(-1).args.evidence_manifest, {kind: "decision", decision: {text: "Use blue"}});
});

test("Chromium prepares eligible Gemini review and Codex instructions and retries the exact blocked gate", {skip}, async t => {
  const {tab, sent, context} = await setup(t);
  for (const [label, method, provider] of [["Prepare independent review", "review_prepare", "gemini"], ["Prepare continuation", "continuation", "codex"]]) {
    await start(tab, label, method);
    assert.deepEqual(await tab.run(() => [...document.querySelectorAll("dialog [name=provider] option")].map(o => o.value)), [provider]);
    await fill(tab, {provider});
    await tab.until("copyable prompt", () => document.querySelector("dialog pre") && document.querySelector("dialog").innerText.includes("Copy instruction"));
    assert.doesNotMatch(await tab.run(() => document.querySelector("dialog").innerText), /Open T3|Start in T3|directions/);
    await press(tab, "Close");
  }
  assert.equal(sent.length, 0);
  context.open_review_requests[0].state = "blocked";
  await start(tab, "Retry independent review", "review_request");
  await submit(tab, {reason: "Environment restored"});
  assert.equal(sent[0].args.supersedes_request_id, gate.id);
});

test("Chromium reads host diagnostics and confirms each exact connection generation before access changes", {skip}, async t => {
  const {tab, sent, queries} = await setup(t);
  await start(tab, "Check delivery readiness", "delivery_host_status");
  await fill(tab, {});
  await tab.until("host status", () => document.querySelector("dialog pre")?.textContent.includes("relayed"));
  await press(tab, "Close");
  for (const [label, method] of [["Disconnect session", "connection_revoke"], ["Allow reconnection", "connection_allow"]]) {
    await start(tab, "Manage session access", "session_list");
    await press(tab, "Check access");
    await press(tab, label);
    await tab.until("confirmed", () => !document.querySelector("dialog[open]"));
    assert.equal(sent.at(-1).url, "/v1/commands/" + method);
    assert.deepEqual(sent.at(-1).args, address);
    Object.assign(queries.session_list.sessions[0], {state: "revoked", owner_revoked: true});
  }
});

test("Chromium joins paged verdicts, findings and reviewed evidence only within this ticket", {skip}, async t => {
  const {tab, media, context} = await setup(t);
  let pages = 0;
  media.readOwner = () => ++pages === 1 ? {...context, next_history_cursor: "next", collections: {
    reviews: [{...scope, id: "v1", gate: "review", manifest_id: "m1", reason: "Clipping", final_report: "Chrome check", verdict: "reject"}],
  }} : {...context, collections: {
    findings: [{...scope, id: "f1", first_review_id: "v1", severity: "major", description: "Button clipped", state: "open"},
      {...scope, task_id: "different", id: "f2", first_review_id: "v1", description: "Foreign"}],
    manifests: [{...scope, id: "m1", digest: "a".repeat(64), evidence: {checks: [{name: "Layout"}], direction_cursor: "hidden"}}],
  }};
  await press(tab, "Review history…");
  await tab.until("reviewed evidence", () => document.querySelector("dialog article details"));
  await tab.run(() => document.querySelector("dialog article details").open = true);
  const text = await tab.run(() => document.querySelector("dialog article").innerText);
  for (const label of ["reject", "Clipping", "Chrome check", "Button clipped", "Layout"]) assert.ok(text.includes(label));
  assert.doesNotMatch(text, /Foreign|direction_cursor|hidden/);
  assert.equal(pages, 2);
});

test("Chromium opens only the chosen provider after an explicit press and copies the prepared text", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await tab.run(() => {
    window.calls = [];
    window.checklistDesktop = {capabilities: {capabilities: ["open_provider"]},
      request: async (method, params) => { window.calls.push([method, params]); return {opened: true}; }};
    Object.defineProperty(navigator, "clipboard", {value: {writeText: async text => { window.copied = text; }}});
  });
  await press(tab, "Codex draft…");
  await press(tab, "Prepare draft");
  await press(tab, "Copy instruction");
  assert.deepEqual(await tab.run(() => window.calls), []);
  assert.match(await tab.run(() => window.copied), /ticket-one/);
  await press(tab, "Open Codex");
  assert.deepEqual(await tab.run(() => window.calls), [["open_provider", {provider: "codex"}]]);
  assert.equal(sent.length, 0);
});

test("Chromium proposes Gemini routing with current roles and leaves application separate", {skip}, async t => {
  const {tab, queries, sent} = await setup(t);
  queries.policy_get = {policy: {...policy, agent_rule_changes: "owner_only", roles: {...policy.roles,
    coordinator: {providers: ["gemini", "codex"], preferred_provider: "codex"}}}};
  await start(tab, "Propose project routing", "policy_propose");
  await fill(tab, {route: "coordinator/gemini"});
  await tab.until("receipt", () => document.querySelector(".owner-result"));
  assert.equal(sent.length, 1);
  assert.equal(sent[0].url, "/v1/commands/policy_propose");
  assert.equal(sent[0].args.expected_revision, 3);
  assert.equal(sent[0].args.policy.roles.coordinator.preferred_provider, "gemini");
  assert.equal(sent[0].args.policy.agent_rule_changes, undefined);
  assert.deepEqual(sent[0].args.policy.roles.reviewer, policy.roles.reviewer);
});
