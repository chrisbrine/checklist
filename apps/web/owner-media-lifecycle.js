import {action, field, required} from "./owner-dialog.js";
import {groupAction, groupPreview, keepAll} from "./owner-media-bulk.js";
import {groupReceipts} from "./owner-media-operation.js";
import {check, checkFence, digest, filterParams, manifest, readItem, readRound, reviewRows, same} from "./owner-media-snapshot.js";
import {paths} from "./routes.js";

function confirmation(method, label, round, args, lines, recheck) {
  return action(label, method, [], undefined, {hint: lines.filter(Boolean).join(" · "), async run(work) {
    const latest = await readRound(work, round, round.project_id);
    same(round, latest);
    await recheck?.(work, latest);
    return work.send(method, round.project_id, args);
  }});
}

function projectApproval(round) {
  const target = round.project_context_approval;
  check(round.project_context_approval_required && target?.project_id === round.project_id && target.id);
  check(Number.isSafeInteger(target.project_revision) && digest(target.sha256) && target.body);
  return confirmation("media_context_approve", "Approve this context", round, {
    kind: "project", context_id: target.id, context_sha256: target.sha256, expected_project_revision: target.project_revision,
    round_id: round.id, expected_round_revision: round.revision, observed_context_token: round.observed_context_token,
  }, [target.body]);
}

function contextText(source) {
  return [source?.body, source?.title, source?.summary].find(value => typeof value === "string" && value.trim())?.trim();
}

function contextPreview(round) {
  const {attention, attention_sources: sources, context_sources: pinned = []} = round;
  check(Array.isArray(sources) && sources.length === attention.length && Array.isArray(pinned));
  const changes = sources.map((source, index) => {
    const text = contextText(source);
    check(text && source.id && source.id === attention[index].source_id);
    return "Proposed change · " + text;
  });
  const current = pinned.map(contextText).filter(Boolean).map(text => "Current · " + text);
  return [contextText(round.project_context_approval), ...current, ...changes];
}

function reconcile(round, {reason, action}) {
  const attention_ids = round.attention.map(entry => entry?.id);
  check(Array.isArray(round.attention_ids) && attention_ids.length && new Set(attention_ids).size === attention_ids.length);
  check(attention_ids.every(id => typeof id === "string" && id.trim()));
  same([...attention_ids].sort(), [...round.attention_ids].sort());
  const args = {round_id: round.id, expected_revision: round.revision, observed_context_token: round.observed_context_token,
    attention_ids, action, reason};
  return confirmation("media_context_reconcile", "Confirm context change", round, args,
    [action, ...contextPreview(round), reason]);
}

function direction(round, {body}) {
  return confirmation("media_context_approve", "Approve direction", round,
    {kind: "direction", round_id: round.id, body}, [body]);
}

function link(round, {task_id}, item) {
  const method = item ? "media_item_link_task" : "media_round_link_task";
  const args = {round_id: round.id, expected_revision: (item ?? round).revision, task_id: task_id ?? null};
  if (item) args.item_id = item.id;
  return confirmation(method, "Update ticket link", round, args,
    [item?.title ?? round.title, task_id ? "Link to " + task_id : "Remove the ticket link"], async (work, latest) => {
      if (item) same(item, await readItem(work, latest, {...item, target_id: item.target.id}));
    });
}

export function linkAction(header, row) {
  const method = row ? "media_item_link_task" : "media_round_link_task";
  const label = row ? "Link or unlink item" : "Link or unlink round";
  return action(label, method, [field("task_id", "Ticket ID (blank removes the link)")], undefined, {
    async next(work, values, project) {
      const current = await readRound(work, header, project);
      return link(current, values, row ? await readItem(work, current, row) : null);
    },
  });
}

function successor(work, round, rows, values) {
  const {round_id: source_round_id, ...fence} = manifest(round);
  const lines = [values.title];
  const items = rows.map(row => {
    const carry = values["carry:" + row.id];
    lines.push(row.title + (carry ? " · Carry " + row.disposition : ""));
    return {item_id: row.id, ...(carry ? {carry_decision_id: row.decision_id} : {})};
  });
  const args = {...fence, source_round_id, title: values.title, items};
  return confirmation("media_round_successor", "Create follow-up round", round, args, lines, async (writer, latest) => {
    const current = await reviewRows(writer, latest);
    same(rows, rows.map(row => current.get(row.id)));
  });
}

