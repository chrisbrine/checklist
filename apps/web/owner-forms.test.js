import assert from "node:assert/strict";
import {test} from "node:test";
import {PageDraft} from "./needs-you-draft.js";
import {browserActions} from "./needs-you-model.js";
import {bulkForm} from "./owner-bulk.js";
import {deviceForms} from "./owner-devices.js";
import {valueOf} from "./owner-dialog.js";
import {groupForms, newGroup} from "./owner-group-forms.js";
import {integrationForms} from "./owner-integrations-forms.js";
import {decisionBasis} from "./owner-media-inspection.js";
import {publication, intakeForms, roundForms} from "./owner-media-actions.js";
import {projectForms} from "./owner-project-forms.js";
import {fileAnswers} from "./owner-request-files.js";
import {storageForms} from "./owner-storage-actions.js";
import {capture, messageForm, ticketForms} from "./owner-ticket-forms.js";
import {workForms} from "./owner-work.js";

const project = {name: "North", id: "p", writable_actions: ["*"]};
const app = {state: {projects: [project]}};
const summary = {id: "t", revision: "4", project_id: "p"};
const methods = forms => forms.map(form => form.method);

test("capture separates project scope and status from the ticket input, edits retain revisions", async () => {
  const form = capture(app, "p");
  const args = form.build({project: "p", title: "Write", epic_id: "e", status: "defer"});
  const calls = [];
  await form.run({send: (...call) => { calls.push(call); return {result: summary}; }}, args, "p");
  assert.deepEqual(calls, [["task_create", "p", {title: "Write", epic_id: "e"}],
    ["task_transition", "p", {task_id: "t", expected_revision: 4, action: "defer"}]]);
  const edits = ticketForms({summary});
  assert.deepEqual(edits.priority.build({priority: "low"}), {task_id: "t", expected_revision: 4, patch: {priority: "low"}});
  assert.equal(edits.archive.build({}).action, "archive");
  assert.throws(() => edits.assignee.build({planned_assignee: "agent"}));
  assert.deepEqual(valueOf({value: "a, b, "}, {type: "list"}), ["a", "b"]);
});

test("group and message targets are explicit, including Triage transitions and corrections", () => {
  assert.equal(newGroup("epic").method, "epic_create");
  const forms = groupForms("triage", {id: "g", revision: 2}, [summary]);
  assert.equal(forms.status.method, "triage_transition");
  assert.equal(forms.status.inspect, true);
  assert.equal(forms.note.build({body: "hello"}).triage_id, "g");
  const args = messageForm({task_id: "t", message_id: "m"}).build({body: "Do this", session: "s", requires_action: true});
  assert.equal(args.requires_action, true);
  assert.deepEqual(args.recipient, {kind: "session", session_id: "s"});
  assert.equal(args.correction_of, "m");
});

test("work, projects and administration expose distinct forms with unique field names", () => {
  const forms = [...workForms(summary), ...projectForms(project), ...integrationForms(app, "p"), ...storageForms("p"),
    ...intakeForms("p"), ...roundForms("p"), ...deviceForms()];
  for (const name of ["project_settings_save", "review_request", "finding_waive", "integration_connect", "integration_link_edit",
    "media_round_publish", "media_intake_revise", "enroll_machine", "backup_retention_set", "diagnostics_summary"]) {
    assert.ok(methods(forms).includes(name), name);
  }
  for (const form of forms) assert.equal(new Set(form.fields.map(item => item.name)).size, form.fields.length, form.method);
});

test("bulk Triage edits carry the exact preview membership and keep the undo command", async () => {
  const owner = {bulk: new Map()};
  const form = bulkForm({owner, main: {orderedTickets: [summary]}}, {project_id: "p", task_ids: ["t"], change: "triage"});
  const work = {app: {owner}, send: (_method, _project, args) => {
    if (args.preview) return {result: {rows: [{task_id: "t", eligible: true, current_membership: "m"}]}};
    assert.equal(args.tasks[0].expected_membership, "m");
    return {command_id: "c", result: {rows: [{task_id: "t", after_revision: "8"}]}};
  }};
  await form.run(work, form.build({action: "add", triage_id: "g"}), "p");
  const undo = bulkForm({owner}, {project_id: "p", change: "undo"});
  assert.equal(undo.fields[0].value, "c");
  assert.deepEqual(undo.fields[1].value, [{task_id: "t", expected_revision: 8}]);
});

test("device enrollment binds each target to the approved key purpose", () => {
  const [owner, machine] = deviceForms();
  const key = {issuer_id: "workstation", fingerprint: "fingerprint"};
  assert.deepEqual(owner.build(key), {purpose: "additional_owner", target: {...key, purpose: "owner_signing"}});
  const grants = {providers: ["codex"], workspaces: [], all_projects: false, host: {name: "Desk"}};
  assert.deepEqual(machine.build({...key, ...grants}), {purpose: "machine_enroll",
    target: {...key, purpose: "machine_attestation"}, machine: grants});
});

test("Needs You keeps staged references only for the current form", () => {
  const fields = [{id: "f", kind: "file", required: true}];
  const detail = {summary: {status: "open", task_id: "t"}, fields};
  assert.ok(!browserActions(detail, () => true).has("answer"));
  assert.ok(browserActions(detail, () => true, true).has("answer"));
  const draft = new PageDraft({draft: {}});
  draft.begin("a", fields);
  const ref = {object_id: "o", object_version: 2, sha256: "digest"};
  draft.add("f", [{...ref, name: "sample"}]);
  assert.deepEqual(fileAnswers(draft, fields), [{file_request_id: "f", object_refs: [ref]}]);
  draft.begin("b", fields);
  assert.deepEqual(fileAnswers(draft, fields), []);
});

test("a changed media target cannot receive a decision", async () => {
  const header = {id: "r", project_id: "p", revision: 1, state: "open", attention: [], context_attention: false,
    observed_context_token: "ctx", manifest: {id: "m", digest: "d".repeat(64)}};
  const row = {...summary, round_id: "r", target_id: "a"};
  const target = {id: "a", manifest_id: "m", candidate_ids: [], review_basis_signature: "a".repeat(64)};
  const work = {readOwner: name => name === "media_item_get" ? {...row, revision: 4, candidates: [], published: true, target} : header};
  assert.equal((await decisionBasis(work, header, row)).args.items[0].target_id, "a");
  target.id = "b";
  await assert.rejects(decisionBasis(work, header, row), /changed/);
});

test("publication follows every page, verifies one unchanged draft and stages large selections", async () => {
  const round = {id: "draft", project_id: "p", revision: 1, state: "draft", observed_context_token: "one"};
  const pages = [], stages = [];
  const work = {send(method, project, args) {
    assert.equal(method, "media_publication_preview");
    assert.equal(project, "p");
    if (args.selection_items) {
      stages.push(args.selection_items.length);
      return {result: {round, selection: {staged: "selection" + stages.length}}};
    }
    const from = Number(args.cursor ?? 0);
    pages.push(from);
    const items = Array.from({length: Math.min(50, 201 - from)}, (_, i) => ({item_id: "i" + (from + i),
      publication_ready: true, target_id: "t", review_basis_signature: "basis", expected_revision: 2}));
    return {result: {round, items, has_more: from < 200, next_cursor: String(from + 50), selection: {item_count: 201}}};
  }};
  assert.deepEqual(await publication(work, "p", round), {selection: {staged: "selection9"}});
  assert.deepEqual(pages, [0, 50, 100, 150, 200]);
  assert.deepEqual(stages, [...Array(8).fill(25), 1]);
  await assert.rejects(publication(work, "p", {...round, revision: 2}), /changed/);
});
