import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, project, skip, submit} from "./testing/owner-browser.js";

async function ticket(t) {
  const session = await openPage(t, "tickets", "app");
  const {tab} = session;
  await tab.until("Triage", () => {
    const group = document.querySelector('button[data-key^="triage:"]');
    group?.click();
    return Boolean(group);
  });
  await tab.until("ticket", () => {
    const item = document.querySelector('button.ticket[data-key*="ticket-one"]');
    item?.click();
    return Boolean(item);
  });
  await tab.until("work tab", () => {
    const work = document.querySelector('#detail [data-segment="work"]');
    work?.click();
    return Boolean(work);
  });
  return session;
}

async function perform(session, label, method, values, receipt = false) {
  const {tab, sent} = session;
  const count = sent.length;
  await press(tab, "Work and review actions…");
  await press(tab, label);
  if (receipt) {
    await fill(tab, values);
    await tab.until("confirmed claim", () => document.querySelector("dialog .owner-result")?.innerText.includes("Attempt created"));
    await press(tab, "Close");
  } else await submit(tab, values);
  assert.equal(sent.length, count + 1);
  assert.equal(sent.at(-1).url, "/v1/commands/" + method);
  assert.equal(sent.at(-1).project_id, project);
  assert.deepEqual(tab.problems, []);
  return sent.at(-1).args;
}

test("Chromium posts a human implementation claim, saves progress and releases the exact attempt", {skip}, async t => {
  const session = await ticket(t);
  const claim = await perform(session, "Claim work", "work_claim", {phase: "implementation"}, true);
  assert.equal(claim.task_id, "ticket-one");
  assert.equal(claim.phase, "implementation");
  const checkpoint = {attempt_id: "created", progress: "Rechecked both panes", next_step: "Confirm receipt"};
  assert.deepEqual(await perform(session, "Save checkpoint", "work_checkpoint", checkpoint), checkpoint);
  const release = {attempt_id: "created", reason: "Handing back", continuation: "queue"};
  assert.deepEqual(await perform(session, "Release work", "work_release", release), release);
});

test("Chromium binds stopped work recovery to observations, file checks and the selected ticket", {skip}, async t => {
  const session = await ticket(t);
  const args = await perform(session, "Recover stopped work", "work_recover",
    {attempt_id: "stopped", reason: "Process ended", observation_refs: '["observation"]', file_state_refs: '["check"]'});
  assert.equal(args.task_id, "ticket-one");
  assert.equal(args.action, "confirm_stopped_revoke");
  assert.deepEqual(args.observation_refs, ["observation"]);
  assert.deepEqual(args.file_state_refs, ["check"]);
});

function submitContext(direction_cursor) {
  return {
    project_id: project,
    ...(direction_cursor ? {direction_cursor} : {}),
    task: {id: "ticket-one", project_id: project, revision: 1, acceptance_revision: 4,
      active_attempt_id: "impl", acceptance: [{text: "Check item"}]},
    open_review_requests: [],
    collections: {attempts: [{project_id: project, task_id: "ticket-one", id: "impl",
      phase: "implementation", state: "active", revision: 2}]},
  };
}

function emptyPlaytestBundle(emptyField) {
  const file = artifact_id => ({artifact_id, sha256: "a".repeat(64)});
  return {
    build: {...file("build"), version: "1", platform: "linux", build_id: "b1"},
    log: file("log"), scenario: file("scenario"),
    screenshots: [file("shot")], state_files: [file("state")],
    [emptyField]: [],
  };
}

async function openValidatedSubmit(session) {
  const {tab} = session;
  await press(tab, "Work and review actions…");
  const labels = await tab.run(() => [...document.querySelectorAll("dialog[open] button")].map(b => b.textContent));
  assert.equal(labels.includes("Submit work"), false);
  assert.equal(labels.includes("Submit current evidence"), true);
  await press(tab, "Submit current evidence");
}

