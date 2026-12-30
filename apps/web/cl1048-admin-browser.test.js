import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, project, skip, submit} from "./testing/owner-browser.js";
import {projectSelector} from "./routes.js";

const projectPath = "/v1/projects/" + projectSelector(project);
const queue = "/v1/owner/workspace?surface=admission";
const orchestrator = "/v1/orchestrator";
const saved = "11111111-2222-4333-8444-555555555555";
const pending = "22222222-2222-4333-8444-555555555555";
const operation = "33333333-2222-4333-8444-555555555555";
const granted = {session_id: "worker", home_project_id: project, label: "Orchid", active: true};
const settings = {id: project, revision: 3, settings_revision: 2, policy_revision: 5,
  policy: {agent_rule_changes: "owner_only"},
  work_health_settings: {enabled: true, inactivity_minutes: 20, response_grace_minutes: 14},
  workspace_binding: {label: "Orchid workspace", machine_id: "Studio", revision: 9}};
const policy = {routing_preset: "shared", allowed_providers: ["codex", "claude"], agent_rule_changes: "owner_only",
  roles: Object.fromEntries(["coordinator", "implementer", "reviewer"].map(name => [name, {providers: ["codex", "claude"]}])),
  required_gates: ["review"], review_batch_policy: "complete_passing_independently", task_kind_overrides: [],
  lane_capacities: {build: 2}, release_set_holds: true};
const digest = "a".repeat(64);

function proposal({policy, mode}) {
  return {id: "proposal", project_id: project, project_revision: 3, policy_revision: 5, state: "proposed",
    mode, digest, policy, affected_tasks: [{title: "Upcoming work"}], active_rounds: [], submitted_rounds: [],
    denied_future_claims: [], warning: "Work may continue."};
}

async function admin(t, chrome) {
  const fixture = await openPage(t, "tickets", chrome);
  const {tab, media} = fixture;
  const worker = {id: "worker", project_id: project, provider: "codex", state: "connected", authorization_generation: "12"};
  media.readOwner = method => ({
    policy_get: {revision: 5, policy}, session_list: {sessions: [worker, {...worker, id: "ended", state: "ended"}]},
  })[method];
  media.command = (name, args) => {
    if (name === "checklist_orchestrator_set") return {designation: args.action === "designate" ? granted : null, revision: 2};
    if (name === "policy_propose") return proposal(args);
    return null;
  };
  await tab.run(routes => {
    window.responses = routes;
    window.reads = [];
    const next = window.fetch;
    window.fetch = (path, init) => {
      if (Object.hasOwn(responses, path)) {
        reads.push(path);
        return Promise.resolve(Response.json(responses[path]));
      }
      return next(path, init);
    };
  }, {[projectPath + "/settings"]: {data: settings}, [orchestrator]: {data: {revision: 0, designation: null}}});
  return {...fixture, worker};
}

async function seen(tab, text) {
  await tab.until(text, label => document.querySelector("dialog[open]")?.innerText.includes(label), text);
}

async function ready(tab, name) {
  await tab.until(name, field => Boolean(document.querySelector('dialog[open] [name="' + field + '"]:enabled')), name);
}

async function projectSetting(tab, name) {
  await press(tab, "Settings");
  await press(tab, "Project settings");
  await press(tab, name);
}

test("L31 Chromium reconciles installation and project receipts with GET only, and refresh clears the global banner", {skip}, async t => {
  const {tab, sent} = await admin(t);
  const commandPath = "/v1/commands/" + saved + "?project_id=" + project;
  const opPath = "/v1/operations/" + operation;
  await tab.run(routes => {
    Object.assign(responses, routes);
    window.dispatchEvent(new Event("focus"));
  }, {[queue]: {data: {surface: "admission", write_admission: "read_only", pending_count: 1,
    pending: [{command_id: pending, id: operation, method: "backup_create", state: "queued", project_id: null}],
    last_change: {command_id: saved, project_id: project, method: "task_edit"}}},
    [commandPath]: {command_id: saved, command_outcome: "succeeded", data: {body: "private result"}},
    [opPath]: {command_id: pending, operation_id: operation, command_outcome: "accepted"}});
  await tab.until("global banner", () => document.querySelector(".topbar")?.innerText.includes("Changes paused · 1 pending"));
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 360, height: 780, deviceScaleFactor: 1, mobile: true});
  assert.ok(await tab.run(() => {
    const box = document.querySelector(".queue-notice").getBoundingClientRect();
    return box.left >= 0 && box.right <= innerWidth && box.top >= document.querySelector("#tabs").getBoundingClientRect().bottom;
  }));
  await press(tab, "Recent changes");
  await press(tab, "task edit · Project " + project + " · saved");
  await seen(tab, "Current result · succeeded");
  assert.equal(await tab.run(() => document.body.innerText.includes("private result")), false);
  await press(tab, "backup create · Installation · queued");
  await seen(tab, "Current result · accepted");
  await tab.run((key, path) => {
    responses[path].command_id = "wrong";
    responses[key].data = {surface: "admission", write_admission: "writable", pending_count: 0, pending: []};
  }, queue, opPath);
  await press(tab, "backup create · Installation · queued");
  await seen(tab, "Receipt unavailable");
  await press(tab, "Refresh queue");
  await seen(tab, "Accepting changes · 0 pending");
  assert.equal(await tab.run(() => Boolean(document.querySelector('[aria-label="Change queue"]'))), false);
  assert.deepEqual(sent, []);
  assert.deepEqual(tab.problems, []);
});

