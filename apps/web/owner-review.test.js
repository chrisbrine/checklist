import assert from "node:assert/strict";
import {test} from "node:test";
import {valueOf} from "./owner-dialog.js";
import {confirmDrafts, draftEvents, requestKey} from "./owner-drafts.js";
import {groupForms} from "./owner-group-forms.js";
import {integrationForms} from "./owner-integrations-forms.js";
import {link, project} from "./testing/owner-media-fixture.js";

function triageFixture() {
  const triage = {project_id: project, id: "group", revision: "2", member_count: "2"};
  const rows = ["first", "second"].map((id, i) => ({id, project_id: project, revision: String(i + 1)}));
  const cursors = {first: "one", second: "two"}, sent = [];
  const statuses = ["active", "review", "queued", "done"].map(id => ({id, category: id, name: id}));
  const work = {
    page(path) {
      if (path.endsWith("/taxonomy")) return {item: {project_id: project, statuses}};
      const last = path.includes("cursor=next");
      return {triage, rows: [rows[Number(last)]], next_cursor: last ? null : "next", has_more: !last};
    },
    readOwner(name, {project_id, task_id: id}) {
      assert.equal(name, "task_context");
      return {project_id, task: {id, revision: Number(rows.find(r => r.id === id).revision)}, direction_cursor: cursors[id]};
    },
    send(...args) { sent.push(args); },
  };
  const form = groupForms("triage", triage, [rows[0]]).status;
  return {work, rows, form, cursors, sent};
}

async function preview(fixture, target_status_id = "done") {
  const {form, work} = fixture;
  const picker = await form.next(work, {}, project);
  assert.deepEqual(picker.fields[0].type.map(pair => pair[0]), ["", "queued", "done"]);
  return picker.next(work, {target_status_id, reason: "Reviewed"});
}

test("Triage Done binds every member, including later pages, to its current direction cursor", async () => {
  const fixture = triageFixture();
  const form = await preview(fixture);
  await form.run(fixture.work);
  assert.deepEqual(fixture.sent, [["triage_transition", project, {triage_id: "group", expected_revision: 2,
    target_status_id: "done", expected_member_revisions: {first: 1, second: 2}, expected_direction_cursors: fixture.cursors, reason: "Reviewed"}]]);
});

test("stale, blank or missing direction cursors and changed membership refuse before a write", async () => {
  for (const change of [f => { f.cursors.first = "changed"; }, f => { delete f.cursors.second; },
    f => { f.cursors.second = " "; }, f => { f.rows[1].id = "first"; }, f => { f.rows[1].revision = "7"; }]) {
    const fixture = triageFixture();
    const form = await preview(fixture);
    change(fixture);
    await assert.rejects(form.run(fixture.work), /changed/);
    assert.equal(fixture.sent.length, 0);
  }
});

test("a nonterminal transition needs complete revisions but no directions", async () => {
  const fixture = triageFixture();
  fixture.work.readOwner = () => assert.fail("unexpected direction read");
  await (await preview(fixture, "queued")).run(fixture.work);
  assert.equal(fixture.sent[0][2].expected_direction_cursors, undefined);
});

const integrations = () => integrationForms({state: {projects: [{id: project, writable_actions: ["*"]}]}}, project);
test("integration link fields start at the chosen revision and unrelated edits preserve webhook settings", async () => {
  const open = integrations().find(form => form.method === "integration_link_edit");
  const work = {readOwner: () => ({links: [link]})};
  await assert.rejects(open.next(work, {link_id: link.id}, "different"));
  const form = await open.next(work, {link_id: link.id}, project);
  const initial = Object.fromEntries(form.fields.map(input => [input.name, input.value]));
  assert.equal(initial.enable_webhook, true);
  assert.equal(initial.activity_notes_enabled, false);
  assert.throws(() => form.build(initial));
  for (const patch of [{per_run_cap: 20}, {enable_webhook: false}]) {
    assert.deepEqual(form.build({...initial, ...patch}), {link_id: link.id, expected_revision: link.revision, ...patch});
  }
});

test("check intervals accept fractional hours, enforce both bounds and leave blank off", () => {
  const schedule = integrations().find(form => form.method === "integration_settings_save");
  const hours = value => valueOf({value}, schedule.fields[1]);
  for (const value of ["0.1", "0.5", "720"]) assert.equal(hours(value), Number(value));
  for (const value of ["0", "0.05", "721"]) assert.throws(() => hours(value));
  assert.equal(schedule.build({integration_check_interval_hours: hours("")}).integration_check_interval_hours, null);
});

test("optional native drafts restore distinct fields and clear only the text that was confirmed", async t => {
  const old = globalThis.window;
  t.after(() => { globalThis.window = old; });
  const stored = new Map(), name = JSON.stringify;
  globalThis.window = {checklistDrafts: {
    get: key => stored.get(name(key)),
    set: (key, text) => stored.set(name(key), text),
    clear: (key, text) => { if (stored.get(name(key)) === text) stored.delete(name(key)); },
  }};
  const summary = {project_id: project, id: "request", revision: 2};
  const keys = ["a", "b"].map(id => requestKey(summary, id));
  assert.notDeepEqual(keys[0], requestKey({...summary, revision: 3}, "a"));
  for (const key of keys) {
    let current = "";
    stored.set(name(key), key[3]);
    const events = draftEvents(key, () => current, text => { current = text; });
    const currentTarget = {dataset: {draftKey: name(key)}, isConnected: true};
    await events.focus({currentTarget});
    assert.equal(current, key[3]);
    if (key[3] === "a") events.input({currentTarget: {value: "later"}});
  }
  confirmDrafts({method: "human_request_answer", projectId: project, args: {request_id: "request", expected_revision: 2,
    answers: [{question_id: "a", text: "a"}, {question_id: "b", text: "b"}]}});
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual([...stored.entries()], [[name(keys[0]), "later"]]);
});
