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

async function setup(t, desktop, missingProof = false) {
  const result = await openPage(t, "tickets", desktop);
  const {tab, media} = result;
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
  if (missingProof) delete task.acceptance;
  media.readOwner = name => queries[name];
  for (const selector of ['button[data-key^="triage:"]', 'button.ticket[data-key*="ticket-one"]', '#detail [data-segment="work"]']) {
    await tab.until(selector, query => {
      const item = document.querySelector(query);
      item?.click();
      return Boolean(item);
    }, selector);
  }
  const summary = await tab.until("loaded proof", expected => {
    const content = document.querySelector('[aria-label="Required proof"]')?.textContent;
    return content?.includes(expected) && content;
  }, missingProof ? "unavailable" : "Check layout");
  return {...result, queries, context, attempt, summary};
}

async function start(tab, label, method) {
  await press(tab, "Work and review actions…");
  await press(tab, label);
  await tab.until("loaded " + method, name => Boolean(document.querySelector('dialog[open] form[data-owner="' + name + '"] fieldset:not(:disabled) [name]:enabled')), method);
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
  await tab.until("agent reply", () => document.querySelector("dialog[open] pre")?.textContent.includes("work_health_respond"));
  assert.match(await tab.run(() => document.querySelector("dialog[open] pre").textContent), /"request_id":"check"/);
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

test("Chromium shows the same authoritative test proof on the reduced ticket detail and in the editor", {skip}, async t => {
  const {tab, sent, summary} = await setup(t);
  assert.equal(summary, "Check layout · test");
  await start(tab, "Edit review requirements", "task_edit");
  assert.equal(await tab.run(() => document.querySelector('dialog[open] [name="0_test"]').checked), true);
  await submit(tab, {"0_owner": true});
  assert.deepEqual(sent.at(-1).args.patch.acceptance, [{id: "one", text: "Check layout", required_proof: ["test", "owner"]}]);
});

test("Chromium never claims standard review without current acceptance criteria", {skip}, async t => {
  const {summary} = await setup(t, undefined, true);
  assert.doesNotMatch(summary, /Standard review/);
});

async function reviewer(t) {
  const result = await setup(t);
  Object.assign(result.attempt, {phase: "review", session_id: "independent", gate: gate.gate,
    manifest_id: gate.manifest_id, review_request_id: gate.id});
  result.context.open_review_requests[0].state = "active";
  await start(result.tab, "Prepare independent verdict", "review_record");
  return result;
}

const verdictInput = {reason: "Layout", final_report: "Tested 320px"};

async function prepared(tab) {
  await tab.until("copyable verdict", () => document.querySelector("dialog[open] pre")?.textContent.includes("review_record"));
  const prompt = await tab.run(() => document.querySelector("dialog[open] pre").textContent);
  assert.match(prompt, /non-contributor.*independent.*own claim token/);
  assert.doesNotMatch(prompt, /claim_token|direction_cursor|directions/);
  return JSON.parse(prompt.slice(prompt.indexOf("{")));
}

test("Chromium only prepares the exact independent reviewer's verdict and never posts it as owner", {skip}, async t => {
  const {tab, sent} = await reviewer(t);
  const findings = [{client_ref: "one", description: "Overflow", severity: "blocking", evidence_refs: []}];
  const resolutions = [{finding_id: "prior", disposition: "resolved", reason: "Fixed", evidence_refs: []}];
  const assessment = {target_manifest_id: gate.manifest_id, contract_sha256: "a".repeat(64), acceptance: [],
    project_requirements: [], instruction_coverage: [], additional_requirements: [], evidence_refs: [],
    all_applicable_project_requirements_assessed: true};
  await fill(tab, {...verdictInput, verdict: "pass"});
  await tab.until("assessment required", () => document.querySelector("dialog[open] [role=alert]")?.textContent.includes("complete assessment"));
  await fill(tab, {verdict: "reject", check: "Old check", findings: JSON.stringify(findings),
    finding_resolutions: JSON.stringify(resolutions), review_assessment: JSON.stringify(assessment)});
  assert.deepEqual(await prepared(tab), {project_id: project, expected_revision: 1, attempt_id: "attempt",
    gate: gate.gate, review_request_id: gate.id, target_manifest_id: gate.manifest_id, ...verdictInput,
    verdict: "reject", findings, finding_resolutions: resolutions, review_assessment: assessment});
  assert.equal(sent.length, 0);
});

test("Chromium refuses missing, owner and changed reviewer claims", {skip}, async t => {
  const {tab, sent, attempt, context} = await reviewer(t);
  attempt.session_id = "another";
  await fill(tab, {...verdictInput, verdict: "blocked"});
  await tab.until("changed", () => document.querySelector("dialog[open] [role=alert]")?.textContent.includes("claim changed"));
  await press(tab, "Close");
  attempt.session_id = null;
  for (const id of ["attempt", null]) {
    context.task.active_attempt_id = id;
    await press(tab, "Prepare verdict…");
    await tab.until("how to claim", () => document.querySelector("dialog[open] [role=alert]")?.textContent.includes("work_claim"));
    assert.equal(await tab.run(() => Boolean(document.querySelector("dialog[open] [name=verdict]"))), false);
    await press(tab, "Close");
  }
  assert.equal(sent.length, 0);
});

test("Chromium requires one UTF-8 check name of at most 200 bytes for not_run", {skip}, async t => {
  const {tab, sent} = await reviewer(t);
  await tab.run(() => {
    const select = document.querySelector("dialog[open] [name=verdict]");
    select.value = "not_run";
    select.dispatchEvent(new Event("change"));
  });
  assert.equal(await tab.run(() => document.querySelector("dialog[open] [name=check]").checkVisibility()), true);
  for (const check of ["   ", "é".repeat(101)]) {
    await fill(tab, {...verdictInput, check});
    await tab.until("check limit", () => document.querySelector("dialog[open] [role=alert]")?.textContent.includes("200 UTF-8 bytes"));
  }
  const check = "é".repeat(100);
  await fill(tab, {check});
  assert.equal((await prepared(tab)).check, check);
  assert.equal(sent.length, 0);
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
    const report = document.querySelector("dialog[open] textarea[name=test_report]");
    report.value = text;
    report.dispatchEvent(new Event("input"));
  }, report);
  await tab.until("test preview", () => document.querySelector(".test-results-counts")?.textContent.includes("1 passed"));
  const evidence = {evidence_manifest: '{"kind":"artifact"}',
    acceptance_evidence: '[{"item":0,"evidence_refs":[{"kind":"check","name":"NUnit XML"}]}]',
    measures: JSON.stringify(measures)};
  for (const field of ["screenshots", "state_files"]) {
    await fill(tab, {...evidence, playtest_bundle: JSON.stringify({...bundle, [field]: []})});
    await tab.until("empty playtest files", () => document.querySelector("dialog[open] [role=alert]")?.textContent.includes("state file and one screenshot"));
    assert.equal(sent.length, 0);
  }
  await fill(tab, {playtest_bundle: "", evidence_manifest: JSON.stringify({kind: "artifact", playtest_bundle: {...bundle, screenshots: []}})});
  await tab.until("embedded playtest", () => document.querySelector("dialog[open] [role=alert]")?.textContent.includes("state file and one screenshot"));
  assert.equal(sent.length, 0);
  await submit(tab, {...evidence, playtest_bundle: JSON.stringify(bundle)});
  assert.equal(Object.hasOwn(sent.at(-1).args, "final_report"), false);
  assert.equal(sent.at(-1).args.direction_cursor, "directions");
  const manifest = sent.at(-1).args.evidence_manifest;
  assert.deepEqual(manifest.playtest_bundle, bundle);
  assert.deepEqual(manifest.measures, measures);
  assert.equal(manifest.checks[0].result, "passed");
  await start(tab, "Submit recorded decision", "work_submit");
  await submit(tab, {decision: "Use blue", acceptance_evidence: '[{"item":0,"observation":"owner"}]'});
  assert.equal(Object.hasOwn(sent.at(-1).args, "final_report"), false);
  assert.equal(sent.at(-1).args.direction_cursor, "directions");
  assert.deepEqual(sent.at(-1).args.evidence_manifest, {kind: "decision", decision: {text: "Use blue"}});
});

