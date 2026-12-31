import {button, el} from "./dom.js";
import {ownerAllowed} from "./owner-actions.js";
import {action, field, openActions, read, required, revision} from "./owner-dialog.js";
import {decisionBasis, decisionForm, dismissFlag} from "./owner-media-inspection.js";
import {lifecycleForms, linkAction} from "./owner-media-lifecycle.js";
import {mediaState, otherDecisions} from "./owner-media-desk.js";
import {fileIntake} from "./owner-media-files.js";
import {changed, check, manifest, readItem, readRound, same} from "./owner-media-snapshot.js";

const id = required("round_id", "Round ID");
const type = required("type_id", "Review type ID");
const title = required("title", "Title");
const plan = [required("intake_id", "Intake ID"), revision()];
const itemFields = [field("metadata", "Item fields", "json"), field("candidates", "Candidates and slots", "json")];
const live = ["draft", "open"];
const available = {
  media_item_create: live, media_round_publish: live, media_round_finish: ["open"],
  media_round_link_task: live, media_round_send_result: live, media_round_cancel: live,
  media_round_archive: ["closed", "canceled"], media_round_delete: ["closed", "canceled", "archived"],
};

function lookup(label, method, fields) {
  return action(label, method, fields, undefined, {
    local: true, show: receipt => receipt.result,
    run: async (work, args, project_id) => ({result: await work.readOwner(method, {project_id, ...args})}),
  });
}

function editItem(header, row) {
  const method = "media_item_update";
  return action("Edit item", method, [], undefined, {inspect: true, async next(work) {
    const round = await readRound(work, header, row.project_id);
    const item = await readItem(work, round, row);
    const fields = [required("title", "Title", "text", item.title), ...itemFields];
    return action("Save item", method, fields, undefined, {
      hint: "Leave the fields or candidates blank to keep their current values.",
      async run(writer, values) {
        const fresh = await readRound(writer, header, row.project_id);
        same(item, await readItem(writer, fresh, row));
        return writer.send(method, row.project_id, {item_id: item.id, expected_revision: item.revision, ...values});
      },
    });
  }});
}

function decisionForms(header, row) {
  return [
    decisionForm(header, row),
    decisionForm(header, row, true),
    dismissFlag(header, row),
    action("Withdraw decision", "media_decision_withdraw", [], undefined, {
      async run(work, _, project) {
        const {item, args} = await decisionBasis(work, header, row);
        check(item.decision?.id && item.decision.id === item.last_decision_id);
        check(!["pending", "stale"].includes(item.disposition));
        args.items = [{item_id: item.id, expected_revision: item.revision, decision_id: item.decision.id}];
        return work.send("media_decision_withdraw", project, args);
      },
    }),
    linkAction(header, row), editItem(header, row),
  ];
}

export function decisionStrip(app, rounds) {
  if (!ownerAllowed(app, rounds.project)) return null;
  function decide() {
    const row = rounds.current;
    if (!row || row.missing?.length) return app.notify("Select an available item to decide.");
    const state = mediaState(app, row);
    if (state.sent || state.busy || state.group) return app.notify("Decision pending. Check its receipt before deciding again.");
    const forms = decisionForms(rounds.header.summary, row);
    openActions(app, rounds.project, row.title, forms);
  }
  const selected = rounds.current && rounds.header?.summary.state;
  return el("div", {className: "owner-strip"},
    selected === "open" ? button("Decide selected item", decide, {className: "primary"}) : null,
    selected === "draft" ? button("Edit selected item", () => {
      if (rounds.current) openActions(app, rounds.project, rounds.current.title, [editItem(rounds.header.summary, rounds.current)]);
    }) : null,
    selected === "draft" ? button("Link or unlink item", () => {
      if (rounds.current) openActions(app, rounds.project, "Ticket link", [linkAction(rounds.header.summary, rounds.current)]);
    }) : null,
    button("Manage rounds", () => app.owner.admin("rounds")),
    button("Types and intake", () => app.owner.admin("intake")), ...otherDecisions(app, rounds));
}

function samePublication(header, project, round) {
  if (header.project_id !== project || header.state !== round.state || !live.includes(header.state) || header.id !== round.id ||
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
    samePublication(result.round, project, round);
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
    samePublication(result.round, project, round);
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
    if (method === "media_round_finish") {
      check(round.state === "open");
      return work.send(method, project_id, manifest(round));
    }
    const page = await publication(work, project_id, round);
    return work.send(method, project_id, {...args, observed_context_token: round.observed_context_token, ...page});
  }});
}

export function roundForms(project_id, summary) {
  const round = [required("round_id", "Round ID", "text", summary?.id), revision(summary)];
  const reason = required("reason", "Reason", "area");
  return [
    read("Review types and rounds", "media_navigation", {project_id}),
    lookup("List rounds", "media_round_page", [required("type_id", "Review type ID", "text", summary?.type_id),
      required("state", "State", ["draft", "open", "closed", "canceled", "archived"], summary?.state), field("offset", "Offset", "number")]),
    lookup("Deletion receipt", "media_round_deletion_get", [id, field("cursor", "Next page")]),
    action("New round", "media_round_create", [title, type, field("task_id", "Linked ticket")]),
    action("Add item", "media_item_create", [round[0], title, ...itemFields]),
    lifecycle("media_round_publish", "Publish round", round),
    lifecycle("media_round_finish", "Finish round", round),
    ...lifecycleForms(summary),
    action("Link ticket", "media_round_link_task", [...round, required("task_id", "Ticket")]),
    action("Send round result", "media_round_send_result", round),
    action("Cancel round", "media_round_cancel", [...round, reason]),
    action("Archive round", "media_round_archive", round),
    action("Delete round", "media_round_delete", [...round, reason]),
  ].filter(form => !summary?.state || !available[form.method] || available[form.method].includes(summary.state));
}

export function intakeForms(project_id) {
  const typeFields = [title, field("rubric", "Rubric", "area"), field("schema", "Review fields", "json")];
  const planned = [...plan, required("plan_id", "Plan ID")];
  const show = {show: receipt => receipt.result};
  return [
    read("Review types", "media_navigation", {project_id}),
    lookup("Review type details", "media_type_get", [type]),
    action("New review type", "media_type_create", typeFields),
    action("Edit review type", "media_type_revise", [type, revision(), ...typeFields]),
    action("Adopt type revision", "media_type_adopt", [type, revision(), required("type_revision_id", "Draft revision"),
      required("observed_type_token", "Type version token")]),
    action("Enable starter", "media_type_adopt_starter", [revision(), required("starter", "Starter name")]),
    action("Retire type", "media_type_retire", [type, revision()]),
    action("Restore type", "media_type_restore", [type, revision()]),
    fileIntake(id),
    action("Preview intake", "media_intake_preview", [id, required("text", "Source list", "area"), field("mapping", "Mapping", "json")], undefined, show),
    action("Preview TSV", "media_intake_preview", [id, required("tsv", "Tab-separated rows", "area"), field("mapping", "Mapping", "json")], undefined, show),
    action("Capture intake", "media_intake_capture", [...planned, required("row_ids", "Rows", "list")], undefined, show),
    action("Revise intake", "media_intake_revise", [...plan, field("mapping", "Mapping", "json"), field("resolutions", "Resolutions", "json")], undefined, show),
    action("Confirm intake", "media_intake_confirm", [...planned, required("plan_digest", "Plan digest")]),
  ];
}
