import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {changeClasses} from "./events.js";
import {bulkForm} from "./owner-bulk.js";
import {deviceForms} from "./owner-devices.js";
import {valueOf} from "./owner-dialog.js";
import {groupForms, newGroup} from "./owner-group-forms.js";
import {lifecycleForms} from "./owner-media-lifecycle.js";
import {decisionForm} from "./owner-media-inspection.js";
import {header, mediaFixture, row as take} from "./testing/owner-media-fixture.js";
import {roundForms} from "./owner-media-actions.js";
import {manageFile, messageForm, ticketForms} from "./owner-ticket-forms.js";
import {workForms} from "./owner-work.js";
import {workActions} from "./work-actions.js";

const fixture = name => JSON.parse(readFileSync(new URL("../macos/Tests/Shared/" + name + ".json", import.meta.url)));
const summary = {id: "t1", project_id: "p", revision: 5, active_attempt_id: "current", acceptance_revision: 2};
const byMethod = (forms, method) => forms.find(form => form.method === method);
const bound = {task_id: "t1", expected_revision: 5};

test("live-classes.json preserves all 16 granted event projections and dependent group invalidations", () => {
  const {cases} = fixture("live-classes");
  assert.equal(cases.length, 16);
  for (const {kind, classes} of cases) {
    const [projection, ...projections] = classes;
    const actual = changeClasses({projection, projections});
    const expected = new Set(classes);
    if (expected.has("tickets")) expected.add("triages").add("epics");
    if (expected.has("projects")) expected.add("policy");
    assert.deepEqual(actual, expected, kind);
  }
});

test("edit-cases.json binds readiness, priority, tags, cancellation, reopening and unarchive to the displayed revision", () => {
  const {cases} = fixture("edit-cases");
  const forms = ticketForms({summary});
  const check = (kind, form, input) => {
    const row = cases.find(item => item.name === kind);
    assert.equal(form.method, row.method);
    const change = row.expected_patch ? {patch: row.expected_patch} : row.expected_fields;
    assert.deepEqual(form.build(input(row)), {...bound, ...change});
  };
  for (const item of ["mark_ready", "mark_draft"]) {
    check(item, forms.readiness, row => ({readiness: row.ready ? "ready" : "draft"}));
  }
  check("priority_high", forms.priority, row => ({priority: row.priority}));
  check("tags_add", forms.tags, row => ({tag_ids: row.tag_ids}));
  for (const item of ["cancel_with_reason", "reopen_with_reason"]) {
    check(item, forms.status, row => ({action: row.kind, reason: row.reason}));
  }
  check("unarchive", ticketForms({summary: {...summary, archived: true}}).archive, row => ({reason: row.reason}));
});

test("edit-cases.json routes a Gemini assignment to its exact session and refuses an absent session", () => {
  const row = fixture("edit-cases").cases.find(item => item.kind === "assign_worker");
  const {assignee} = ticketForms({summary});
  const input = {planned_assignee: "agent", assignment_reason: row.reason};
  assert.throws(() => assignee.build(input), /session/);
  const {patch} = assignee.build({...input, session_id: row.session_id});
  assert.equal(patch.planned_assignee.session_id, row.expected_patch.planned_assignee.session_id);
  assert.equal(patch.assignment_reason, row.expected_patch.assignment_reason);
  assert.deepEqual(assignee.build({planned_assignee: "human"}).patch, {planned_assignee: "human"});
});

test("ticket links preserve exact targets and distinguish ordering, prerequisites and duplicate redirects", () => {
  const {links, unlink} = ticketForms({summary});
  for (const [relation, required] of [["depends_on", false], ["depends_on", true], ["related_to", false], ["duplicate_of", false]]) {
    assert.ok(links.fields[1].type.some(([candidate]) => candidate === relation));
    const values = {relation, required, target_task_id: "second"};
    assert.deepEqual(links.build(values), {...bound, action: "add", ...values});
  }
  assert.deepEqual(unlink.build({relation_id: "link"}), {...bound, action: "remove", relation_id: "link"});
});

function groupChange(row) {
  const {kind, operation, draft} = row;
  const forms = groupForms(kind, {id: row.group_id, revision: row.revision, archived: row.archived});
  if (draft) {
    const args = {name: draft.name, [kind === "epic" ? "description" : "purpose"]: draft.brief};
    return [operation === "create" ? newGroup(kind) : forms.edit, args];
  }
  if (operation.startsWith("membership_")) return [forms.members, {action: operation.slice(11),
    task_id: row.task_id, expected_task_revision: row.task_revision}];
  if (operation === "finish") return [forms.finish, {reason: row.reason}];
  return [forms.archive, {}];
}

