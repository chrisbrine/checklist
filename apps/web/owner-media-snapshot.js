import {base64url} from "./routes.js";
import {textEncoder} from "./web-helpers.js";

export const changed = "The review changed. Refresh and inspect the current item.";
export const digest = value => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);

export function check(condition) {
  if (!condition) throw new Error(changed);
}

export function same(left, right) {
  const ordered = (_, value) => value && typeof value === "object" && !Array.isArray(value)
    ? Object.fromEntries(Object.keys(value).sort().map(name => [name, value[name]])) : value;
  check(JSON.stringify(left, ordered) === JSON.stringify(right, ordered));
}

export function bound(round) {
  return {round_id: round.id, expected_revision: Number(round.revision),
    observed_context_token: round.observed_context_token, manifest_id: round.manifest?.id, manifest_digest: round.manifest?.digest};
}

export function manifest(round) {
  check(round.manifest?.id && digest(round.manifest.digest));
  return bound(round);
}

export async function readRound(work, header, project_id) {
  const round = await work.readOwner("media_round_header", {project_id, round_id: header.id});
  check(round.project_id === project_id && round.id === header.id);
  if (header.state === "open" && ["closed", "archived", "canceled"].includes(round.state)) {
    throw new Error("The review changed. This round is closed.");
  }
  if (header.manifest && (round.manifest?.id !== header.manifest.id || round.manifest?.digest !== header.manifest.digest)) {
    throw new Error("The published items changed. Inspect the new set before deciding.");
  }
  check(round.state === header.state);
  check(round.observed_context_token && round.revision === Number(header.revision));
  check(Array.isArray(round.attention) && round.context_attention === Boolean(round.attention.length));
  return round;
}

export async function readItem(work, round, row) {
  const project_id = round.project_id, round_id = round.id;
  const item = await work.readOwner("media_item_get", {project_id, round_id, item_id: row.id});
  check(item.project_id === project_id && item.round_id === round_id && item.id === row.id);
  check(item.revision === Number(row.revision) && row.target_id && item.target?.id === row.target_id);
  return item;
}

export function filterParams(round, fields) {
  const filter = base64url(textEncoder.encode(JSON.stringify(fields)));
  return {project_id: round.project_id, round_id: round.id, filter};
}

export function listConfig(round) {
  const fields = round.type_revision?.schema?.fields ?? [];
  return {group_by: fields.slice(0, 2).map(field => field.id)};
}

export function checkFence(round, result) {
  for (const [key, value] of Object.entries(manifest(round))) check(result[key] === value);
}

export async function selection(work, round, rows) {
  const entries = [];
  // Keep the encoded selection below the gateway's 4 KiB query limit.
  for (let at = 0; at < rows.length; at += 40) {
    const item_ids = rows.slice(at, at + 40).map(row => row.id);
    const params = filterParams(round, {item_ids, list: listConfig(round)});
    const result = await work.readOwner("media_bulk_selection", params);
    checkFence(round, result);
    check(result.state === "open" && result.context_attention === false && result.unpublished === 0);
    check(result.selected_count === item_ids.length && result.entries.length === item_ids.length);
    const remaining = new Set(item_ids);
    for (const entry of result.entries) {
      check(remaining.delete(entry.item_id));
      entries.push(entry);
    }
  }
  return entries;
}

export async function reviewRows(work, round) {
  const params = filterParams(round, {list: listConfig(round)});
  const seen = new Set(), rows = new Map();
  let cursor;
  do {
    check(!seen.has(cursor));
    seen.add(cursor);
    const page = await work.readOwner("media_item_page", {...params, limit: 50, ...(cursor ? {cursor} : {})});
    check(page.round_id === round.id && page.has_more === Boolean(page.next_cursor));
    check(!page.has_more || page.rows.length);
    for (const row of page.rows) {
      check(row.id && row.target_id && Number.isSafeInteger(row.revision) && !rows.has(row.id));
      rows.set(row.id, row);
    }
    cursor = page.next_cursor;
  } while (cursor);
  return rows;
}