test("Chromium prepares eligible Gemini review and Codex instructions and retries the exact blocked gate", {skip}, async t => {
  const {tab, sent, context} = await setup(t);
  for (const [label, method, provider] of [["Prepare independent review", "review_prepare", "gemini"], ["Prepare continuation", "continuation", "codex"]]) {
    await start(tab, label, method);
    assert.deepEqual(await tab.run(() => [...document.querySelectorAll("dialog [name=provider] option")].map(o => o.value)), [provider]);
    await fill(tab, {provider});
    await tab.until("copyable prompt", () => document.querySelector("dialog[open] pre") && document.querySelector("dialog[open]").innerText.includes("Copy instruction"));
    assert.doesNotMatch(await tab.run(() => document.querySelector("dialog[open]").innerText), /Open T3|Start in T3|directions/);
    await press(tab, "Close");
  }
  assert.equal(sent.length, 0);
  context.task.active_attempt_id = null;
  context.open_review_requests[0].state = "blocked";
  await start(tab, "Retry independent review", "review_request");
  assert.equal(await tab.run(() => Boolean(document.querySelector("dialog[open] [name=supplemental_evidence_refs]"))), false);
  await submit(tab, {reason: "Environment restored"});
  assert.equal(Object.hasOwn(sent[0].args, "supplemental_evidence_refs"), false);
  assert.equal(sent[0].args.supersedes_request_id, gate.id);
});