test("L31 Chromium probes admission on an interrupted write without automatically repeating it", {skip}, async t => {
  const {tab, sent} = await admin(t);
  await projectSetting(tab, "Work health");
  await ready(tab, "inactivity_minutes");
  await tab.run((queue, operation, project) => {
    const fetchFromFixture = window.fetch;
    const waitPrefix = "/v1/operations/" + operation + "/wait";
    window.fetch = async (path, init) => {
      if (typeof path === "string" && path.startsWith(waitPrefix)) return new Response(null, {status: 503});
      const result = await fetchFromFixture(path, init);
      if (path !== "/v1/commands/project_settings_save") return result;
      const {command_id} = await result.json();
      responses[queue] = {data: {surface: "admission", write_admission: "writable", pending_count: 1,
        pending: [{id: operation, project_id: project, command_id, state: "running", method: "project_settings_save"}]}};
      return Response.json({command_id, status: "queued", proof_kind: "browser_authelia_session",
        result: {id: operation, state: "running", revision: 1}});
    };
  }, queue, operation, project);
  await fill(tab, {inactivity_minutes: "31"});
  await seen(tab, "Retry exact request");
  await tab.until("pending banner", () => document.querySelector(".queue-notice")?.innerText.includes("1 pending"));
  await press(tab, "Discard and close");
  await press(tab, "Recent changes");
  await seen(tab, "project settings save");
  assert.equal(sent.length, 1);
  assert.deepEqual(tab.problems, []);
});

test("L31 Chromium renders coded 409 terminal receipts and fails closed on unverified or 502 replies", {skip}, async t => {
  const {tab, sent} = await admin(t);
  const opPath = "/v1/operations/" + operation;
  await tab.run((queuePath, path, cmd, op) => {
    responses[queuePath] = {data: {surface: "admission", write_admission: "writable", pending_count: 1,
      pending: [{command_id: cmd, id: op, method: "backup_create", state: "running", project_id: null}]}};
    window.receiptReply = () => Response.json({command_id: cmd, operation_id: op, command_outcome: "rejected",
      error: {code: "BACKUP_INCOMPLETE", details: {}}}, {status: 409});
    const prev = window.fetch;
    window.fetch = (url, init) => url === path ? Promise.resolve(window.receiptReply()) : prev(url, init);
    window.dispatchEvent(new Event("focus"));
  }, queue, opPath, pending, operation);
  await tab.until("queue banner", () => document.querySelector(".topbar")?.innerText.includes("1 pending"));
  await press(tab, "Recent changes");
  await press(tab, "backup create · Installation · running");
  await seen(tab, "Current result · rejected");
  await seen(tab, "BACKUP_INCOMPLETE");
  assert.equal(await tab.run(() => document.querySelector("dialog[open]").innerText.includes("Receipt unavailable")), false);
  await tab.run(op => {
    window.receiptReply = () => Response.json({command_id: "wrong", operation_id: op, command_outcome: "rejected",
      error: {code: "BACKUP_INCOMPLETE"}}, {status: 409});
  }, operation);
  await press(tab, "backup create · Installation · running");
  await seen(tab, "Receipt unavailable");
  await tab.run(() => { window.receiptReply = () => new Response(null, {status: 502}); });
  await press(tab, "backup create · Installation · running");
  await seen(tab, "Receipt unavailable");
  assert.deepEqual(sent, []);
  assert.deepEqual(tab.problems, []);
});

