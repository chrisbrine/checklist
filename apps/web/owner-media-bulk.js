import {field, required} from "./owner-dialog.js";
import {choice, decisionBasis, dispositions, evidence, inspectedForm, winnerField} from "./owner-media-inspection.js";
import {check, checkFence, filterParams, listConfig, manifest, readRound, same} from "./owner-media-snapshot.js";

const prepare = "media_bulk_prepare";
const uuid = id => /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(id);

async function selection(work, round, rows) {
  const item_ids = rows.map(row => row.id);
  const params = filterParams(round, {item_ids, list: listConfig(round)});
  const result = await work.readOwner("media_bulk_selection", params);
  checkFence(round, result);
  check(result.state === "open" && result.context_attention === false && result.unpublished === 0);
  check(result.selected_count === item_ids.length && result.entries.length === item_ids.length);
  const remaining = new Set(item_ids);
  for (const entry of result.entries) check(remaining.delete(entry.item_id));
  return result;
}

async function groupSnapshot(work, round, rows, disposition) {
  const snapshot = await selection(work, round, rows);
  const bases = [], skipped = [];
  for (const entry of snapshot.entries) {
    const row = rows.find(item => item.id === entry.item_id);
    const scope = {...row, project_id: round.project_id, round_id: round.id};
    const basis = await decisionBasis(work, round, scope);
    for (const [name, value] of Object.entries(basis.args.items[0])) check(entry[name] === value);
    same(entry.candidate_ids, basis.candidates);
    check(entry.disposition === basis.item.disposition && basis.item.owner_dispositions.includes(disposition));
    if (entry.disposition === disposition) skipped.push(entry.title);
    else bases.push({...basis, title: entry.title});
  }
  if (!bases.length) throw new Error("Every selected item already has this decision.");
  return {snapshot, bases, skipped};
}

function operationChunks(operation, round, args) {
  check(operation.project_id === round.project_id && operation.round_id === round.id && uuid(operation.id));
  same(operation.intent, args);
  same(operation.selection, args.items);
  const chunks = operation.chunk_results;
  check(chunks.length && new Set(chunks.map(c => c.command_id)).size === chunks.length);
  check(new Set(chunks.map(c => c.id)).size === chunks.length);
  for (const chunk of chunks) check(uuid(chunk.command_id) && uuid(chunk.id) && chunk.items.length);
  same(chunks.flatMap(c => c.items), args.items);
  return chunks;
}

function confirmChunk(receipt) {
  if (receipt.result.chunk.state !== "committed") throw new Error("Some decisions failed. Refresh and review the remaining items.");
}

async function applyGroup(work, round, args) {
  const project_id = round.project_id;
  const {result} = await work.send(prepare, project_id, args);
  const chunks = operationChunks(result, round, args);
  const operation_id = result.id;
  for (const chunk of chunks) {
    const step = "apply:" + chunk.id;
    if (work.completed.has(step)) {
      confirmChunk(work.completed.get(step));
      continue;
    }
    const current = await work.readFresh("media_bulk_get", {project_id, operation_id});
    check(current.id === operation_id);
    const found = operationChunks(current, round, args).find(c => c.id === chunk.id);
    check(found?.command_id === chunk.command_id);
    same(found.items, chunk.items);
    if (found.state === "committed") continue;
    check(found.state === "uncommitted");
    const receipt = await work.send("media_bulk_apply", project_id, {operation_id, chunk_id: chunk.id}, null, step, chunk.command_id);
    confirmChunk(receipt);
  }
}

function groupFields(bases, disposition) {
  if (disposition !== "accepted") return [];
  return bases.flatMap(({candidates, title}, i) => candidates.length > 1 ?
    [winnerField(candidates, "winner" + i, title + " · Winning take")] : []);
}

export async function groupPreview(work, round, rows, values) {
  const {disposition, note} = values;
  const before = await groupSnapshot(work, round, rows, disposition);
  const {bases, skipped} = before;
  const records = [];
  for (const {item, title} of bases) {
    for (const record of await evidence(work, item)) records.push({...record, name: title + " · " + record.name});
  }
  const form = inspectedForm("Apply group decision", prepare, groupFields(bases, disposition), records, async (writer, picks) => {
    const items = bases.map(({args, candidates}, i) => ({
      ...args.items[0], ...choice({disposition, note, winner_id: picks["winner" + i]}, candidates),
    }));
    const current = await readRound(writer, round, round.project_id);
    same(before, await groupSnapshot(writer, current, rows, disposition));
    return applyGroup(writer, current, {...manifest(current), items, disposition, ...(note ? {note} : {})});
  });
  const skippedText = skipped.length ? " · Already decided and skipped: " + skipped.join(", ") : "";
  form.hint = [bases.length + " items", disposition, note].filter(Boolean).join(" · ") + skippedText;
  return form;
}

export function groupAction(choose) {
  const fields = [required("disposition", "Decision", [["", "Choose a decision"], ...dispositions]), field("note", "Note", "area")];
  return choose("Group decisions", prepare, fields, groupPreview);
}
