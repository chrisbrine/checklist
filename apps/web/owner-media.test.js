import assert from "node:assert/strict";
import {test} from "node:test";
import {createHash} from "node:crypto";
import {createHost, useHost} from "./host.js";
import {decisionForm, evidence} from "./owner-media-inspection.js";
import {lifecycleForms, linkAction} from "./owner-media-lifecycle.js";
import {header, mediaFixture, operation, project, row} from "./testing/owner-media-fixture.js";

function fixture() {
  const work = mediaFixture();
  work.sent = [];
  work.send = (...args) => work.sent.push(args);
  return work;
}

const values = {inspected: true, disposition: "accepted", winner_id: "second"};
test("decisions and adoption require exact inspection and an explicit matching winner", async () => {
  for (const adopt of [false, true]) {
    const work = fixture();
    const form = await decisionForm(header, row, adopt).next(work);
    const input = {...values, suggestion_id: "s"};
    await assert.rejects(form.run(work, {...input, inspected: false}), /Inspect/);
    await assert.rejects(form.run(work, {...input, winner_id: undefined}), /winning take/);
    if (adopt) await assert.rejects(form.run(work, {...input, winner_id: "first"}), /changed/);
    work.item.candidates[0].slots[0].text = "changed";
    await assert.rejects(form.run(work, input), /changed/);
    assert.deepEqual(work.sent, []);
  }
});

test("invalid digests, incomplete text evidence and changed candidate order cannot authorize a write", async () => {
  const work = fixture();
  const action = decisionForm(header, row);
  const form = await action.next(work);
  work.item.target.candidate_ids.reverse();
  work.item.candidates.reverse();
  await assert.rejects(form.run(work, values), /changed/);
  work.item.inline_evidence[0].sha256 = "0".repeat(64);
  await assert.rejects(action.next(work), /changed/);
  work.item.inline_evidence = [];
  await assert.rejects(action.next(work), /changed/);
  assert.deepEqual(work.sent, []);
});

test("a file must match its managed slot, pinned version, size and SHA-256, and still be opened", async t => {
  const work = fixture();
  const object_id = "11111111-2222-4333-8444-555555555555";
  const sha256 = createHash("sha256").update("abc").digest("hex");
  const slot = {object_id, slot_id: "image", object_version: 4, size: 3, sha256};
  const file = {...slot, reference_id: object_id, name: "take.png", availability: "available"};
  work.item.candidates[0].slots.push(slot);
  work.item.originals.push(file);
  work.app = {run: (_, read) => read(new AbortController().signal)};
  let bytes = "abc";
  t.after(() => useHost(null));
  useHost(Object.assign(createHost(), {fetch(path) {
    assert.ok(path.endsWith(object_id + "?object_version=4&sha256=" + sha256 + "&download=1"));
    return new Response(bytes);
  }}));
  const form = await decisionForm(header, row).next(work);
  await assert.rejects(form.run(work, values), /Inspect/);
  bytes = "abd";
  await assert.rejects(evidence(work, work.item), /changed/);
  file.object_version = 5;
  await assert.rejects(evidence(work, work.item), /changed/);
  assert.deepEqual(work.sent, []);
});

async function select(work, method, inputs) {
  const choose = lifecycleForms(header).find(form => form.method === method);
  const form = await choose.next(work, {}, project);
  return form.next(work, {...inputs, ["include:" + row.id]: true});
}

test("changed rework plans, successor decisions and linked item versions invalidate their previews", async () => {
  const work = fixture();
  const rework = await select(work, "media_rework_create", {epic_id: "epic"});
  work.preview.preview_digest = "different";
  await assert.rejects(rework.run(work), /changed/);
  const successor = await select(work, "media_round_successor", {title: "Next", ["carry:" + row.id]: true});
  work.list[0].decision_id = "replacement";
  await assert.rejects(successor.run(work), /changed/);
  const link = await linkAction(header, row).next(work, {task_id: "t"}, project);
  work.item.revision++;
  await assert.rejects(link.run(work), /changed/);
  assert.deepEqual(work.sent, []);
});

test("group previews recheck the manifest and never apply a changed command reservation", async () => {
  const work = fixture();
  const form = await select(work, "media_bulk_prepare", {disposition: "accepted"});
  work.selection.manifest_digest = "changed";
  const input = {inspected: true, winner0: "second"};
  await assert.rejects(form.run(work, input), /changed/);
  assert.equal(work.sent.length, 0);
  work.selection.manifest_digest = header.manifest.digest;
  work.completed = new Map();
  work.send = (method, _, args) => {
    work.sent.push(method);
    const result = operation(args);
    work.readFresh = () => {
      const changed = structuredClone(result);
      changed.chunk_results[0].command_id = crypto.randomUUID();
      return changed;
    };
    return {result};
  };
  await assert.rejects(form.run(work, input), /changed/);
  assert.deepEqual(work.sent, ["media_bulk_prepare"]);
});

function changedContext() {
  const work = fixture();
  const form = lifecycleForms(header).find(entry => entry.method === "media_context_reconcile");
  Object.assign(work.round, {
    attention_ids: ["att-1", "att-2"], context_attention: true,
    attention: [{id: "att-1", source_id: "src-1"}, {id: "att-2", source_id: "src-2"}],
    attention_sources: [{id: "src-1", body: "Show the lake", title: "Hidden fallback"}, {id: "src-2", body: " ", title: "Move the bridge"}],
    context_sources: [{body: "Keep the forest"}],
  });
  return {work, preview: () => form.next(work, {action: "keep", reason: "Keep the original"}, project)};
}

test("reconciliation shows the exact proposed changes and refuses changed source text before sending", async () => {
  const {work, preview} = changedContext();
  const form = await preview();
  assert.match(form.hint, /Keep the forest.*Show the lake.*Move the bridge/);
  assert.doesNotMatch(form.hint, /att-|src-|Hidden fallback/);
  work.round.attention_sources[0].body = "Remove the lake";
  await assert.rejects(form.run(work), /changed/);
  assert.deepEqual(work.sent, []);
});

test("reconciliation refuses missing, blank and unrelated proposed sources", async () => {
  for (const source of [undefined, [], [{id: "src-1", title: "Incomplete"}], [{id: "src-1", body: " "}, {id: "src-2", body: "Valid"}],
    [{id: "src-1", title: "First"}, {id: "foreign", title: "Other round"}]]) {
    const {work, preview} = changedContext();
    work.round.attention_sources = source;
    await assert.rejects(preview(), /changed/);
    assert.deepEqual(work.sent, []);
  }
});
