import assert from "node:assert/strict";
import test from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {TemporaryReadFailure} from "./read.js";
import {scopedKey} from "./routes.js";

installDom();
const {WorkspacePages, workspaceHost} = await import("./workspace-pages.js");
const {ui} = await import("./layout.js");
const project = "project-alpha";

const detail = key => ui.detailBody.querySelector('[data-key="' + key + '"]');
const click = key => detail(key).listeners.get("click")[0];
const tick = () => new Promise(resolve => setImmediate(resolve));
const shown = (first, next) => ["received_shown", {
  project_id: project, session_id: "s50", first_delivery_id: first, next_cursor: next,
}];

/** Each reply has its own mask. Like the desktop, accept only the latest one, even when its follow failed. */
function notesReader(rows, reads) {
  let mask = 0, cursor = null, offset = 0, fail = true, held;
  return {
    async read(next) {
      reads.push(next);
      if (next) {
        assert.equal(next, cursor, "crossed cursor");
        if (fail) throw new TemporaryReadFailure();
      }
      const at = next ? offset : 0, more = rows.length > at + 50;
      offset = at + 50;
      cursor = more ? "mask-" + (++mask) : null;
      const data = {rows: rows.slice(at, offset), has_more: more, next_cursor: cursor};
      if (next && held) await held;
      return {data};
    },
    recover() { fail = false; },
    hold() {
      const {promise, resolve} = Promise.withResolvers();
      held = promise;
      return () => { held = null; resolve(); };
    },
  };
}

async function follow(t, {capabilities = ["received_shown"], count = 50} = {}) {
  const calls = [], reads = [], projects = [{id: project, name: "Alpha"}];
  const host = workspaceHost({__checklistHost: {version: 1, capabilities,
    request(kind, args) { calls.push([kind, args]); }}});
  const worker = {project_id: project, id: "s50", machine_id: "mac", label: "Agent", lifecycle: "current", work: []};
  const computer = {project_id: project, id: "mac", label: "Mac", session_count: "1", sessions: [worker]};
  const note = n => ({project_id: project, session_id: worker.id, id: "d" + n, message_id: "m" + n,
    sender: "Agent", created_at: "2026-12-20T12:00:00Z", text_preview: "Private", truncated: n === 51,
    task_id: "t" + n, status_category: "active", kind: "note", delivery_state: "queued"});
  const rows = Array.from({length: count}, (_, i) => note(i + 1)), notes = notesReader(rows, reads);
  const reader = {async page(build, next, decoder) {
    if (decoder === "decodeAgentsRoster") return {data: {rows: [computer], has_more: false}};
    return notes.read(next);
  }};
  const pages = new WorkspacePages({state: {surface: "agents", projects}, reader, core: {decodeWorkspaceActivity: true},
    projectName: id => id, notify() {}, run: (lane, read) => lane.run(read)}, {host});
  t.after(() => pages.clear());
  const load = mode => pages.load({clear() {}}, {kind: "agents"}, mode);
  const toggle = () => click("note:d50")();
  await load("enter");
  const key = "session:" + scopedKey(project, worker.id);
  await ui.list.querySelector('[data-key="' + key + '"]').listeners.get("click")[0]();
  toggle();
  rows.unshift(note(0));
  await assert.rejects(load("passive"), TemporaryReadFailure);
  assert.deepEqual(reads.splice(0), [null, null, count > 50 ? "mask-2" : "mask-1"]);
  assert.deepEqual(calls, count > 50 ? [shown("d1", "mask-1")] : []);
  return {reads, calls, rows, load, toggle, note, recover: notes.recover, hold: notes.hold};
}

test("collapsing the open delivery after a timeout publishes one page, even on repeated refresh", async t => {
  const {reads, calls, rows, load, toggle, note, recover} = await follow(t);
  toggle();
  rows.unshift(note(51));
  await load("passive");
  await load("passive");
  assert.deepEqual(reads.splice(0), [null, null]);
  assert.deepEqual(calls, [shown("d51", "mask-2"), shown("d51", "mask-3")]);
  recover();
  click("received:more")();
  await tick();
  assert.deepEqual(reads, ["mask-3"]);
  assert.equal(calls.length, 2, "terminal page needs no notification");
});

test("keeping the delivery open follows it and reports only the final cursor", async t => {
  const {reads, calls, rows, load, note, recover} = await follow(t);
  rows.push(...Array.from({length: 50}, (_, i) => note(i + 52)));
  recover();
  await load("passive");
  assert.deepEqual(reads, [null, "mask-2"]);
  assert.deepEqual(calls, [shown("d0", "mask-3")]);
});

test("a host without the notification still reads the panel with no extra requests", async t => {
  const {reads, calls, load, toggle} = await follow(t, {capabilities: []});
  toggle();
  await load("passive");
  assert.deepEqual(reads, [null]);
  assert.deepEqual(calls, []);
});

test("Show more notes before Retry restarts a failed refresh and reaches the end with a fresh mask", async t => {
  const {reads, calls, recover} = await follow(t, {count: 51});
  assert.ok(detail("received:retry"));
  assert.ok(detail("note:d50"));
  assert.equal(detail("note:d0"), null);
  recover();
  const more = click("received:more");
  more();
  await tick();
  assert.deepEqual(reads, [null, "mask-3"]);
  assert.ok(detail("note:d0") && detail("note:d51"));
  assert.equal(detail("received:retry"), null);
  assert.equal(detail("received:more"), null);
  more();
  await tick();
  assert.equal(reads.length, 2, "a stale button cannot fetch beyond the end");
  assert.deepEqual(calls, [shown("d1", "mask-1")]);
});

test("repeated failure keeps the old panel until Show more publishes both pages and the next mask", async t => {
  const {reads, calls, recover, toggle, hold} = await follow(t, {count: 101});
  toggle();
  click("received:more")();
  await tick();
  assert.deepEqual(reads.splice(0), [null, "mask-3"]);
  recover();
  const release = hold();
  click("received:more")();
  await tick();
  click("received:more")();
  assert.deepEqual(reads, [null, "mask-4"], "an in-flight follow is shared");
  assert.equal(detail("note:d0"), null);
  assert.ok(detail("note:d50"));
  assert.deepEqual(calls, [shown("d1", "mask-1")]);
  release();
  await tick();
  assert.deepEqual(calls, [shown("d1", "mask-1"), shown("d0", "mask-5")]);
  assert.ok(detail("note:d99"));
  assert.equal(detail("note:d100"), null);
  click("received:more")();
  await tick();
  assert.deepEqual(reads, [null, "mask-4", "mask-5"]);
  assert.ok(detail("note:d101"));
});

test("a delayed Show more answer cannot replace a newer successful Retry", async t => {
  const {reads, calls, rows, recover, hold} = await follow(t, {count: 101});
  recover();
  const release = hold();
  click("received:more")();
  await tick();
  rows.splice(1);
  click("received:retry")();
  await tick();
  release();
  await tick();
  assert.deepEqual(reads, [null, "mask-3", null]);
  assert.ok(detail("note:d0"));
  assert.equal(detail("note:d50"), null);
  assert.equal(detail("received:more"), null);
  assert.deepEqual(calls, [shown("d1", "mask-1")]);
});