test("group-cases.json covers Epic and Triage create, edit, archive, finish and membership changes", () => {
  const {group_cases} = fixture("group-cases");
  const rows = group_cases.filter(row => !["move", "status_all"].includes(row.operation));
  assert.equal(rows.length, 9);
  for (const row of rows) {
    const [form, args] = groupChange(row);
    assert.equal(form.method, row.method);
    assert.deepEqual(form.build(args), row.fields, row.name);
  }
});

test("group-cases.json carries both Epic revisions and the exact member revision through a move", () => {
  const row = fixture("group-cases").group_cases.find(item => item.operation === "move");
  const {epic} = ticketForms({summary: {...summary, id: row.task_id, epic_id: row.from_epic_id}});
  const args = {task_id: row.task_id, expected_task_revision: row.task_revision,
    from_epic_revision: row.from_epic_revision, from_epic_id: row.from_epic_id,
    epic_id: row.to_epic_id, expected_revision: row.to_epic_revision};
  assert.equal(epic.method, row.method);
  assert.deepEqual(epic.build(args), {kind: "epic", ...row.fields});
});

test("group-cases.json bulk forms preserve status, cancellation, tags, assignee, Epic, Triage and archive through preview", async () => {
  const app = {main: {orderedTickets: [summary]}, owner: {bulk: new Map()}};
  const {bulk_cases} = fixture("group-cases");
  for (const row of bulk_cases.filter(item => item.changes.kind !== "readiness")) {
    const form = bulkForm(app, {project_id: "p", task_ids: ["t1"], change: row.form_kind});
    const {kind, ...input} = row.changes;
    assert.equal(form.method, row.method);
    const args = form.build(input);
    assert.deepEqual(args, {tasks: [bound], changes: row.changes});
    let sends = 0;
    await assert.rejects(form.run({send(method, project, values) {
      sends++;
      assert.equal(project, "p");
      assert.equal(method, row.method);
      assert.deepEqual(values, {...args, preview: true});
      return {result: {rows: [{task_id: "t1", eligible: false}]}};
    }}, args, "p"), /cannot change/);
    assert.equal(sends, 1);
  }
});

test("bulk recovery keeps earlier command and exact after revisions despite a changed selection", () => {
  const last = {original_command_id: "original", tasks: [{task_id: "previous", expected_revision: 6}]};
  const app = {owner: {bulk: new Map([["p", last]])}, main: {orderedTickets: [summary]}};
  const form = bulkForm(app, {project_id: "p", task_ids: ["t1"], change: "recover"});
  const restored = Object.fromEntries(form.fields.map(field => [field.name, field.value]));
  assert.deepEqual(form.build(restored), {...last, preview: true});
  const refused = bulkForm(app, {project_id: "p", task_ids: ["previous"], change: "archive"});
  assert.throws(() => refused.build({action: "archive"}), /Refresh/);
});

test("note-cases.json carries note bodies, exact recipients, owner direction, Triage and attachment actions", () => {
  const {destination, cases} = fixture("note-cases");
  for (const {subject, input, method, expected} of cases) {
    if (subject === "attachment") {
      const form = manageFile(input.attachment_id, {revision: input.expected_revision});
      assert.equal(form.method, method);
      assert.ok(form.fields.at(-1).type.includes(input.action));
      assert.deepEqual(form.build(input), expected);
    } else if (input.body && !input.attachments) {
      const target = subject === "triage" ? "triage_id" : "task_id";
      const form = messageForm({[target]: destination[target]});
      assert.equal(form.method, method);
      const args = form.build({body: input.body, session: input.exact_session_id, requires_action: input.direction});
      assert.equal(args[target], expected[target]);
      assert.equal(args.body, expected.body);
      assert.deepEqual(args.recipient, expected.recipient);
      assert.equal(args.requires_action, expected.requires_action);
    }
  }
});

