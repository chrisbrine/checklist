import {audienceField, ticketComposer} from "./note-composer-ticket.js";
import {archivePreview} from "./ticket-archive.js";
import {revisionDraft} from "./ticket-drafts.js";
import {linkPicker, workerPicker} from "./ticket-pickers.js";
import {captureChoices, captureInput, projectField, starterFields} from "./capture-fields.js";
export {projectField};
import {captureDraft, showCreated} from "./desktop-capture.js";
import {captureFiles, createWithFiles} from "./owner-capture.js";
import {button, el} from "./dom.js";
import {ownerAllowed} from "./owner-actions.js";
import {action, field, reason, required, revision} from "./owner-dialog.js";

const kinds = ["", "work", "bug", "asset", "playtest", "question"];
const priorities = ["normal", "urgent", "high", "low", "none"];
export const statusActions = ["queue", "defer", "block", "reopen", "cancel"];
export const assigneeFields = [required("planned_assignee", "Planned assignee", [["", "Choose an assignee"], ["unassigned", "Unassigned"], ["human", "Me"], ["agent", "Worker"]]),
  field("session_id", "Agent session"), field("assignment_reason", "Assignment reason")];

export function assignee({planned_assignee, session_id, provider, ...args}) {
  if (planned_assignee === "agent" && !session_id) throw new Error("Choose an agent session.");
  return {...args, planned_assignee: planned_assignee === "agent" ? {kind: "agent", session_id, ...(provider ? {provider} : {})} : planned_assignee};
}

const acceptanceField = rows => field("acceptance", "Acceptance criteria", "lines", rows?.map(row => row.text ?? row).join("\n"));
const epicField = id => required("epic_id", "Epic key or ID", "text", id);
const titleField = title => required("title", "Title", "text", title);
const briefField = brief => field("brief", "Brief", "area", brief);
const tagsField = ids => field("tag_ids", "Tags", "list", ids?.join(", "));

function projectChoices(app, form) {
  const picker = form.elements.namedItem("project");
  const facets = app.main?.page?.data?.tickets_page?.facets;
  for (const [field, kind] of [["epic_id", "epics"], ["triage_id", "triages"], ["tag_ids", "tags"]]) {
    const input = form.elements.namedItem(field);
    const list = el("datalist", {attrs: {id: "choices-" + field}});
    form.append(list);
    input.setAttribute("list", list.id);
    function update() {
      const rows = (facets?.[kind] ?? []).filter(row => (row.project_id ?? app.state.project) === picker.value);
      list.replaceChildren(...rows.map(row => el("option", {attrs: {value: row.id, label: row.name ?? row.title}})));
    }
    picker.addEventListener("change", () => { input.value = ""; update(); });
    update();
  }
}

export function priorityEditor(app, row) {
  const key = "priority:" + JSON.stringify([row.project_id, row.id]);
  const {writes} = app;
  const state = writes.form(key);
  const input = el("select", {attrs: {"aria-label": "Priority"}},
    ...priorities.map(value => el("option", {text: value, attrs: {value}})));
  input.value = row.priority ?? "none";
  const status = el("span", {attrs: {role: "status"}});
  const render = () => {
    status.textContent = state.message ?? "";
    input.disabled = state.busy || state.retry;
    retry.hidden = discard.hidden = !state.retry;
    retry.disabled = discard.disabled = state.busy;
  };
  const done = receipt => { if (receipt) app.owner.refresh("task_edit"); };
  const retry = button("Retry exact request", () => void writes.retry(key, render).then(done));
  const discard = button("Discard", () => { writes.discard(key); render(); });
  input.addEventListener("change", () => {
    if (!ownerAllowed(app, row.project_id) || writes.unresolved(key)) return;
    const patch = {priority: input.value};
    const args = {task_id: row.id, expected_revision: Number(row.revision), patch};
    void writes.submit(key, "task_edit", row.project_id, args, render).then(done);
  });
  render();
  return el("div", {className: "owner-strip"}, input, status, retry, discard);
}

export function capture(app, project, epic) {
  const files = [];
  let choices;
  return action("New ticket", "task_create", [
    projectField(app, project, 50), titleField(), briefField(), epicField(epic), field("triage_id", "Triage key or ID"),
    field("kind", "Kind", kinds), ...starterFields, field("priority", "Priority", priorities), field("readiness", "Readiness", ["draft", "ready"]),
    field("status", "Status", ["queue", "defer", "block"]), tagsField(), acceptanceField(),
  ], captureInput, {
    present: showCreated,
    prepare: (form, dialog, work) => {
      projectChoices(app, form);
      choices = captureChoices(app, form, work);
      const clipboard = captureFiles(form, files);
      work.capture = captureDraft(form, dialog, files, work, choices, clipboard);
    },
    async run(work, args, project) {
      if (!work.locked) await choices?.check(args.kind);
      return createWithFiles(work, args, project, files);
    },
  });
}

function edit(row, label, fields, transform = args => args) {
  return action(label, "task_edit", fields, args => ({task_id: row.id, expected_revision: Number(row.revision), patch: transform(args)}), {editRow: row});
}

