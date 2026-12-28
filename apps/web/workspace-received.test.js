import assert from "node:assert/strict";
import test from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {TemporaryReadFailure} from "./read.js";
import {scopedKey} from "./routes.js";

installDom();
const {WorkspacePages, workspaceHost} = await import("./workspace-pages.js");
const {ui} = await import("./layout.js");
const project = "project-alpha";

async function follow(t, capabilities = ["received_shown"]) {
  const calls = [], reads = [], projects = [{id: project, name: "Alpha"}];
  const host = workspaceHost({__checklistHost: {version: 1, capabilities,
    request(kind, args) { calls.push([kind, args]); }}});
  const worker = {project_id: project, id: "s50", machine_id: "mac", label: "Agent", lifecycle: "current", work: []};
  const computer = {project_id: project, id: "mac", label: "Mac", session_count: "1", sessions: [worker]};
  const note = n => ({project_id: project, session_id: worker.id, id: "d" + n, message_id: "m" + n,
    sender: "Agent", created_at: "2026-12-20T12:00:00Z", text_preview: "Private", truncated: n === 51,
    task_id: "t" + n, status_category: "active", kind: "note", delivery_state: "queued"});
  const rows = Array.from({length: 50}, (_, i) => note(i + 1));
  let fail = true;
  const reader = {async page(build, next, decoder) {
    if (decoder === "decodeAgentsRoster") return {data: {rows: [computer], has_more: false}};
    reads.push(next);
    if (next && fail) throw new TemporaryReadFailure();
    const at = Number(next), more = rows.length > at + 50;
    return {data: {rows: rows.slice(at, at + 50), has_more: more, next_cursor: more ? String(at + 50) : null}};
  }};
  const pages = new WorkspacePages({state: {surface: "agents", projects}, reader, core: {decodeWorkspaceActivity: true},
    projectName: id => id, notify() {}, run: (lane, read) => lane.run(read)}, {host});
  t.after(() => pages.clear());
  const load = mode => pages.load({clear() {}}, {kind: "agents"}, mode);
  const toggle = () => ui.detailBody.querySelector('[data-key="note:d50"]').listeners.get("click")[0]();
  await load("enter");
  const key = "session:" + scopedKey(project, worker.id);
  await ui.list.querySelector('[data-key="' + key + '"]').listeners.get("click")[0]();
  toggle();
  rows.unshift(note(0));
  await assert.rejects(load("passive"), TemporaryReadFailure);
  assert.deepEqual(reads.splice(0), [null, null, "50"]);
  assert.deepEqual(calls, []);
  return {reads, calls, rows, load, toggle, note, recover() { fail = false; }};
}

test("collapsing the open delivery after a timeout publishes one page, even on repeated refresh", async t => {
  const {reads, calls, rows, load, toggle, note, recover} = await follow(t);
  toggle();
  rows.unshift(note(51));
  await load("passive");
  await load("passive");
  assert.deepEqual(reads.splice(0), [null, null]);
  const shown = ["received_shown", {project_id: project, session_id: "s50", first_delivery_id: "d51", next_cursor: "50"}];
  assert.deepEqual(calls, [shown, shown]);
  recover();
  ui.detailBody.querySelector('[data-key="received:more"]').listeners.get("click")[0]();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(reads, ["50"]);
  assert.equal(calls.length, 2, "terminal page needs no notification");
});

test("keeping the delivery open follows it and reports only the final cursor", async t => {
  const {reads, calls, rows, load, note, recover} = await follow(t);
  rows.push(...Array.from({length: 50}, (_, i) => note(i + 52)));
  recover();
  await load("passive");
  assert.deepEqual(reads, [null, "50"]);
  assert.deepEqual(calls, [["received_shown", {
    project_id: project, session_id: "s50", first_delivery_id: "d0", next_cursor: "100",
  }]]);
});

test("a host without the notification still reads the panel with no extra requests", async t => {
  const {reads, calls, load, toggle} = await follow(t, []);
  toggle();
  await load("passive");
  assert.deepEqual(reads, [null]);
  assert.deepEqual(calls, []);
});