test("owner submission, waiver, implementation claim, release and completion bind current identifiers and reasons", async () => {
  const find = method => byMethod(workForms(summary), method);
  const claim = find("work_claim");
  assert.deepEqual(claim.fields.map(item => item.name), ["phase"]);
  assert.deepEqual(claim.fields[0].type, ["implementation"]);
  assert.deepEqual(claim.build({phase: "implementation"}), {...bound, phase: "implementation"});
  assert.equal(find("work_release").fields[0].value, "current");
  assert.ok(find("work_release").fields.at(-1).type.includes("review"));
  assert.equal(find("work_submit"), undefined);
  assert.deepEqual(workActions({summary}, {}).filter(item => item.method === "work_submit").map(item => item.label),
    ["Submit current evidence", "Submit recorded decision"]);
  const context = {project_id: "p", task: {...summary, acceptance: [{text: "Check"}]},
    collections: {attempts: [{project_id: "p", task_id: "t1", id: "current", phase: "implementation", state: "active", revision: 1}]}};
  const [step] = workActions({summary}, {form: "submit"});
  await assert.rejects(step.next({readOwner: async () => structuredClone(context)}, {}, "p"), /active owner claim/);
  const form = await step.next({readOwner: async () => ({...structuredClone(context), direction_cursor: "cursor-1"})}, {}, "p");
  assert.equal(form.fields.some(item => item.name === "final_report"), false);
  const input = {evidence_manifest: {kind: "artifact"}, acceptance_evidence: [{item: 0, observation: "owner"}]};
  assert.deepEqual(form.build(input), {attempt_id: "current", expected_revision: 5, acceptance_revision: 2,
    direction_cursor: "cursor-1", ...input});
  const file = artifact_id => ({artifact_id, sha256: "a".repeat(64)});
  const bundle = {build: {...file("b"), version: "1", platform: "linux", build_id: "b1"}, log: file("l"),
    scenario: file("s"), screenshots: [file("p")], state_files: [file("f")]};
  for (const field of ["state_files", "screenshots"]) {
    assert.throws(() => form.build({...input, playtest_bundle: {...bundle, [field]: []}}), /state file and one screenshot/);
    assert.throws(() => form.build({...input, evidence_manifest: {kind: "artifact", playtest_bundle: {...bundle, [field]: []}}}),
      /state file and one screenshot/);
  }
  const waive = find("finding_waive");
  assert.throws(() => valueOf({value: " "}, waive.fields.at(-1)), /reason/);
  const reason = {finding_id: "finding", expected_revision: 4, reason: "Superseded"};
  assert.deepEqual(waive.build(reason), reason);
  const accepted = {current_manifest_id: "package", accepted_verdict_ids: ["verdict"]};
  assert.deepEqual(find("task_complete").build(accepted), {...bound, ...accepted});
});

test("machine enrollment and issuer changes retain the exact host, Gemini provider, workspace scope and revoke target", async () => {
  const find = method => byMethod(deviceForms(), method);
  const keys = {issuer_id: "machine", fingerprint: "fingerprint"};
  const grants = {providers: ["gemini"], host: {name: "Desk"}, all_projects: false,
    workspaces: Array.from({length: 32}, (_, i) => ({project_id: "project-" + i, workspace: "binding-" + i}))};
  assert.deepEqual(find("enroll_machine").build({...keys, ...grants}), {
    purpose: "machine_enroll", target: {...keys, purpose: "machine_attestation"}, machine: grants});
  const sent = [];
  for (const capabilities of [["read"], ["write"], ["read", "write"]]) {
    assert.throws(() => find("issuer_grants").run({send: (...values) => sent.push(values)},
      {issuer_id: "machine", capabilities, all_projects: false}, "p"), /Unsupported capability/);
  }
  assert.equal(sent.length, 0);
  for (const [method, args] of [["issuer_grants", {capabilities: ["task_list", "task_get"], all_projects: true}], ["revoke_grant", {}], ["revoke_issuer", {}]]) {
    await find(method).run({send: (...values) => sent.push(values)}, {issuer_id: "machine", ...args}, "p");
    assert.deepEqual(sent.at(-1), [method, method === "revoke_grant" ? "p" : null, args,
      method === "revoke_issuer" ? {id: "machine"} : {issuer_id: "machine"}]);
  }
});

test("media finish and context reconciliation recheck the revision, context, proposed change and reason", async () => {
  const round = {id: "r", project_id: "p", state: "open", revision: 4, observed_context_token: "context",
    manifest: {id: "manifest", digest: "a".repeat(64)}, attention: [{id: "attention", source_id: "source"}],
    context_attention: true, attention_sources: [{id: "source", body: "New direction"}], attention_ids: ["attention"]};
  const sent = [];
  const work = {readOwner: async () => structuredClone(round), send: (...args) => sent.push(args)};
  for (const action of ["keep", "migrate"]) {
    const form = byMethod(lifecycleForms(round), "media_context_reconcile");
    const confirm = await form.next(work, {action, reason: "Reviewed"}, "p");
    assert.match(confirm.hint, /New direction/);
    await confirm.run(work);
    assert.deepEqual(sent.at(-1), [form.method, "p", {round_id: "r", expected_revision: 4,
      observed_context_token: "context", attention_ids: ["attention"], action, reason: "Reviewed"}]);
    await assert.rejects(confirm.run({...work, readOwner: () => ({...round, observed_context_token: "changed"})}), /changed/);
  }
  const finish = byMethod(roundForms("p", round), "media_round_finish");
  await finish.run(work, {round_id: "r", expected_revision: 4}, "p");
  assert.equal(sent.at(-1)[2].manifest_digest, round.manifest.digest);
  await assert.rejects(finish.run(work, {round_id: "r", expected_revision: 3}, "p"), /changed/);
  assert.equal(sent.length, 3);
});