export function moveEpic(ticket, from, to) {
  const fields = [
    required("task_id", "Ticket ID", "text", ticket?.id),
    required("expected_task_revision", "Ticket revision", "number", ticket?.revision),
    required("from_epic_id", "Current Epic", "text", ticket?.epic_id ?? from?.id),
    required("from_epic_revision", "Current Epic revision", "number", from?.revision),
    required("epic_id", "Destination Epic", "text", to?.id),
    required("expected_revision", "Destination revision", "number", to?.revision),
  ];
  return action("Move to Epic", "group_membership", fields, values => ({...values, kind: "epic", action: "move"}));
}

function assignment(row) {
  const known = new Map();
  const spec = edit(row, "Assign ticket", assigneeFields, args => {
    const provider = known.get(args.session_id);
    if (args.planned_assignee === "agent" && !args.assignment_reason) throw new Error("Choose a session and give an assignment reason.");
    return assignee({...args, provider});
  });
  spec.prepare = workerPicker(row, known);
  return revisionDraft(spec, row, "ticket-assignee");
}

// The server and the native editor share one brief, including the outcome.
// Keep an unstructured brief intact until the owner adds an outcome.
const boundary = "\n\nExpected outcome:\n";
function fullEditor(row, brief = "", acceptance = []) {
  const [intro, ...rest] = (brief ?? "").split(boundary);
  acceptance ??= [];
  const tags = row.tag_ids ?? row.tags?.map(t => t.id);
  const criteria = acceptanceField(acceptance);
  const fields = [titleField(row.title), briefField(intro), field("outcome", "Expected outcome", "area", rest.join(boundary)),
    criteria, field("kind", "Kind", kinds, row.kind), field("priority", "Priority", priorities, row.priority), tagsField(tags)];
  const spec = edit(row, "Edit ticket", fields, ({brief: text = "", outcome, acceptance: items, ...patch}) => {
    const combined = outcome ? text + boundary + outcome : text;
    if (combined !== (brief ?? "")) patch.brief = combined;
    if (items && items.join("\n") !== criteria.value) Object.assign(patch, preserveCriteria({acceptance: items}, acceptance));
    return patch;
  });
  return revisionDraft(spec, row, "ticket-details");
}

export function ticketForms(data) {
  const {summary: row, acceptance, brief} = data;
  const bound = args => ({task_id: row.id, expected_revision: Number(row.revision), ...args});
  const archive = row.archived ? "unarchive" : "archive";
  return {
    title: fullEditor(row, brief, acceptance),
    brief: edit(row, "Edit brief", [briefField(brief)], ({brief}) => ({brief: brief ?? ""})),
    acceptance: edit(row, "Save criteria", [acceptanceField(acceptance)], args => preserveCriteria(args, acceptance)),
    status: action("Change status", "task_transition", [field("action", "Status", statusActions), reason], bound),
    readiness: edit(row, "Set readiness", [field("readiness", "Readiness", ["ready", "draft"])]),
    priority: edit(row, "Change priority", [field("priority", "Priority", priorities, row.priority)]),
    tags: edit(row, "Change tags", [tagsField(row.tag_ids ?? row.tags?.map(t => t.id))]),
    assignee: assignment(row),
    epic: moveEpic(row),
    links: action("Link ticket", "task_link", [required("target_task_id", "Other ticket"), field("relation", "Relationship",
      [["depends_on", "Prerequisite"], ["related_to", "Related"], ["follow_up_of", "Follow-up"], ["duplicate_of", "Duplicate"]]),
    field("required", "Must finish first (leave unchecked for ordering only)", "checkbox")], args => bound({action: "add", ...args}), {prepare: linkPicker(row)}),
    unlink: action("Remove link", "task_link", [required("relation_id", "Link ID")], args => bound({action: "remove", ...args})),
    archive: action(row.archived ? "Unarchive ticket" : "Archive ticket", "task_archive", [reason], args => bound({action: archive, ...args}),
      row.archived ? {} : {next: archivePreview, hint: "Review attachment cleanup before confirming."}),
  };
}

export function messageForm({project_id, task_id, triage_id, message_id, session_id}) {
  const ticket = task_id && !message_id;
  const label = message_id ? "Correct note" : "Send note";
  return action(label, "message_send", [required("body", "Message", "area"), field("requires_action", "Owner direction · requires action", "checkbox"),
    ...(ticket ? [audienceField] : []), field("session", "Send directly to session", "text", session_id)], ({session, ...args}) => {
    if (session && args.audience) throw new Error("Choose one audience or a direct session.");
    const result = {...args, task_id, triage_id, correction_of: message_id};
    if (session) result.recipient = {kind: "session", session_id: session};
    return result;
  }, {...(ticket ? ticketComposer(project_id, task_id) : {}), draftScope: [task_id, triage_id, message_id, session_id]});
}

export function manageFile(handle, row) {
  return action("Update attachment", "attachment_update", [required("attachment_id", "Attachment", "text", handle), revision(row),
    field("description", "Description", "area", row?.description), field("action", "Action", ["describe", "keep_original", "release_own_hold", "unlink", "restore_link"])]);
}

function preserveCriteria({acceptance}, previous = []) {
  const kept = new Map();
  for (const {text, id, required_council, required_proof} of previous ?? []) {
    if (!kept.has(text)) kept.set(text, []);
    kept.get(text).push({text, id, required_council, required_proof});
  }
  return {acceptance: acceptance.map(text => kept.get(text)?.shift() ?? text)};
}
