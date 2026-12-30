import {el} from "./dom.js";
import {applicationFetch, host} from "./host.js";
import {action, field, required} from "./owner-dialog.js";
import {check, digest, manifest, readItem, readRound, same} from "./owner-media-snapshot.js";
import {readBoundedBytes} from "./read.js";
import {mediaPaths, projectSelector} from "./routes.js";
import {hexDigest, textEncoder} from "./web-helpers.js";

export const dispositions = ["accepted", "changes_requested", "needs_look", "excluded"];
const needed = "Inspect each original and confirm your review before deciding.";
const key = (candidate, slot) => JSON.stringify([candidate, slot]);

export async function decisionBasis(work, header, row) {
  const round = await readRound(work, header, row.project_id);
  check(round.state === "open" && !round.context_attention && round.id === row.round_id);
  const item = await readItem(work, round, row);
  const fence = manifest(round);
  const {id: target_id, review_basis_signature, candidate_ids} = item.target;
  check(item.published && item.target.manifest_id === fence.manifest_id && digest(review_basis_signature));
  check(Array.isArray(candidate_ids) && candidate_ids.every(Boolean) && new Set(candidate_ids).size === candidate_ids.length);
  same(candidate_ids, item.candidates.map(entry => entry.id));
  const entry = {item_id: item.id, expected_revision: item.revision, target_id, review_basis_signature};
  return {args: {...fence, items: [entry]}, candidates: candidate_ids, item, type: round.type_revision};
}

async function verify(bytes, record) {
  check(bytes.byteLength === record.size && hexDigest(await crypto.subtle.digest("SHA-256", bytes)) === record.sha256);
}

function slotsOf(item) {
  const inline = new Map(), objects = new Map();
  for (const candidate of item.candidates) {
    for (const slot of candidate.slots) {
      const id = key(candidate.id, slot.slot_id);
      if (typeof slot.text === "string") {
        check(slot.slot_id && !inline.has(id));
        inline.set(id, slot.text);
      }
      if (slot.object_id) {
        if (!objects.has(slot.object_id)) objects.set(slot.object_id, []);
        objects.get(slot.object_id).push({slot, candidate: candidate.id});
      }
    }
  }
  return {inline, objects};
}

async function texts(item, inline) {
  const result = [];
  for (const row of item.inline_evidence ?? []) {
    const id = key(row.candidate_id, row.slot_id);
    check(row.kind === "inline" && row.target_id === item.target.id && row.target_revision === item.target.revision);
    check(Number.isSafeInteger(row.target_revision) && inline.has(id));
    const text = inline.get(id);
    await verify(textEncoder.encode(text), row);
    inline.delete(id);
    result.push({name: row.candidate_id + " · " + row.slot_id, text});
  }
  check(!inline.size);
  return result;
}

function originalName(row, slots, attachments) {
  check(row.availability === "available" && row.name && Number.isSafeInteger(row.size) && row.size >= 0);
  check(Number.isSafeInteger(row.object_version) && row.object_version > 0 && digest(row.sha256));
  if (row.attachment_id) {
    check(attachments.delete(row.reference_id));
    return row.name;
  }
  check(row.object_id === row.reference_id && slots?.length);
  for (const {slot} of slots) {
    check(slot.object_version === row.object_version && slot.sha256 === row.sha256 && slot.size === row.size);
  }
  return slots.map(entry => entry.candidate).join(", ") + " · " + row.name;
}

async function original(work, item, row) {
  const path = mediaPaths.original({selector: projectSelector(item.project_id), round: item.round_id,
    item: item.id, target: item.target.id, reference: row.reference_id, version: String(row.object_version), sha256: row.sha256}, true);
  return work.app.run(work.lane, async signal => {
    const response = await host().fetch(path, {...applicationFetch, signal});
    check(response.ok);
    const bytes = await readBoundedBytes(response, row.size, signal);
    await verify(bytes, row);
    return new Blob([bytes], {type: "application/octet-stream"});
  });
}

export async function evidence(work, item) {
  const {inline, objects} = slotsOf(item);
  const records = await texts(item, inline);
  const attachments = new Set(item.target.attachment_reference_ids ?? []);
  for (const row of item.originals) {
    const name = originalName(row, objects.get(row.reference_id), attachments);
    records.push({name, file: await original(work, item, row), filename: row.name});
    if (!row.attachment_id) objects.delete(row.reference_id);
  }
  check(!attachments.size && !objects.size);
  if (!records.length) throw new Error(needed);
  return records;
}