test("owner media decisions keep typed text separate from advice and reject superseded, closed, Draft or replaced evidence", async () => {
  const sent = [];
  for (const mutate of [
    work => { work.item.agent_suggestions[0].note = "Updated"; },
    work => { work.round.state = "closed"; },
    work => { work.round.manifest.id = "changed"; },
  ]) {
    const work = {...mediaFixture(), send: (...args) => sent.push(args)};
    const form = await decisionForm(header, take, true).next(work);
    mutate(work);
    await assert.rejects(form.run(work, {suggestion_id: "s", winner_id: "second", inspected: true}), /changed/);
  }
  const work = {...mediaFixture(), send: (...args) => sent.push(args)};
  work.round.state = "draft";
  await assert.rejects(decisionForm({...header, state: "draft"}, take).next(work), /changed/);
  assert.equal(sent.length, 0);
  work.round.state = "open";
  const form = await decisionForm(header, take).next(work);
  assert.equal(form.fields.find(field => field.name === "note").value, undefined);
  for (const disposition of ["needs_look", "changes_requested", "excluded"]) {
    await form.run(work, {disposition, note: "My own reason", inspected: true});
    assert.equal(sent.at(-1)[2].note, "My own reason");
    assert.equal(sent.at(-1)[2].disposition, disposition);
    assert.ok(!Object.hasOwn(sent.at(-1)[2], "suggestion_id"));
  }
  assert.equal(sent.length, 3);
});

test("Triage orchestration transitions retain the active revision and finalization requires a reason", () => {
  const {orchestrate, finish} = groupForms("triage", {id: "triage-1", revision: "12"});
  assert.equal(orchestrate.method, "triage_orchestrate");
  assert.deepEqual(orchestrate.fields[0].type, ["start", "checkpoint", "resume", "takeover", "finish"]);
  for (const action of orchestrate.fields[0].type) {
    const edit = {action, progress: "Updated", reason: "Confirmed"};
    assert.deepEqual(orchestrate.build(edit), {...edit, triage_id: "triage-1", expected_revision: 12});
  }
  assert.throws(() => valueOf({value: " "}, finish.fields[0]), /reason/);
});

test("archive and restore preserve the displayed revision and do not authorize a purge", () => {
  for (const archived of [true, false]) {
    const {archive} = ticketForms({summary: {...summary, archived}});
    assert.equal(archive.label, archived ? "Unarchive ticket" : "Archive ticket");
    assert.equal(archive.method, "task_archive");
    assert.deepEqual(archive.build({reason: "Reviewed"}), {...bound, action: archived ? "unarchive" : "archive", reason: "Reviewed"});
    assert.deepEqual(archive.fields.map(field => field.name), ["reason"]);
  }
});

test("Start my work goes straight to explicit claim only for the displayed eligible snapshot", () => {
  const step = {known: ["owner_requests", "life", "canonical", "closed_as", "readiness", "waits_for", "holder", "owner_can_start"],
    owner_requests: 0, life: "open", canonical: null, closed_as: null, readiness: "ready", waits_for: null, holder: null, owner_can_start: true};
  const data = {summary: {...summary, active_attempt_id: null}, step};
  const args = {form: "start", revision: "5"};
  const forms = workActions(data, args);
  assert.equal(forms.length, 1);
  assert.equal(forms[0].method, "work_claim");
  assert.deepEqual(forms[0].fields, []);
  assert.deepEqual(forms[0].build({}), {...bound, phase: "implementation"});
  assert.ok(workActions(data, {form: "start"}).length > 1);
  assert.throws(() => workActions(data, {...args, revision: "4"}), /Refresh/);
  for (const change of [{known: []}, {owner_can_start: false}, {owner_requests: 1}, {waits_for: {key: "EX-2"}}]) {
    assert.throws(() => workActions({...data, step: {...step, ...change}}, args), /Refresh/);
  }
});