test("Chromium submits acceptance evidence without final_report, requests review and omits owner review claims", {skip}, async t => {
  const session = await ticket(t);
  const {tab, sent, media} = session;
  media.values.task_context = submitContext(null);
  await openValidatedSubmit(session);
  await tab.until("missing cursor", () => document.querySelector("dialog[open] [role=alert]")?.innerText.includes("active owner claim"));
  assert.equal(sent.length, 0);
  await press(tab, "Close");
  media.values.task_context = submitContext("cursor-1");
  await openValidatedSubmit(session);
  await tab.until("submit form", () => Boolean(document.querySelector('dialog[open] form[data-owner="work_submit"] fieldset:not(:disabled) [name]:enabled')));
  const base = {evidence_manifest: '{"kind":"artifact"}', acceptance_evidence: '[{"item":0,"observation":"owner"}]'};
  for (const field of ["state_files", "screenshots"]) {
    await fill(tab, {...base, playtest_bundle: JSON.stringify(emptyPlaytestBundle(field))});
    await tab.until("empty playtest", () => document.querySelector("dialog[open] [role=alert]")?.innerText.includes("state file and one screenshot"));
    assert.equal(sent.length, 0);
  }
  await fill(tab, {playtest_bundle: "", evidence_manifest: JSON.stringify({kind: "artifact", playtest_bundle: emptyPlaytestBundle("state_files")}), acceptance_evidence: base.acceptance_evidence});
  await tab.until("embedded playtest", () => document.querySelector("dialog[open] [role=alert]")?.innerText.includes("state file and one screenshot"));
  assert.equal(sent.length, 0);
  await submit(tab, {...base, playtest_bundle: ""});
  assert.equal(sent.length, 1);
  assert.equal(sent[0].url, "/v1/commands/work_submit");
  const submitted = sent[0].args;
  assert.equal(submitted.attempt_id, "impl");
  assert.equal(submitted.direction_cursor, "cursor-1");
  assert.equal(submitted.acceptance_revision, 4);
  assert.equal("final_report" in submitted, false);
  assert.equal("task_id" in submitted, false);
  assert.deepEqual(submitted.acceptance_evidence, [{item: 0, observation: "owner"}]);
  const target = {target_manifest_id: "package", gate: "review"};
  const review = await perform(session, "Request review", "review_request", target);
  assert.equal(review.expected_revision, submitted.expected_revision);
  assert.equal(review.target_manifest_id, target.target_manifest_id);
  const claim = await perform(session, "Claim work", "work_claim", {phase: "implementation"}, true);
  assert.equal(claim.phase, "implementation");
  const release = {attempt_id: "created", reason: "Conflict", continuation: "review"};
  assert.deepEqual(await perform(session, "Release work", "work_release", release), release);
  assert.ok(!sent.some(row => row.url.includes("review_record")));
});

test("Chromium waiver and completion send separate finding and ticket revisions with exact passing review IDs", {skip}, async t => {
  const session = await ticket(t);
  const waiver = {finding_id: "finding", expected_revision: 71, reason: "Accepted exception"};
  assert.deepEqual(await perform(session, "Waive finding", "finding_waive", waiver), waiver);
  const complete = await perform(session, "Complete ticket", "task_complete", {
    current_manifest_id: "package", accepted_verdict_ids: "first,second"});
  assert.equal(complete.task_id, "ticket-one");
  assert.ok(complete.expected_revision > 0 && complete.expected_revision !== 71);
  assert.deepEqual(complete.accepted_verdict_ids, ["first", "second"]);
});

test("Chromium application settings dismiss with Escape and return focus to the invoking button", {skip}, async t => {
  const {tab} = await openPage(t, "tickets", "app");
  await tab.run(() => {
    window.openerButton = [...document.querySelectorAll("button")].find(node => node.textContent === "Settings");
    openerButton.focus();
    openerButton.click();
  });
  await tab.until("modal focus", () => Boolean(document.activeElement.closest("dialog[open]")));
  await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27});
  await tab.until("return focus", () => !document.querySelector("dialog[open]") && document.activeElement === openerButton);
});

test("Chromium scopes machine grants and revocation to the selected issuer and checks the confirmation receipt", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  const issuer_id = "verified-issuer";
  await press(tab, "Settings");
  await press(tab, "Devices and access");
  await press(tab, "Change issuer grants");
  for (const capabilities of ["read", "write", "read,write"]) {
    await fill(tab, {issuer_id, capabilities, all_projects: false});
    await tab.until("refused capability", () => document.querySelector("dialog[open] [role=alert]")?.innerText.includes("Unsupported capability"));
    assert.equal(sent.length, 0);
  }
  await press(tab, "Close");
  for (const [label, method, args] of [
    ["Change issuer grants", "grants", {capabilities: "task_list,task_get", all_projects: false}],
    ["Change issuer grants", "grants", {capabilities: "task_list,task_get", all_projects: true}],
    ["Revoke issuer", "revoke", {}],
  ]) {
    await press(tab, "Settings");
    await press(tab, "Devices and access");
    await press(tab, label);
    await submit(tab, {issuer_id, ...args});
    assert.equal(sent.at(-1).url, "/v1/auth/issuers/" + issuer_id + "/" + method);
    assert.deepEqual(sent.at(-1).args, method === "grants" ? {...args, capabilities: ["task_list", "task_get"]} : {});
  }
  assert.equal(new Set(sent.map(item => item.command_id)).size, 3);
  assert.deepEqual(tab.problems, []);
});

