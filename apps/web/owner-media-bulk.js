import {action, field, required} from "./owner-dialog.js";
import {omission, sendDecision} from "./owner-media-desk.js";
import {choice, decisionArgs, decisionBasis, dispositions, evidence, inspectedForm, winnerField} from "./owner-media-inspection.js";
import {prepareGroup, showGroupReceipt} from "./owner-media-operation.js";
import {check, manifest, readRound, reviewRows, same, selection} from "./owner-media-snapshot.js";

const prepare = "media_bulk_prepare";

function scoped(round, row) {
  return {...row, project_id: round.project_id, round_id: round.id};
}

function eligible(work, round, rows) {
  const included = [], skipped = [];
  for (const row of rows) {
    const reason = omission(work.app, scoped(round, row));
    if (reason) skipped.push(row.title + " · " + reason);
    else included.push(row);
  }
  if (!included.length) throw new Error("No eligible items. " + skipped.join(", "));
  return {included, skipped};
}

async function groupSnapshot(work, round, rows, disposition) {
  const {included, skipped} = eligible(work, round, rows);
  const snapshot = await selection(work, round, included);
  const bases = [];
  const byID = new Map(included.map(item => [item.id, item]));
  for (const entry of snapshot) {
    const row = scoped(round, byID.get(entry.item_id));
    const basis = await decisionBasis(work, round, row);
    for (const [name, value] of Object.entries(basis.args.items[0])) check(entry[name] === value);
    same(entry.candidate_ids, basis.candidates);
    check(entry.disposition === basis.item.disposition && basis.item.owner_dispositions.includes(disposition));
    if (entry.disposition === disposition) skipped.push(entry.title + " · Already decided");
    else bases.push({...basis, title: entry.title});
  }
  if (!bases.length) throw new Error("No remaining items. " + skipped.join(", "));
  return {snapshot, bases, skipped};
}

function groupFields(bases, disposition, retry) {
  if (disposition !== "accepted") return [];
  return bases.flatMap(({candidates, title, item}, i) => {
    if (candidates.length < 2) return [];
    const prior = retry?.entries.find(entry => entry.item_id === item.id);
    const value = candidates.includes(prior?.winner_id) ? prior.winner_id : "";
    return [{...winnerField(candidates, "winner" + i, title + " · Winning take"), value}];
  });
}

async function originals(work, bases) {
  const records = [];
  for (const {item, title} of bases) {
    for (const record of await evidence(work, item)) records.push({...record, name: title + " · " + record.name});
  }
  return records;
}

const omissions = skipped => skipped.length ? " · Skipped · " + skipped.join(", ") : "";

export async function groupPreview(work, round, rows, values, retry) {
  const {disposition, note} = values;
  const before = await groupSnapshot(work, round, rows, disposition);
  const {bases, skipped} = before;
  if (retry && skipped.length) throw new Error("Retry requires every item in the failed parts." + omissions(skipped));
  const records = await originals(work, bases);
  const fields = groupFields(bases, disposition, retry);
  const form = inspectedForm(retry ? "Retry failed decisions" : "Apply group decision", prepare, fields, records, async (writer, picks) => {
    const items = bases.map(({args, candidates}, i) => ({
      ...args.items[0], ...choice({disposition, note, winner_id: picks["winner" + i]}, candidates),
    }));
    const current = await readRound(writer, round, round.project_id);
    same(before, await groupSnapshot(writer, current, rows, disposition));
    await retry?.verify(writer);
    const supersedes = retry ? {supersedes_operation_id: retry.id} : {};
    return prepareGroup(writer, current, {...manifest(current), items, disposition, ...(note ? {note} : {}), ...supersedes}, rows);
  });
  form.hint = [bases.length + " items", disposition, note].filter(Boolean).join(" · ") + omissions(skipped);
  form.present = showGroupReceipt;
  return form;
}

export function groupAction(choose) {
  const fields = [required("disposition", "Decision", [["", "Choose a decision"], ...dispositions]), field("note", "Note", "area")];
  return choose("Group decisions", prepare, fields, groupPreview);
}

function recommended(basis) {
  const {item} = basis;
  if (!["pending", "stale"].includes(item.disposition)) return null;
  const row = item.agent_suggestions.find(entry => dispositions.includes(entry.disposition));
  if (!row) return null;
  const winner_id = item.suggestions.find(entry => entry.id === row.id)?.winner_id;
  const args = decisionArgs(basis, {suggestion_id: row.id, winner_id}, true);
  const title = [item.title, row.disposition.replaceAll("_", " "), winner_id, row.note].filter(Boolean).join(" · ");
  return {basis, title, item, args};
}

async function recommendations(work, round) {
  const rows = [...(await reviewRows(work, round)).values()];
  const {included, skipped} = eligible(work, round, rows);
  const plans = [];
  for (const row of included) {
    if (!["pending", "stale"].includes(row.disposition)) continue;
    const plan = recommended(await decisionBasis(work, round, scoped(round, row)));
    if (plan) plans.push(plan);
    else skipped.push(row.title + " · No recommendation");
  }
  if (!plans.length) throw new Error("No current recommendations." + omissions(skipped));
  return {plans, skipped};
}

export function keepAll(header) {
  const method = "media_adopt_suggestion";
  return action("Keep all recommendations", method, [], undefined, {inspect: true, async next(work, _, project) {
    const round = await readRound(work, header, project);
    const before = await recommendations(work, round);
    const records = await originals(work, before.plans);
    const done = new Set();
    const form = inspectedForm("Confirm recommendations", method, [], records, async writer => {
      if (!done.size) same(before, await recommendations(writer, round));
      for (const {basis, item, args} of before.plans) {
        if (done.has(item.id)) continue;
        const reason = omission(writer.app, item);
        if (reason) throw new Error(item.title + " · " + reason);
        same(basis, await decisionBasis(writer, round, {...item, target_id: item.target.id}));
        await sendDecision(writer, basis, method, args);
        done.add(item.id);
      }
      return {result: before.plans.map(plan => "Recorded · " + plan.title).join("\n")};
    });
    form.hint = "Keep " + before.plans.length + " recommendations" + omissions(before.skipped);
    form.show = result => result.result;
    return form;
  }});
}
