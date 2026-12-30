import {button, el} from "./dom.js";
import {ownerAllowed} from "./owner-actions.js";
import {action, field, openActions, read, required, revision} from "./owner-dialog.js";

const changed = "The review changed. Refresh and inspect the current item.";
const id = required("round_id", "Round ID");
const type = required("type_id", "Review type ID");
const title = required("title", "Title");
const plan = [required("intake_id", "Intake ID"), revision()];
const note = field("note", "Note", "area");

function target(item) {
  const {id: target_id, review_basis_signature} = item.target;
  if (!target_id || !review_basis_signature) throw new Error(changed);
  return {item_id: item.id, expected_revision: Number(item.revision), target_id, review_basis_signature};
}

function bound(round) {
  return {round_id: round.id, expected_revision: Number(round.revision),
    observed_context_token: round.observed_context_token, manifest_id: round.manifest?.id, manifest_digest: round.manifest?.digest};
}

function currentRound(round, row, header) {
  return Boolean(round.observed_context_token) && round.project_id === row.project_id && round.id === header.id && round.id === row.round_id &&
    String(round.revision) === String(header.revision) && round.state === "open" && !round.attention?.length;
}

export async function decisionBasis(work, header, row) {
  const params = {project_id: row.project_id, round_id: row.round_id};
  const round = await work.readOwner("media_round_header", params);
  const item = await work.readOwner("media_item_get", {...params, item_id: row.id});
  if (!currentRound(round, row, header) || round.id !== item.round_id) throw new Error(changed);
  if (item.project_id !== row.project_id || item.id !== row.id || item.target?.id !== row.target_id ||
      String(item.revision) !== String(row.revision) || !round.manifest?.id || item.target.manifest_id !== round.manifest.id) {
    throw new Error(changed);
  }
  return {args: {...bound(round), items: [target(item)]}, candidates: item.target.candidate_ids};
}

function decision(label, method, fields, header, row) {
  return action(label, method, fields, undefined, {hint: row.title, run: async (work, values, project) => {
    const {args, candidates} = await decisionBasis(work, header, row);
    if (method === "media_suggestion_dismiss") return work.send(method, project, {round_id: row.round_id, ...values});
    if (values.disposition === "accepted") {
      const winner = candidates[Number(values.take ?? 1) - 1];
      if (!winner) throw new Error("Choose a take on this item.");
      values.winner_id = winner;
    }
    if (values.disposition === "changes_requested" && candidates.length > 1) values.none_fit = true;
    delete values.take;
    return work.send(method, project, {...args, ...values});
  }});
}

function decisionForms(header, row) {
  const suggestion = required("suggestion_id", "Suggestion ID");
  const choose = field("disposition", "Decision", ["accepted", "changes_requested", "needs_look", "excluded"]);
  return [
    decision("Record decision", "media_decide", [choose, field("take", "Winning take number", "number", 1), note], header, row),
    decision("Adopt suggestion", "media_adopt_suggestion", [suggestion], header, row),
    decision("Dismiss suggestion", "media_suggestion_dismiss", [suggestion], header, row),
    decision("Withdraw decision", "media_decision_withdraw", [], header, row),
  ];
}

export function decisionStrip(app, rounds) {
  if (!ownerAllowed(app, rounds.project)) return null;
  function decide() {
    const row = rounds.current;
    if (!row || row.missing?.length) return app.notify("Select an available item to decide.");
    const forms = decisionForms(rounds.header.summary, row);
    openActions(app, rounds.project, row.title, forms);
  }
  return el("div", {className: "owner-strip"},
    rounds.header?.summary.state === "open" ? button("Decide selected item", decide, {className: "primary"}) : null,
    button("Manage rounds", () => app.owner.admin("rounds")),
    button("Types and intake", () => app.owner.admin("intake")));
}

function sameDraft(header, project, round) {
  if (header.project_id !== project || header.state !== "draft" || header.id !== round.id ||
      Number(header.revision) !== Number(round.revision) || header.observed_context_token !== round.observed_context_token) {
    throw new Error(changed);
  }
}

function collect(items, seen, rows) {
  for (const row of rows) {
    const {item_id, target_id, expected_revision, review_basis_signature} = row;
    if (!item_id || seen.has(item_id)) throw new Error(changed);
    seen.add(item_id);
    if (!row.publication_ready) continue;
    if (!target_id || !review_basis_signature || !expected_revision) throw new Error(changed);
    items.push({item_id, target_id, expected_revision: Number(expected_revision), review_basis_signature});
  }
}