test("Chromium sends the selected round result at the displayed revision and archives that same round", {skip}, async t => {
  const {tab, sent} = await openPage(t, "media", "app");
  await press(tab, "Manage rounds");
  await tab.until("send result button", () => document.querySelector("dialog[open]")?.innerText.includes("Send round result"));
  assert.equal(await tab.run(() => document.querySelector("dialog[open]").innerText.includes("Archive round")), false);
  await press(tab, "Send round result");
  await submit(tab, {});
  assert.equal(sent.at(-1).url, "/v1/commands/media_round_send_result");
  assert.deepEqual(sent.at(-1).args, {round_id: "r-1", expected_revision: 1});
  assert.equal(sent.at(-1).project_id, project);
  await tab.run(() => {
    const next = window.fetch;
    window.fetch = async (url, init) => {
      const response = await next(url, init);
      const path = new URL(String(url), location.origin).pathname;
      if (!path.endsWith("/media/rounds/r-1")) return response;
      const body = await response.json();
      const summary = body.data?.item?.summary ?? body.item?.summary ?? body.data?.summary;
      if (summary) Object.assign(summary, {state: "closed", waiting_count: "0"});
      const headers = new Headers(response.headers);
      headers.set("ETag", '"closed-1"');
      return new Response(JSON.stringify(body), {status: response.status, headers});
    };
  });
  await press(tab, "Refresh");
  await tab.until("closed round", () => document.body.innerText.includes("Closed"));
  await press(tab, "Manage rounds");
  await press(tab, "Archive round");
  await submit(tab, {});
  assert.equal(sent.at(-1).url, "/v1/commands/media_round_archive");
  assert.deepEqual(sent.at(-1).args, {round_id: "r-1", expected_revision: 1});
  assert.equal(sent.at(-1).project_id, project);
});

test("Chromium enrolls the exact machine target with one Gemini provider and 32 distinct container bindings", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  const target = {issuer_id: "machine-2", fingerprint: "b".repeat(64)};
  const host = {computer_id: "11111111-2222-4333-8444-555555555555", name: "Workstation", platform: "linux"};
  const workspaces = Array.from({length: 32}, (_, i) => ({
    id: "workspace-" + i, project_id: "project-" + i, root_ref: "root-" + i, root_fingerprint: i.toString(16).padStart(64, "a"),
    binding_scope: "gemini_container", permission: "write", capabilities: ["task_create", "task_edit"],
  }));
  await press(tab, "Settings");
  await press(tab, "Devices and access");
  await press(tab, "Enroll machine");
  const fields = {...target, providers: "gemini", host: JSON.stringify(host)};
  await fill(tab, {...fields, workspaces: "[invalid"});
  await tab.until("refused bindings", () => document.querySelector("dialog [role=alert]")?.innerText.includes("Check the JSON"));
  assert.equal(sent.length, 0);
  await fill(tab, {...fields, workspaces: JSON.stringify(workspaces)});
  await tab.until("machine receipt", () => document.querySelector("dialog .owner-result")?.innerText.includes("created"));
  assert.equal(sent.length, 1);
  assert.equal(sent[0].url, "/v1/auth/machines/enrollments");
  assert.deepEqual(sent[0].args, {purpose: "machine_enroll", target: {...target, purpose: "machine_attestation"},
    machine: {providers: ["gemini"], host, workspaces, all_projects: false}});
  assert.deepEqual(tab.problems, []);
});

test("Chromium retries a lost note receipt with the same command, ticket and exact session", {skip}, async t => {
  const {tab, sent, media} = await ticket(t);
  media.values.task_context = {owner_note_destination: {project_id: project, task_id: "ticket-one",
    writable: true, token: "exact",
    recipients: [{session_id: "assigned-worker", authorization_generation: "3", display: "Builder", role: "holder"}]}};
  let first = true;
  media.command = name => {
    assert.equal(name, "message_send");
    if (first) { first = false; return {}; }
    return {project_id: project, message_id: "20000000-0000-4000-8000-000000000002", delivery_status: "queued",
      deliveries: [{id: "30000000-0000-4000-8000-000000000003", recipient_session_id: "assigned-worker", state: "queued"}]};
  };
  await tab.run(() => document.querySelector('#detail [data-segment="notes"]').click());
  await tab.until("composer", () => {
    const open = document.querySelector('[data-key="notes:focus-strip"]');
    open?.click();
    return Boolean(open);
  });
  await fill(tab, {body: "Recheck the decision", session: "assigned-worker"});
  await tab.until("unconfirmed", () => document.querySelector("dialog fieldset").disabled &&
    document.querySelector('dialog [type="submit"]').textContent === "Retry exact request");
  await submit(tab, {});
  assert.equal(sent.length, 2);
  assert.deepEqual(sent[0], sent[1]);
  assert.equal(sent[0].project_id, project);
  assert.equal(sent[0].url, "/v1/commands/message_send");
  assert.deepEqual(sent[0].args, {body: "Recheck the decision", task_id: "ticket-one",
    recipient: {kind: "session", session_id: "assigned-worker"}, expected_recipient_generation: "3", requires_action: false});
});