test("L190 Chromium designates the current session at revision zero then reloads owner confirmation and revokes", {skip}, async t => {
  const {tab, sent} = await admin(t);
  await press(tab, "Settings");
  await press(tab, "Installation orchestrator");
  await seen(tab, "No installation orchestrator");
  await seen(tab, "original requesting session");
  await press(tab, "Choose a session");
  await fill(tab, {home: project});
  await ready(tab, "session_id");
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll('[name="session_id"] option')].map(o => o.value)), ["", "worker"]);
  await fill(tab, {session_id: "worker"});
  await seen(tab, "orchestrator designated");
  const head = {revision: 2, designation: {...granted, owner_confirmation: {source: "owner_answer", answer_text: "Approved Orchid"}}};
  await tab.run((path, data) => { responses[path] = {data}; }, orchestrator, head);
  await press(tab, "Reload");
  await seen(tab, "Approved Orchid");
  await press(tab, "Reload status");
  await press(tab, "Revoke orchestrator");
  await press(tab, "Revoke orchestrator");
  await seen(tab, "designation revoked");
  assert.deepEqual(sent.map(row => row.args), [{action: "designate", session_id: "worker", expected_revision: 0},
    {action: "revoke", expected_revision: 2}]);
  assert.ok(sent.every(row => !row.project_id && row.url === "/v1/commands/checklist_orchestrator_set"));
  assert.deepEqual(tab.problems, []);
});

test("L190 Chromium refuses a newly enrolled conversation under the selected name", {skip}, async t => {
  const {tab, sent, worker} = await admin(t, "app");
  await press(tab, "Settings");
  await press(tab, "Installation orchestrator");
  await press(tab, "Choose a session");
  await fill(tab, {home: project});
  await ready(tab, "session_id");
  worker.authorization_generation = "13";
  await fill(tab, {session_id: "worker"});
  await seen(tab, "This session changed");
  assert.equal(sent.length, 0);
});

test("L171 L187 Chromium shows session setup and workspace details without claiming browser folder verification", {skip}, async t => {
  const {tab, sent} = await admin(t);
  await tab.run(() => { responses["/v1/service"] = {data: {version: "9.8.7", private_detail: "should be omitted"}}; });
  await press(tab, "Settings");
  await press(tab, "Agent sessions and setup");
  await seen(tab, "Codex, Claude or Gemini");
  await seen(tab, "Only an acknowledgment");
  await seen(tab, "Appearance and updates");
  await seen(tab, "Service connected · 9.8.7");
  assert.equal(await tab.run(() => document.querySelector("dialog").innerText.includes("should be omitted")), false);
  await press(tab, "Close");
  await projectSetting(tab, "Workspace");
  await seen(tab, "Orchid workspace");
  await seen(tab, "Studio");
  await seen(tab, "Copy workspace binding instructions");
  assert.ok(await tab.run(() => document.querySelector("dialog [type=submit]").hidden));
  assert.equal(sent.length, 0);
});

test("L171 Chromium uses desktop verification only for the chosen project and respects canceled or missing proof", {skip}, async t => {
  const {tab, sent} = await admin(t);
  await tab.run(() => {
    window.choices = [];
    const results = [{cancelled: true}, {verified: false}, {verified: true, label: "Orchid local"}];
    window.checklistDesktop = {capabilities: {capabilities: ["verify_workspace"]}, async request(method, {place}) {
      choices.push([method, place]);
      return results.shift();
    }};
  });
  for (const message of ["No folder selected", "An enrolled machine must bind", "Verified workspace · Orchid local"]) {
    await projectSetting(tab, "Workspace");
    assert.ok(await tab.run(() => !document.querySelector("dialog[open] [type=submit]").hidden));
    await press(tab, "Choose workspace folder…");
    await seen(tab, message);
    await press(tab, "Close");
  }
  assert.deepEqual(await tab.run(() => choices), Array(3).fill(["place", "verify-folder:" + project]));
  assert.equal(sent.length, 0);
  assert.deepEqual(tab.problems, []);
});

test("L175 L176 L177 Chromium preserves unrelated policy and applies the digest from the checkpoint preview", {skip}, async t => {
  const {tab, sent} = await admin(t);
  await projectSetting(tab, "Workflow and routing");
  await ready(tab, "routing_preset");
  const overrides = [{kind: "bug", required_gates: ["review", "human_approval"]}];
  await fill(tab, {routing_preset: "codex_led", human_approval: true, batch: "hold_passing_for_batch", human: true,
    coordinator: "codex", coordinator_preferred: "codex", reviewer: "claude", reviewer_preferred: "claude",
    implementer: "gemini", gemini: true, mode: "checkpoint_active", task_kind_overrides: JSON.stringify(overrides)});
  await seen(tab, "Include active work at checkpoint");
  const submitted = sent[0].args.policy;
  assert.deepEqual(submitted.allowed_providers, ["codex", "claude", "gemini"]);
  assert.equal(submitted.roles.coordinator.preferred_provider, "codex");
  assert.deepEqual(submitted.roles.implementer.providers, ["gemini"]);
  assert.deepEqual(submitted.roles.reviewer.providers, ["claude"]);
  assert.deepEqual(submitted.required_gates, ["review", "human_approval"]);
  assert.deepEqual(submitted.task_kind_overrides, overrides);
  assert.equal(submitted.review_batch_policy, "hold_passing_for_batch");
  assert.equal(submitted.allow_human_decision_evidence, true);
  assert.equal(submitted.release_set_holds, true);
  assert.equal(submitted.agent_rule_changes, undefined);
  assert.deepEqual(submitted.lane_capacities, {build: 2});
  await press(tab, "Apply policy");
  await fill(tab, {reason: "Route new reviews"});
  await tab.until("result", () => Boolean(document.querySelector("dialog pre")));
  assert.deepEqual(sent.map(row => row.url), ["/v1/commands/policy_propose", "/v1/commands/policy_apply"]);
  assert.deepEqual(sent[1].args, {expected_revision: 3, proposal_id: "proposal", digest, reason: "Route new reviews"});
  assert.deepEqual(tab.problems, []);
});