async function stageSelection(work, project, round, items) {
  let selection_cursor;
  for (let start = 0; start < items.length; start += 25) {
    const args = {round_id: round.id, selection_cursor, selection_items: items.slice(start, start + 25)};
    const {result} = await work.send("media_publication_preview", project, args, null, "stage:" + start);
    sameDraft(result.round, project, round);
    selection_cursor = result.selection?.staged;
    if (!selection_cursor) throw new Error(changed);
  }
  return {selection: {staged: selection_cursor}};
}

export async function publication(work, project, round) {
  const items = [], seen = new Set(), cursors = new Set();
  let cursor;
  while (!cursors.has(cursor)) {
    cursors.add(cursor);
    const args = {round_id: round.id, cursor, limit: 50};
    const {result} = await work.send("media_publication_preview", project, args, null, "page:" + cursors.size);
    sameDraft(result.round, project, round);
    collect(items, seen, result.items);
    if (result.has_more === false) {
      if (!items.length || Number(result.selection?.item_count) !== items.length) throw new Error(changed);
      return items.length <= 200 ? {items} : stageSelection(work, project, round, items);
    }
    cursor = result.next_cursor;
    if (!cursor || !result.items.length) throw new Error(changed);
  }
  throw new Error(changed);
}

function lifecycle(method, label, fields) {
  return action(label, method, fields, undefined, {run: async (work, args, project_id) => {
    const {round_id, expected_revision} = args;
    const round = await work.readOwner("media_round_header", {project_id, round_id});
    if (round.id !== round_id || round.project_id !== project_id || Number(round.revision) !== expected_revision) throw new Error(changed);
    if (method === "media_round_finish") return work.send(method, project_id, bound(round));
    const page = await publication(work, project_id, round);
    return work.send(method, project_id, {...args, observed_context_token: round.observed_context_token, ...page});
  }});
}

export function roundForms(project_id, summary) {
  const round = [required("round_id", "Round ID", "text", summary?.id), revision(summary)];
  const reason = required("reason", "Reason", "area");
  return [
    read("List rounds", "media_round_list", {project_id}),
    action("New round", "media_round_create", [title, type, field("task_id", "Linked ticket")]),
    action("Add item", "media_item_create", [id, title]),
    lifecycle("media_round_publish", "Publish round", round),
    lifecycle("media_round_finish", "Finish round", round),
    action("Link ticket", "media_round_link_task", [...round, required("task_id", "Ticket")]),
    action("Send round result", "media_round_send_result", round),
    action("Cancel round", "media_round_cancel", [...round, reason]),
    action("Archive round", "media_round_archive", round),
    action("Delete round", "media_round_delete", [...round, reason]),
  ];
}

export function intakeForms(project_id) {
  const typeFields = [title, field("rubric", "Rubric", "area"), field("schema", "Review fields", "json")];
  const planned = [...plan, required("plan_id", "Plan ID")];
  const show = {show: receipt => receipt.result};
  return [
    read("Review types", "media_type_list", {project_id}),
    action("New review type", "media_type_create", typeFields),
    action("Edit review type", "media_type_revise", [type, revision(), ...typeFields]),
    action("Adopt type revision", "media_type_adopt", [type, revision(), required("type_revision_id", "Draft revision"),
      required("observed_type_token", "Type version token")]),
    action("Enable starter", "media_type_adopt_starter", [revision(), required("starter", "Starter name")]),
    action("Retire type", "media_type_retire", [type, revision()]),
    action("Restore type", "media_type_restore", [type, revision()]),
    action("Preview intake", "media_intake_preview", [id, field("text", "Source list", "area"), field("mapping", "Mapping", "json")], undefined, show),
    action("Capture intake", "media_intake_capture", [...planned, required("row_ids", "Rows", "list")], undefined, show),
    action("Revise intake", "media_intake_revise", [...plan, field("mapping", "Mapping", "json"), field("resolutions", "Resolutions", "json")], undefined, show),
    action("Confirm intake", "media_intake_confirm", [...planned, required("plan_digest", "Plan digest")]),
  ];
}
