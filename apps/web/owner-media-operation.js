/* Durable group plans belong to the server. Store only opaque lookup IDs in
 * this tab. Every continuation reads the scoped plan and its reservations. */
import {action, required} from "./owner-dialog.js";
import {groupProgress, omission} from "./owner-media-desk.js";
import {refusal} from "./owner-media-receipts.js";
import {check, manifest, readRound, reviewRows, same, selection} from "./owner-media-snapshot.js";

const uuid = id => /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(id);
const states = ["committed", "failed", "uncommitted", "superseded"];
const key = round => JSON.stringify(["checklist.media.groups", round.project_id, round.id]);

function remembered(round) {
  try { return JSON.parse(sessionStorage.getItem(key(round))).filter(uuid); }
  catch { return []; }
}

function remember(round, id) {
  const recent = [...new Set([id, ...remembered(round)])].slice(0, 20);
  try { sessionStorage.setItem(key(round), JSON.stringify(recent)); }
  catch { /* The receipt can also be opened by its operation ID. */ }
}

function verifyPlan(operation, round, intent) {
  check(operation.project_id === round.project_id && operation.round_id === round.id && uuid(operation.id));
  check(operation.intent.round_id === round.id);
  same(operation.intent, intent);
  same(operation.selection, intent.items);
  const chunks = operation.chunk_results;
  check(chunks.length && new Set(chunks.map(c => c.command_id)).size === chunks.length);
  check(new Set(chunks.map(c => c.id)).size === chunks.length);
  for (const chunk of chunks) {
    check(uuid(chunk.command_id) && uuid(chunk.id) && chunk.items.length && states.includes(chunk.state));
    if (["committed", "failed"].includes(chunk.state)) check(chunk.receipt);
    if (chunk.receipt) verifyReceipt(chunk.receipt, chunk, operation);
  }
  same(chunks.flatMap(c => c.items), intent.items);
  const ids = intent.items.map(item => item.item_id);
  check(ids.every(Boolean) && new Set(ids).size === ids.length);
}

function verifyReceipt(receipt, chunk, operation) {
  check(receipt.id === chunk.id && receipt.command_id === chunk.command_id);
  check(receipt.operation_id === operation.id && receipt.round_id === operation.round_id);
  check(receipt.state === chunk.state || chunk.state === "superseded" && receipt.state === "failed");
  same(receipt.selected_item_ids, chunk.items.map(item => item.item_id));
}

async function lookup(work, round, operation_id, before) {
  check(uuid(operation_id));
  const found = await work.readFresh("media_bulk_get", {project_id: round.project_id, operation_id});
  check(found.id === operation_id);
  verifyPlan(found, round, before?.intent ?? found.intent);
  if (before) {
    const reservations = op => op.chunk_results.map(({id, command_id, items}) => ({id, command_id, items}));
    same(reservations(found), reservations(before));
  }
  for (const chunk of found.chunk_results) {
    if (chunk.state !== "uncommitted") groupProgress(work.app, found, chunk);
  }
  return found;
}

function checkRows(work, round, chunk, rows, resume) {
  const held = [];
  for (const entry of chunk.items) {
    const row = rows.get(entry.item_id);
    check(row?.revision === entry.expected_revision && row.target_id === entry.target_id);
    const scope = {...row, project_id: round.project_id, round_id: round.id};
    const reason = omission(work.app, scope, resume);
    if (reason) held.push(row.title + " · " + reason);
  }
  if (held.length) throw new Error(held.join("\n"));
}

function summary(operation, rows) {
  const lines = ["Group " + operation.id, operation.intent.disposition.replaceAll("_", " "), operation.intent.note];
  for (const [index, chunk] of operation.chunk_results.entries()) {
    const state = chunk.state === "uncommitted" ? "unsent" : chunk.state;
    lines.push("Part " + (index + 1) + " · " + state);
    if (chunk.receipt?.error) lines.push(refusal(chunk.receipt.error.code));
    for (const entry of chunk.items) lines.push([rows.get(entry.item_id)?.title ?? entry.item_id, entry.winner_id, state].filter(Boolean).join(" · "));
  }
  return lines.filter(Boolean).join("\n");
}

async function applyPart(work, round, operation, chunk) {
  const step = "apply:" + chunk.id;
  const args = {operation_id: operation.id, chunk_id: chunk.id};
  groupProgress(work.app, operation, chunk);
  const receipt = await work.send("media_bulk_apply", round.project_id, args, null, step, chunk.command_id);
  const result = receipt.result.chunk;
  check(["committed", "failed"].includes(result.state));
  const settled = {...chunk, state: result.state, receipt: result};
  verifyReceipt(result, settled, operation);
  groupProgress(work.app, operation, settled);
  return settled;
}

