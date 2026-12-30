import assert from "node:assert/strict";
import {test} from "node:test";
import {createHost, useHost} from "./host.js";
import {groupPreview, keepAll} from "./owner-media-bulk.js";
import {editChoice, mediaState} from "./owner-media-desk.js";
import {groupReceipts} from "./owner-media-operation.js";
import {entry, fence, header, mediaFixture, operation, originalItem, project} from "./testing/owner-media-fixture.js";

function candidate(i) {
  const item = originalItem();
  item.id = "item-" + i;
  item.title = "Tree " + i;
  item.target_id = item.target.id = "target-" + i;
  for (const row of item.inline_evidence) row.target_id = item.target_id;
  item.agent_suggestions[0].id = item.suggestions[0].id = "advice-" + i;
  return item;
}

function entryFor(item) {
  return {...entry, item_id: item.id, target_id: item.target_id, expected_revision: item.revision,
    review_basis_signature: item.target.review_basis_signature};
}

function plan(items, states) {
  const entries = items.map(item => ({...entryFor(item), winner_id: "first"}));
  const group = operation({...fence, disposition: "accepted", items: entries});
  group.chunk_results = states.map((state, index) => {
    const id = crypto.randomUUID(), command_id = crypto.randomUUID();
    const chunk = {state, id, command_id, items: [entries[index]]};
    if (["committed", "failed"].includes(state)) {
      chunk.receipt = {state, id, command_id, operation_id: group.id, round_id: header.id,
        selected_item_ids: [items[index].id]};
    }
    return chunk;
  });
  return group;
}

function setup(t) {
  const data = mediaFixture(), items = Array.from({length: 4}, (_, i) => candidate(i));
  const rows = items.map(({id, title, target_id, revision, disposition}) => ({id, title, target_id, revision, disposition}));
  data.values.media_item_page.rows = rows;
  const sends = [], reads = [];
  const app = {state: {}, session: {}, run: (_, run) => run(new AbortController().signal)};
  useHost(Object.assign(createHost(), {write({args, method}) {
    sends.push({args, method});
    return Response.json({});
  }, decodeReceipt: () => ({status: "succeeded"})}));
  t.after(() => useHost(null));
  function read(name, params) {
    reads.push([name, params]);
    if (name === "media_item_get") return structuredClone(items.find(item => item.id === params.item_id));
    if (name !== "media_bulk_selection") return data.readOwner(name);
    const {item_ids} = JSON.parse(Buffer.from(params.filter, "base64url"));
    const entries = items.filter(item => item_ids.includes(item.id)).map(item => ({
      ...entryFor(item), title: item.title, candidate_ids: item.target.candidate_ids, disposition: item.disposition,
    }));
    return {...data.selection, entries, selected_count: entries.length};
  }
  function send(method, scope, args, _, step, reserved) {
    sends.push({method, scope, args, step, reserved});
    if (method === "media_bulk_prepare") {
      const {supersedes_operation_id, ...intent} = args;
      const result = {...operation(intent), supersedes_operation_id, id: crypto.randomUUID()};
      data.values.media_bulk_get = result;
      return {result};
    }
    const chunk = data.values.media_bulk_get.chunk_results.find(c => c.id === args.chunk_id);
    return {result: {chunk: {id: args.chunk_id, operation_id: args.operation_id, command_id: reserved, round_id: header.id,
      state: "committed", selected_item_ids: chunk.items.map(i => i.item_id)}}};
  }
  const work = {readOwner: read, readFresh: read, app, canSend: () => true, send};
  const open = mode => groupReceipts(header, groupPreview).next(work, {mode, operation_id: data.values.media_bulk_get.id}, project);
  return {work, items, rows, data, sends, reads, open};
}

test("resume follows durable reservations and skips committed, failed and superseded chunks", async t => {
  const {data, work, items, open, sends} = setup(t);
  const group = data.values.media_bulk_get = plan(items, ["committed", "failed", "superseded", "uncommitted"]);
  const view = await open("show");
  assert.match(view.run().result, /Tree 0 · first · committed[\s\S]*Tree 1 · first · failed[\s\S]*Tree 3 · first · unsent/);
  const preview = await open("resume");
  const result = await preview.run(work);
  const last = group.chunk_results.at(-1);
  assert.deepEqual(sends, [{method: "media_bulk_apply", scope: project, args: {operation_id: group.id, chunk_id: last.id},
    step: "apply:" + last.id, reserved: last.command_id}]);
  assert.match(result.result, /Tree 3 · first · committed/);
  assert.equal(result.failed, true);
});

