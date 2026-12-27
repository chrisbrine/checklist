import {button, el, note} from "./dom.js";

const choices = {accepted: "Accept", changes_requested: "Request changes", needs_look: "Needs a look", excluded: "Exclude"};
const options = object => Object.entries(object).map(([ref, title]) => ({ref, title}));
const bar = (...children) => el("div", {className: "round-actions"}, ...children);
const lines = list => list?.map(text => note(text, "round-line")) ?? [];
const list = value => value ? value.split(",") : [];

const visible = (rows, value) => rows.some(row => row.ref === value);

function select(ctx, name, label, rows, placeholder) {
  const field = el("select", {data: {key: name}, on: {change: () => ctx.update(name, field.value)}},
    placeholder && el("option", {text: placeholder, attrs: {value: ""}}),
    ...rows.map(row => el("option", {text: row.title, attrs: {value: row.ref}})));
  const value = ctx.fields[name] ?? "";
  if (value && !visible(rows, value)) {
    field.append(el("option", {attrs: {disabled: true, value}, text: "Choose again on this page"}));
  }
  field.value = value;
  return el("label", {className: "round-field"}, label, field);
}

function input(ctx, name, label, multiline = false) {
  const field = el(multiline ? "textarea" : "input", {
    data: {key: name}, attrs: multiline ? {rows: 2} : {type: "text"},
    on: {input: () => ctx.update(name, field.value)},
  });
  field.value = ctx.fields[name] ?? "";
  return el("label", {className: "round-field"}, label, field);
}

function check(ctx, name, row, label) {
  const checked = list(ctx.fields[name]).includes(row.ref);
  const key = name + "-" + row.ref;
  const box = el("input", {attrs: {type: "checkbox", checked}, data: {key}, on: {change() {
    const selected = new Set(list(ctx.fields[name]));
    if (box.checked) selected.add(row.ref);
    else selected.delete(row.ref);
    if (!box.checked && name === "successors") {
      ctx.fields.carry = list(ctx.fields.carry).filter(id => id !== row.ref).join(",");
    }
    ctx.update(name, [...selected].join(","), key);
  }}});
  return el("label", {className: "round-check"}, box, label);
}

function pager(ctx, kind) {
  const moves = ["previous", "next"].filter(move => ctx.display.moves?.includes(kind + "_" + move));
  if (!moves.length) return null;
  return bar(...moves.map(move => button(move === "next" ? "Next" : "Previous",
    () => ctx.draft("navigate", {move: kind + "_" + move}), {data: {key: kind + move}})));
}

function items(ctx, name) {
  const selected = list(ctx.fields[name]);
  const shown = ctx.display.items.filter(item => name !== "rework" || item.canRework);
  const children = shown.map(row => {
    const label = el("span", {}, row.title, el("small", {text: row.detail}));
    const carry = name === "successors" && selected.includes(row.ref) && row.canCarry;
    return el("li", {}, check(ctx, name, row, label), carry && check(ctx, "carry", row, "Carry decision"));
  });
  return el("div", {}, bar(el("strong", {text: selected.length + " selected"}),
    selected.length > 0 && button("Clear", () => {
      if (name === "successors") ctx.fields.carry = "";
      ctx.update(name, "");
    })),
  children.length ? el("ul", {className: "round-items", attrs: {"aria-label": "Round items"}}, ...children)
    : note("No eligible items on this page.", "quiet"), pager(ctx, "items"));
}

function group(ctx) {
  const {fields, display, action} = ctx;
  const modes = {items: "Items", group: "Group", all: "All matching"};
  const filters = {pending: "Pending", stale: "Stale", accepted: "Accepted", changes_requested: "Changes requested",
    needs_look: "Needs a look", excluded: "Excluded"};
  const oneGroup = fields.mode === "group";
  const canPreview = {items: fields.items, group: visible(display.groups, fields.group), all: true}[fields.mode];
  const needNote = ["changes_requested", "excluded"].includes(fields.decision);
  return [
    bar(select(ctx, "mode", "Select", options(modes)),
      fields.mode !== "items" && select(ctx, "filter", "Current decision", options(filters), "Undecided only")),
    fields.mode === "items" && items(ctx, "items"),
    oneGroup && select(ctx, "group", "Group", display.groups, "Choose a group"),
    oneGroup && !display.groups.length && note("No groups are available on this page.", "quiet"),
    oneGroup && pager(ctx, "items"),
    select(ctx, "decision", "New decision", options(choices)),
    input(ctx, "note", needNote ? "Decision note (required)" : "Decision note", true),
    action("preview_group", "Preview selection", () => !canPreview || (needNote && !fields.note.trim())),
    ctx.has("load_operation") && el("details", {attrs: {open: Boolean(fields.operation)}},
      el("summary", {text: "Resume a saved group"}), input(ctx, "operation", "Saved operation ID"),
      action("load_operation", "Load receipts", () => !fields.operation.trim())),
  ];
}