function drawOriginal(record, dialog, pending) {
  const {name, file, text, filename} = record;
  if (!file) return el("section", {}, el("strong", {text: name}), el("pre", {className: "owner-result", text}));
  pending.add(record);
  const href = URL.createObjectURL(file);
  dialog.addEventListener("close", () => URL.revokeObjectURL(href), {once: true});
  return el("a", {text: "Inspect " + name, attrs: {href, download: filename}, on: {click: () => pending.delete(record)}});
}

export function inspectedForm(label, method, fields, records, run) {
  const pending = new Set(records.filter(record => record.file));
  return action(label, method, [...fields, required("inspected", "I inspected all the originals above", "checkbox")], undefined, {
    prepare(form, dialog) {
      form.prepend(...records.map(record => drawOriginal(record, dialog, pending)));
    },
    async run(work, {inspected, ...values}, project) {
      if (!inspected || pending.size || !records.length) throw new Error(needed);
      return run(work, values, project);
    },
  });
}

export function winnerField(ids, name = "winner_id", label = "Winning take") {
  return field(name, label, [["", "Choose a take for acceptance"], ...ids.map((id, i) => [id, "Take " + (i + 1) + " · " + id])]);
}

export function choice({disposition, note, winner_id}, candidates) {
  if (!dispositions.includes(disposition)) throw new Error("Choose a decision.");
  if (["changes_requested", "excluded"].includes(disposition) && !note?.trim()) throw new Error("Explain this decision.");
  if (note && [...note].length > 4000) throw new Error("Shorten the note to 4,000 characters.");
  if (disposition === "accepted") {
    const winner = winner_id ?? (candidates.length === 1 ? candidates[0] : undefined);
    if (!candidates.includes(winner)) throw new Error("Choose a winning take.");
    return {winner_id: winner};
  }
  return disposition === "changes_requested" && candidates.length > 1 ? {none_fit: true} : {};
}

function suggestionFields(item) {
  check(["pending", "stale"].includes(item.disposition));
  const options = item.agent_suggestions.map(row => {
    const winner = item.suggestions.find(entry => entry.id === row.id)?.winner_id;
    return [row.id, [row.disposition, winner, row.note].filter(Boolean).join(" · ")];
  });
  if (!options.length) throw new Error("No current suggestions.");
  return [required("suggestion_id", "Suggestion", [["", "Choose a suggestion"], ...options])];
}

function decisionArgs({item, candidates, args}, values, adopt) {
  const suggestion = adopt && item.agent_suggestions.find(row => row.id === values.suggestion_id);
  const {disposition, note} = adopt ? suggestion : values;
  check(item.owner_dispositions.includes(disposition));
  const selection = choice({disposition, note, winner_id: values.winner_id}, candidates);
  if (!adopt) return {...args, disposition, ...(note ? {note} : {}), ...selection};
  if (disposition === "accepted") {
    const proposed = item.suggestions.find(row => row.id === suggestion.id)?.winner_id;
    check(selection.winner_id === proposed);
  }
  return {...args, suggestion_id: suggestion.id};
}

export function decisionForm(header, row, adopt = false) {
  const method = adopt ? "media_adopt_suggestion" : "media_decide";
  const label = adopt ? "Adopt suggestion" : "Record decision";
  return action(label, method, [], undefined, {inspect: true, async next(work) {
    const basis = await decisionBasis(work, header, row);
    const {item, candidates} = basis;
    const options = dispositions.filter(value => item.owner_dispositions.includes(value));
    const fields = adopt ? suggestionFields(item) : [
      required("disposition", "Decision", [["", "Choose a decision"], ...options]), field("note", "Note", "area")];
    if (candidates.length > 1) fields.push(winnerField(candidates));
    return inspectedForm(label, method, fields, await evidence(work, item), async (writer, values) => {
      const args = decisionArgs(basis, values, adopt);
      same(basis, await decisionBasis(writer, header, row));
      return writer.send(method, row.project_id, args);
    });
  }});
}
