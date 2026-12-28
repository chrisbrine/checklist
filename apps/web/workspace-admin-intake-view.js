import {button, el, heading, note} from "./dom.js";

// IntakeDisplay v1. Only opaque refs leave a choice or row. Fields hold editable
// text, never the signed record, a file, a plan digest or the publication basis.
const headings = {
  home: "Media setup", type: "Review type", starter: "Enable a starter", adopt: "Review changes",
  round: "New draft round", item: "New draft item", links: "Link a ticket", source: "Add media",
  plan: "Check intake", ready: "Ready to publish", receipt: "Check the result",
};
const labels = {
  home: "Media setup", refresh: "Refresh", new_type: "New type", starter: "Enable starter",
  edit: "Edit or rename", review: "Review changes", retire: "Retire", restore: "Restore",
  enable_starter: "Enable starter", save_type: "Save draft", adopt: "Adopt this revision",
  new_round: "New round", create_round: "Create round", new_item: "New item", create_item: "Create item",
  open_retained_round: "View retained round", links: "Link ticket", search: "Search", link: "Link ticket", unlink: "Clear link",
  intake: "Add media", choose_files: "Choose files…", preview: "Preview intake", resume: "Resume",
  include: "Include", skip: "Skip", confirm: "Confirm plan", capture: "Capture remaining rows",
  another: "Start another intake", ready_set: "Preview publication", publish: "Publish",
  previous: "Previous", more: "Next", previous_types: "Previous types", more_types: "More types",
  previous_tickets: "Previous tickets", more_tickets: "More tickets", check_receipt: "Check receipt",
  retry_original: "Retry original",
};
const choices = {
  type: "Review type", round: "Round", state: "Round status", starter: "Starter", source: "Source",
  item: "Link to", ticket: "Ticket", intake: "Saved intake", slot: "Slot",
};
const fields = {title: "Name", definition: "Definition (JSON)", rubric: "Rubric", search: "Search this project",
  text: "Paste lines or tab-separated values", group: "Group", mapping: "Map character__animation_label__direction from filenames"};
const bar = (...children) => el("div", {className: "intake-bar"}, ...children);
const panel = (...children) => el("section", {className: "intake-panel"}, ...children);
const wrap = (title, control) => el("label", {className: "field grow"}, el("span", {text: title}), control);

function picker(view, key) {
  const name = "select_" + key;
  const options = view.display.choices[key];
  if (!view.drafts[name] || !options?.length) return;
  const select = el("select", {data: {key: name}, on: {change: event => {
    const requested = event.target.value;
    // Keep displaying the accepted slot until the desk confirms a change.
    event.target.value = options.find(option => option.selected)?.ref ?? "";
    view.select(name, requested);
  }}});
  if (!options.some(option => option.selected)) select.append(el("option", {text: "Choose…", attrs: {disabled: true, selected: true, value: ""}}));
  for (const {label, ref, selected} of options) select.append(el("option", {text: label, attrs: {value: ref, selected}}));
  return wrap(choices[key], select);
}

function input(view, key) {
  const draft = Object.keys(view.drafts).find(name => Object.hasOwn(view.drafts[name], key));
  if (!draft) return;
  const value = view.display.fields[key] ?? "";
  const lines = {definition: 10, rubric: 4, text: 7}[key];
  const data = {key: "input-" + key, field: key, draft};
  if (key === "mapping") return el("label", {className: "field check"},
    el("input", {attrs: {type: "checkbox", checked: value === "true"}, data}), fields.mapping);
  const attrs = {autocomplete: "off", spellcheck: key === "definition" ? "false" : null};
  const control = lines ? el("textarea", {attrs: {...attrs, rows: lines}, data})
    : el("input", {attrs: {...attrs, type: key === "search" ? "search" : "text"}, data});
  control.value = value;
  return wrap(fields[key], control);
}

function rows(view) {
  const editable = view.drafts.select_row;
  return el("ul", {className: "intake-rows"}, ...view.display.rows.map(row => {
    const data = {key: "row-" + row.ref};
    const attrs = {type: "button", "aria-pressed": String(row.selected)};
    const content = [el("strong", {text: row.title}), el("span", {className: "small", text: row.detail})];
    const select = () => view.select("select_row", row.ref);
    const line = editable && row.ref ? el("button", {data, attrs, on: {click: select}}, ...content) : el("div", {}, ...content);
    return el("li", {}, line, row.problem && note(row.problem, "intake-problem small"));
  }));
}

function workspace(view, action) {
  const pick = key => picker(view, key);
  return [
    panel(bar(pick("type"), action("previous_types"), action("more_types")),
      bar(action("edit"), action("review"), action("retire"), action("restore"), action("new_type"), action("starter"))),
    panel(bar(pick("state"), pick("round"), action("previous"), action("more")),
      bar(action("open_retained_round"), action("intake", true), action("new_item"), action("links"), action("ready_set"), action("new_round"))),
    bar(pick("intake"), action("resume")),
  ];
}

function contents(view, action) {
  const pick = key => picker(view, key);
  const edit = key => input(view, key);
  const page = () => bar(action("previous"), action("more"));
  switch (view.display.section) {
    case "home": return workspace(view, action);
    case "starter": return [bar(pick("starter"), edit("title")), action("enable_starter", true)];
    case "type": return [bar(edit("title"), pick("starter")), edit("definition"), edit("rubric"), action("save_type", true)];
    case "adopt": return [el("pre", {text: view.display.fields.definition}), note(view.display.fields.rubric), action("adopt", true)];
    case "round": return [pick("type"), edit("title"), action("create_round", true)];
    case "item": return [edit("title"), action("create_item", true)];
    case "links": return [bar(pick("item"), action("previous"), action("more")), bar(edit("search"), action("search")),
      bar(pick("ticket"), action("previous_tickets"), action("more_tickets")), bar(action("link", true), action("unlink"))];
    case "source": return [bar(pick("source"), action("choose_files")), edit("mapping"), edit("text"),
      rows(view), page(), action("preview", true), bar(pick("intake"), action("resume"))];
    case "plan": return [bar(action("confirm", true), action("capture", true), action("ready_set", true), action("another")),
      panel(bar(pick("slot"), edit("group"), action("include"), action("skip")), rows(view), page())];
    case "ready": return [rows(view), bar(action("publish", true), action("previous"), action("more"))];
    case "receipt": return [bar(action("check_receipt", true), action("retry_original"))];
    default: throw Error("Unknown intake section");
  }
}

export function renderIntake(view) {
  const {section, typeName, roundName, summary} = view.display;
  const action = (key, main = false) => view.proposals.includes(key) && button(labels[key], () => view.act(key),
    {className: main ? "primary" : "", data: {key}});
  const title = heading(1, headings[section], "heading");
  const context = [typeName, roundName].filter(Boolean).join("  /  ");
  return el("div", {className: "intake-view", on: {input: view.edit, keydown: view.enter}},
    bar(title, action("home"), action("refresh")),
    section !== "home" && context ? note(context, "intake-context") : null,
    summary ? note(summary, "intake-summary") : null,
    ...contents(view, action));
}