function context(ctx) {
  const {display, fields, action, has} = ctx;
  return [
    ...lines(display.context),
    action("approve_context", "Approve project context…"),
    has("approve_direction") && input(ctx, "direction", "Round direction", true),
    action("approve_direction", "Approve direction…", () => !fields.direction.trim()),
    has("keep_context") && input(ctx, "context_reason", "Reason for resolving changes", true),
    bar(action("keep_context", "Keep pinned…", () => !fields.context_reason.trim()),
      action("migrate_context", "Apply changes…", () => !fields.context_reason.trim())),
  ];
}

function links(ctx) {
  const {display, fields, action, has} = ctx;
  const missingItem = Boolean(fields.item) && !visible(display.items, fields.item);
  const open = ctx.linksOpen ?? Boolean(fields.item || fields.query || display.tickets.length);
  const editor = has("find_tickets") && el("details", {attrs: {open}, data: {links: "true"}},
    el("summary", {text: "Edit ticket links"}),
    select(ctx, "item", "Link from", display.items, "Entire round"), pager(ctx, "items"),
    bar(input(ctx, "query", "Find a ticket"), action("find_tickets", "Search")),
    select(ctx, "ticket", "Ticket", display.tickets, "Choose a ticket"), pager(ctx, "tickets"),
    bar(action("link_ticket", "Link ticket…", () => missingItem || !visible(display.tickets, fields.ticket)),
      action("clear_link", "Clear link…", missingItem)));
  return [...lines(display.links), action("send_result", "Send results…"), editor];
}

function finish({display, fields, action, has, update}) {
  const reasons = has("cancel_round") || has("delete_round");
  return [
    ...lines(display.blockers), action("close_round", "Close round…", display.blockers.length > 0),
    action("archive_round", "Archive round…"),
    reasons && input({fields, update}, "reason", "Reason", true),
    action("cancel_round", "Cancel round…", () => !fields.reason.trim(), "danger"),
    action("delete_round", "Delete round…", () => !fields.reason.trim(), "danger"),
  ];
}

function successor(ctx) {
  return [input(ctx, "title", "New draft title"), items(ctx, "successors"),
    ctx.action("create_successor", "Create follow-up…", () => !ctx.fields.title.trim() || !ctx.fields.successors)];
}

function rework(ctx) {
  return [select(ctx, "epic", "Epic", ctx.display.epics, "Choose an Epic"), pager(ctx, "epics"),
    items(ctx, "rework"), ctx.action("preview_rework", "Preview tickets", () => !visible(ctx.display.epics, ctx.fields.epic) || !ctx.fields.rework)];
}

export const sections = [
  ["group", "Group decisions", group, ["preview_group", "load_operation"]],
  ["context", "Context", context, ["approve_context", "approve_direction", "keep_context"]],
  ["successor", "Follow-up", successor, ["create_successor"]],
  ["rework", "Rework", rework, ["preview_rework"]],
  ["links", "Tickets", links, ["send_result", "find_tickets"]],
  ["finish", "Finish", finish, ["close_round", "cancel_round", "archive_round", "delete_round"]],
];

export function roundBody(ctx) {
  const {display, action} = ctx;
  if (display.preview.length) {
    return [el("h2", {text: "Review selection"}), ...lines(display.preview), pager(ctx, "preview"),
      bar(action("back", "Edit selection"), action("prepare_group", "Prepare decisions…"),
        action("create_rework", "Create or reuse tickets…"))];
  }
  if (display.receipts.length || ctx.has("check_receipt")) {
    return [el("h2", {text: "Receipts"}), ...lines(display.receipts), pager(ctx, "receipts"),
      bar(action("check_receipt", "Check receipt"), action("resume_group", "Send remaining…"),
        action("retry_failed", "Review failed items"), action("back", "Done"))];
  }
  const available = sections.filter(([, , , names]) => names.some(ctx.has));
  const current = available.find(([key]) => key === ctx.section) ?? available[0];
  if (!current) return [...lines(display.context), ...lines(display.links), ...lines(display.blockers),
    note("No actions available for this round.", "quiet")];
  const navigation = el("nav", {attrs: {"aria-label": "Manage round"}}, ...available.map(([key, label]) =>
    button(label, () => ctx.go(key), {data: {key: "nav-" + key}, attrs: {"aria-pressed": String(key === current[0])}})));
  return [navigation, ...current[2](ctx), action("edit_round", "Save draft", false, "secondary")];
}