async function verifyItems(work, round, chunk) {
  const reader = {readOwner: (...args) => work.readFresh(...args)};
  const latest = await readRound(reader, round, round.project_id);
  same(manifest(latest), manifest(round));
  const entries = await selection(reader, latest, chunk.items.map(item => ({id: item.item_id})));
  const byId = new Map(entries.map(item => [item.item_id, item]));
  for (const item of chunk.items) {
    const fresh = byId.get(item.item_id);
    check(fresh.expected_revision === item.expected_revision && fresh.target_id === item.target_id);
    check(fresh.review_basis_signature === item.review_basis_signature);
    if (item.winner_id) check(fresh.candidate_ids.includes(item.winner_id));
  }
}

async function applyRemaining(work, round, operation, rows) {
  const parts = [];
  for (const original of operation.chunk_results) {
    const current = await lookup(work, round, operation.id, operation);
    const chunk = current.chunk_results.find(part => part.id === original.id);
    if (chunk.state !== "uncommitted") {
      parts.push(chunk);
      continue;
    }
    await verifyItems(work, round, chunk);
    checkRows(work, round, chunk, rows, operation.id);
    parts.push(await applyPart(work, round, operation, chunk));
  }
  const updated = {...operation, chunk_results: parts};
  return {result: summary(updated, rows), count: parts.length, failed: parts.some(c => c.state === "failed")};
}

export async function prepareGroup(work, round, args, rows) {
  const {result} = await work.send("media_bulk_prepare", round.project_id, args);
  const {supersedes_operation_id, ...intent} = args;
  verifyPlan(result, round, intent);
  if (supersedes_operation_id) check(result.supersedes_operation_id === supersedes_operation_id);
  remember(round, result.id);
  try {
    return await applyRemaining(work, round, result, new Map(rows.map(row => [row.id, row])));
  } catch (error) {
    throw new Error(error.message + " Check Group receipts to resume unsent parts. Group " + result.id);
  }
}

export function showGroupReceipt(view, receipt) {
  // One completed part needs no further action. Partial results stay open.
  if (!receipt.failed && receipt.count === 1) {
    view.app.notify(receipt.result);
    view.dialog.close();
    return;
  }
  const pre = document.createElement("pre");
  pre.className = "owner-result";
  pre.textContent = receipt.result;
  view.body.replaceChildren(pre);
  view.close.focus();
}

function uncommitted(operation) {
  return operation.chunk_results.filter(chunk => chunk.state === "uncommitted");
}

function resume(round, operation, rows, hint) {
  check(uncommitted(operation).length);
  for (const [name, value] of Object.entries(manifest(round))) check(operation.intent[name] === value);
  return action("Send remaining parts", "media_bulk_apply", [], undefined, {hint, show: result => result.result,
    async run(work) {
      same(operation, await lookup(work, round, operation.id, operation));
      const current = await reviewRows(work, round);
      for (const part of uncommitted(operation)) {
        checkRows(work, round, part, current, operation.id);
        for (const item of part.items) same(current.get(item.item_id), rows.get(item.item_id));
      }
      return applyRemaining(work, round, operation, current);
    }});
}

async function retry(work, round, operation, rows, preview) {
  const failed = operation.chunk_results.filter(chunk => chunk.state === "failed");
  if (!failed.length) throw new Error("There are no failed parts to retry.");
  const entries = failed.flatMap(chunk => chunk.items);
  const selected = entries.map(entry => rows.get(entry.item_id));
  check(selected.every(Boolean));
  const {disposition, note} = operation.intent;
  const verify = async writer => same(operation, await lookup(writer, round, operation.id, operation));
  return preview(work, round, selected, {disposition, note}, {entries, verify, id: operation.id});
}

function receiptFields(header) {
  const ids = remembered(header);
  const fields = [required("operation_id", "Group ID", "text", ids[0])];
  if (header.state === "open") fields.push(required("mode", "Action", [
    ["show", "Show receipts"], ["resume", "Resume unsent parts"], ["retry", "Retry only failures"],
  ]));
  return fields;
}

export function groupReceipts(header, preview) {
  return action("Group receipts", "media_bulk_get", receiptFields(header), undefined, {
    hint: remembered(header).join(" · "), async next(work, {operation_id, mode}, project) {
      const round = await readRound(work, header, project);
      const operation = await lookup(work, round, operation_id);
      remember(round, operation_id);
      const rows = await reviewRows(work, round);
      const hint = summary(operation, rows);
      if (mode === "resume") {
        if (!uncommitted(operation).length) throw new Error("There are no unsent parts.");
        return resume(round, operation, rows, hint);
      }
      if (mode === "retry") return retry(work, round, operation, rows, preview);
      return action("Group receipts", "media_bulk_get", [], undefined, {inspect: true, run: () => ({result: hint})});
    },
  });
}