test("Chromium reads host diagnostics and confirms each exact connection generation before access changes", {skip}, async t => {
  const {tab, sent, queries} = await setup(t);
  await start(tab, "Check delivery readiness", "delivery_host_status");
  await fill(tab, {});
  await tab.until("host status", () => document.querySelector("dialog[open] pre")?.textContent.includes("relayed"));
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
  media.readOwner = (name, params) => {
    if (name !== "task_context" || params?.get("detail_level") !== "full") return context;
    if (++pages === 1) {
      return {...context, next_history_cursor: "next", collections: {
        reviews: [{...scope, id: "v1", gate: "review", manifest_id: "m1", reason: "Clipping", final_report: "Chrome check", verdict: "reject"}],
      }};
    }
    assert.equal(params.get("history_cursor"), "next");
    return {...context, collections: {
      findings: [{...scope, id: "f1", first_review_id: "v1", severity: "major", description: "Button clipped", state: "open"},
        {...scope, task_id: "different", id: "f2", first_review_id: "v1", description: "Foreign"}],
      manifests: [{...scope, id: "m1", digest: "a".repeat(64), evidence: {checks: [{name: "Layout"}], direction_cursor: "hidden"}}],
    }};
  };
  await press(tab, "Review history…");
  await tab.until("reviewed evidence", () => document.querySelector("dialog[open] article details"));
  await tab.run(() => document.querySelector("dialog[open] article details").open = true);
  const text = await tab.run(() => document.querySelector("dialog[open] article").innerText);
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
  await tab.until("receipt", () => document.querySelector("dialog[open] .owner-result"));
  assert.equal(sent.length, 1);
  assert.equal(sent[0].url, "/v1/commands/policy_propose");
  assert.equal(sent[0].args.expected_revision, 3);
  assert.equal(sent[0].args.policy.roles.coordinator.preferred_provider, "gemini");
  assert.equal(sent[0].args.policy.agent_rule_changes, undefined);
  assert.deepEqual(sent[0].args.policy.roles.reviewer, policy.roles.reviewer);
});

test("Chromium accepts structured requested evidence, rejects invalid refs and omits a blank field", {skip}, async t => {
  const {tab, sent, context} = await setup(t);
  context.task.active_attempt_id = null;
  context.open_review_requests[0].state = "evidence_requested";
  const reason = "New run";
  await start(tab, "Retry independent review", "review_request");
  for (const value of ["[", "[]", "{}", '["file"]', '[{"artifact_id":"x","sha256":"bad"}]']) {
    await fill(tab, {reason, supplemental_evidence_refs: value});
    await tab.until("invalid evidence", () => document.querySelector("dialog[open] [role=alert]")?.textContent.match(/JSON|evidence objects/));
    assert.equal(sent.length, 0);
  }
  const refs = [{artifact_id: "one", sha256: "c".repeat(64)}, {artifact_id: "two", sha256: "a".repeat(64)}];
  await submit(tab, {reason, supplemental_evidence_refs: JSON.stringify(refs)});
  assert.deepEqual(sent[0].args.supplemental_evidence_refs, refs);
  await start(tab, "Retry independent review", "review_request");
  await submit(tab, {reason, supplemental_evidence_refs: " "});
  assert.equal(Object.hasOwn(sent[1].args, "supplemental_evidence_refs"), false);
});

test("Chromium compares an open request to frozen review proof without sending a verdict", {skip}, async t => {
  const {tab, context, sent} = await setup(t);
  const prior = {...scope, gate: "review", id: "old", manifest_id: "before", verdict: "reject",
    created_at: "2026-10-03T11:00:00Z", checks: [{name: "Layout", result: "failed"}]};
  Object.assign(context.collections, {
    reviews: [prior, {...prior, id: "other", task_id: "sibling", checks: [{name: "Foreign"}]}],
    review_requests: [{...scope, ...gate, created_at: "2026-10-04T11:00:00Z"}],
    findings: [{...scope, id: "f", first_review_id: prior.id, manifest_id: "before", gate: "review",
      severity: "blocking", description: "Button clipped"}],
    manifests: ["before", "package"].map(id => ({...scope, id, acceptance_revision: 3, digest: id,
      evidence: {checks: [{name: "Layout", result: id === "before" ? "failed" : "passed"}],
        source_capture: {instruction_refs: [{path: "nested/AGENTS.md", sha256: (id === "before" ? "a" : "b").repeat(64)}]}}})),
  });
  await press(tab, "Review history…");
  const text = await tab.until("open comparison", () => document.querySelector("dialog[open] article")?.innerText);
  for (const phrase of ["Since last review", "reject · before → package", "open · blocking · Button clipped",
    "Instruction changed · nested/AGENTS.md", "Recheck · Layout · scope changed", "Submitted · failed → passed", "Independent · failed → unavailable", "Previous submission", "Current submission"]) assert.ok(text.includes(phrase), text);
  assert.doesNotMatch(text, /Foreign/);
  assert.equal(sent.length, 0);
});