async function reworkPlan(work, round, rows, epic_id) {
  const items = rows.map(row => ({item_id: row.id}));
  const query = {...filterParams(round, {items}), epic_id};
  const preview = await work.readOwner("media_rework_preview", query);
  checkFence(round, preview);
  check(preview.epic_id === epic_id && preview.preview_digest);
  const left = new Map(rows.map(row => [row.id, row]));
  const lines = [], selected = [];
  for (const entry of preview.items) {
    const {item_id, target_id, decision_id, expected_revision, action} = entry;
    const row = left.get(item_id);
    check(left.delete(item_id) && row.target_id === target_id && row.revision === expected_revision);
    check(decision_id && decision_id === row.decision_id && (action === "create" || action === "reuse" && entry.task_id));
    lines.push(row.title + " · " + (action === "create" ? "New draft" : "Reuse " + entry.task_id));
    selected.push({item_id, decision_id, expected_revision});
  }
  check(!left.size);
  return {preview, lines, args: {...manifest(round), epic_id, preview_digest: preview.preview_digest, items: selected}};
}

async function rework(work, round, rows, {epic_id}) {
  const plan = await reworkPlan(work, round, rows, epic_id);
  return confirmation("media_rework_create", "Create rework tickets", round, plan.args,
    [epic_id, ...plan.lines], async (writer, latest) => same(plan, await reworkPlan(writer, latest, rows, epic_id)));
}

async function epicOptions(work, project) {
  const options = [["", "Choose an Epic"]], seen = new Set();
  let cursor;
  do {
    check(!seen.has(cursor));
    seen.add(cursor);
    const page = await work.page(paths.epics(project, cursor));
    for (const row of page.rows) {
      check(row.project_id === project && row.id);
      if (!row.archived) options.push([row.id, row.title]);
    }
    cursor = page.next_cursor;
  } while (cursor);
  return options;
}

function itemOptions(method, rows) {
  const result = [];
  for (const row of rows) {
    result.push(field("include:" + row.id, row.title + " · " + row.disposition, "checkbox"));
    if (method === "media_round_successor" && row.decision_id && !["pending", "stale"].includes(row.disposition)) {
      result.push(field("carry:" + row.id, "Carry the decision on " + row.title, "checkbox"));
    }
  }
  return result;
}

function selectionAction(header, label, method, inputs, preview) {
  return action(label, method, [], undefined, {inspect: true, async next(work, _, project) {
    const round = await readRound(work, header, project);
    const all = [...(await reviewRows(work, round)).values()];
    const forRework = method === "media_rework_create";
    const rows = forRework ? all.filter(row => row.disposition === "changes_requested" && row.decision_id) : all;
    if (!rows.length) throw new Error("No eligible items in this round.");
    const fields = forRework ? [required("epic_id", "Epic", await epicOptions(work, project))] : inputs;
    return action("Preview " + label.toLowerCase(), method, [...fields, ...itemOptions(method, rows)], undefined, {
      async next(reader, values) {
        const selected = rows.filter(row => values["include:" + row.id]);
        if (!selected.length) throw new Error("Select at least one item.");
        same(round, await readRound(reader, round, project));
        return preview(reader, round, selected, values);
      },
    });
  }});
}

export function lifecycleForms(header) {
  if (!header) return [];
  const choose = (...args) => selectionAction(header, ...args);
  const context = (label, method, fields, preview) => action(label, method, fields, undefined, {
    inspect: fields.length === 0, next: async (work, values, project) => preview(await readRound(work, header, project), values),
  });
  const forms = [];
  if (["draft", "open"].includes(header.state)) {
    forms.push(linkAction(header),
      context("Review project context", "media_context_approve", [], projectApproval),
      context("New direction", "media_context_approve", [required("body", "Direction", "area")], direction),
      context("Reconcile context", "media_context_reconcile", [required("action", "Action", [["", "Choose"], "keep", "migrate"]),
        required("reason", "Reason", "area")], reconcile));
  }
  if (header.state === "open") forms.push(groupAction(choose), keepAll(header), choose("Rework", "media_rework_create", [], rework));
  if (["open", "closed"].includes(header.state)) {
    forms.push(groupReceipts(header, groupPreview), choose("Follow-up round", "media_round_successor", [required("title", "New title")], successor));
  }
  return forms;
}