test("failed-only retry creates a new superseding operation based on fresh inspected revisions", async t => {
  const {data, work, items, rows, open, sends} = setup(t);
  const group = data.values.media_bulk_get = plan(items, ["committed", "failed", "superseded", "uncommitted"]);
  rows[1].revision = ++items[1].revision;
  const preview = await open("retry");
  assert.equal(preview.fields[0].value, "first");
  await assert.rejects(preview.run(work, {}), /Inspect each/);
  assert.equal(sends.length, 0);
  await preview.run(work, {inspected: true, winner0: "second"});
  assert.equal(sends.length, 2);
  assert.equal(sends[0].method, "media_bulk_prepare");
  assert.deepEqual(sends[0].args.items, [{...entryFor(items[1]), winner_id: "second"}]);
  assert.equal(sends[0].args.supersedes_operation_id, group.id);
  assert.notEqual(sends[1].args.operation_id, group.id);
  assert.notEqual(sends[1].reserved, group.chunk_results[1].command_id);
});

test("resume refuses changed reservations, mismatched receipts and changed evidence", async t => {
  const {data, work, items, open, sends} = setup(t);
  const group = data.values.media_bulk_get = plan(items, ["committed", "failed", "superseded", "uncommitted"]);
  const preview = await open("resume");
  group.chunk_results.at(-1).command_id = crypto.randomUUID();
  await assert.rejects(preview.run(work), /review changed/);
  const second = await open("resume");
  items.at(-1).target.review_basis_signature = "c".repeat(64);
  await assert.rejects(second.run(work), /review changed/);
  group.chunk_results[0].receipt.selected_item_ids = ["foreign"];
  await assert.rejects(open("resume"), /review changed/);
  assert.deepEqual(sends, []);
});

test("group preview names pending decisions and drafts, excludes both and refuses later edits", async t => {
  const {work, rows, items, sends} = setup(t);
  editChoice(mediaState(work.app, items[0]), "winner_id", "first");
  mediaState(work.app, items[1]).sent = {method: "media_decide"};
  const preview = await groupPreview(work, header, rows, {disposition: "needs_look"});
  assert.match(preview.hint, /2 items.*Tree 0 · Unsent draft.*Tree 1 · Decision pending/);
  editChoice(mediaState(work.app, items[3]), "note", "later");
  await assert.rejects(preview.run(work, {inspected: true}), /review changed/);
  assert.deepEqual(sends, []);
  const refreshed = await groupPreview(work, header, rows, {disposition: "needs_look"});
  await refreshed.run(work, {inspected: true});
  assert.deepEqual(sends[0].args.items, [entryFor(items[2])]);
});

test("keep all uses the newest current advice per waiting item, preserving different choices", async t => {
  const {work, items, sends} = setup(t);
  items[0].agent_suggestions.push({id: "older", disposition: "needs_look"});
  items[1].agent_suggestions[0].disposition = "changes_requested";
  items[1].agent_suggestions[0].note = "Fix the light";
  items[2].agent_suggestions = [];
  editChoice(mediaState(work.app, items[3]), "note", "Owner draft");
  const preview = await keepAll(header).next(work, {}, project);
  assert.match(preview.hint, /Keep 2 recommendations.*Tree 3 · Unsent draft.*Tree 2 · No recommendation/);
  await assert.rejects(preview.run(work, {}), /Inspect/);
  const result = await preview.run(work, {inspected: true});
  assert.match(result.result, /Tree 0 · accepted · second[\s\S]*Tree 1 · changes requested.*Fix the light/);
  assert.deepEqual(sends, items.slice(0, 2).map((item, i) => ({method: "media_adopt_suggestion",
    args: {...fence, items: [entryFor(item)], suggestion_id: "advice-" + i}})));
});

test("keep all refuses a replaced recommendation before sending anything", async t => {
  const {work, items, sends} = setup(t);
  const preview = await keepAll(header).next(work, {}, project);
  items[1].suggestions[0].winner_id = "first";
  await assert.rejects(preview.run(work, {inspected: true}), /review changed/);
  assert.deepEqual(sends, []);
});

test("a lost group response blocks other decisions until a scoped group lookup settles it", async t => {
  const {work, items, data, rows, open} = setup(t);
  const interrupted = {...work, send(...args) {
    if (args[0] === "media_bulk_apply") throw new Error("connection lost");
    return work.send(...args);
  }};
  const form = await groupPreview(work, header, rows, {disposition: "needs_look"});
  await assert.rejects(form.run(interrupted, {inspected: true}), /Group receipts/);
  const group = data.values.media_bulk_get;
  assert.equal(mediaState(work.app, items[0]).group, group.id);
  await assert.rejects(groupPreview(work, header, rows, {disposition: "accepted"}), /Decision pending/);
  const part = group.chunk_results[0];
  part.state = "committed";
  part.receipt = {id: part.id, command_id: part.command_id, operation_id: group.id, round_id: group.round_id,
    state: part.state, selected_item_ids: items.map(item => item.id)};
  await open("show");
  assert.equal(mediaState(work.app, items[0]).group, null);
});