test("L175 L177 Chromium denies inconsistent routing and a proposal from an older revision", {skip}, async t => {
  const {tab, media, sent} = await admin(t);
  media.command = (_, args) => ({...proposal(args), project_revision: 2});
  await projectSetting(tab, "Workflow and routing");
  await ready(tab, "coordinator");
  await fill(tab, {coordinator: "gemini"});
  await seen(tab, "Check providers for coordinator");
  assert.equal(sent.length, 0);
  await fill(tab, {reset: true, routing_preset: "claude_coordinates"});
  await seen(tab, "Proposal changed");
  assert.equal(sent[0].args.mode, "future_attempts");
  assert.equal(sent[0].args.policy.roles, undefined);
  assert.equal(await tab.run(() => document.querySelector("dialog").innerText.includes("Apply policy")), false);
});

test("L179 Chromium edits review checks by ticket kind and saves a ticket template", {skip}, async t => {
  const {tab, sent} = await admin(t, "app");
  await projectSetting(tab, "Review requirements");
  await ready(tab, "kind");
  await fill(tab, {kind: "asset"});
  await ready(tab, "checks");
  const checks = [{id: "one", text: "Inspect the original"}];
  await fill(tab, {reject_bar: "Missing source", checks: JSON.stringify(checks), image: true});
  await seen(tab, "Future attempts only");
  assert.deepEqual(sent[0].args.policy.review_requirements.kind_overrides, [
    {kind: "asset", requirement: {reject_bar: "Missing source", checks, required_evidence_types: ["image"]}},
  ]);
  await press(tab, "Close");
  await projectSetting(tab, "Ticket preferences");
  await ready(tab, "default_kind");
  await submit(tab, {default_kind: "bug", bug_brief: "Reproduce", bug_outcome: "Expected behavior"});
  assert.deepEqual(sent[1].args.capture_defaults.starter_overrides, [{kind: "bug", brief_hint: "Reproduce", outcome_hint: "Expected behavior"}]);
});

test("L182 Chromium bounds inactivity settings and uses the fresh project revision", {skip}, async t => {
  const {tab, sent} = await admin(t);
  await projectSetting(tab, "Work health");
  await ready(tab, "inactivity_minutes");
  await fill(tab, {inactivity_minutes: "10081"});
  assert.equal(await tab.run(() => document.querySelector('[name="inactivity_minutes"]').validity.rangeOverflow), true);
  await fill(tab, {inactivity_minutes: "44"});
  await seen(tab, "Work health settings saved");
  assert.deepEqual(sent[0].args, {expected_revision: 3, policy: {agent_rule_changes: "owner_only"},
    work_health_settings: {...settings.work_health_settings, inactivity_minutes: 44}});
});

test("Chromium taxonomy binds edits and same-category remaps to the displayed status revision", {skip}, async t => {
  const {tab, sent} = await admin(t);
  const row = {id: "a", name: "Alpha", project_id: project, revision: "4", category: "active"};
  await tab.run((path, row) => {
    responses[path] = {data: {item: {project_id: row.project_id, statuses: [row, {...row, id: "b", name: "Beta"}],
      tags: [{...row, name: "Urgent", id: "tag"}]}}};
  }, projectPath + "/taxonomy", row);
  await projectSetting(tab, "Statuses and tags");
  await press(tab, "Retire Alpha");
  await fill(tab, {remap_target_status_id: "b", expected_task_revisions: '{"t":8}'});
  await seen(tab, "Saved status.");
  assert.deepEqual(sent[0].args, {status_id: "a", expected_revision: 4, remap_target_status_id: "b", expected_task_revisions: {t: 8}});
  await press(tab, "Reload");
  await press(tab, "Edit Urgent");
  await fill(tab, {name: "Now"});
  await seen(tab, "Saved tag.");
  assert.deepEqual(sent[1].args, {tag_id: "tag", expected_revision: 4, name: "Now"});
  assert.deepEqual(tab.problems, []);
});
