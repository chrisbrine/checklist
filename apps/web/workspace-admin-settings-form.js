import {button, el, heading, note} from "./dom.js";
import {maxDraftBytes, utf8Bytes} from "./workspace-admin-controller.js";

// Settings display v1. A group can own one complete draft. Its fields are text, multiline
// text, checkboxes or native selects. Actions have a caption and an opaque desk control name.
// Records, revisions, file choices and the contents of confirmations belong to the Mac.
function fieldControl(field) {
  const {name, kind, value, choices} = field;
  const common = {name, autocomplete: "off"};
  if (kind === "choice") {
    return el("select", {attrs: common}, ...choices.map(option =>
      el("option", {text: option.label, attrs: {value: option.value, selected: option.value === value}})));
  }
  if (kind === "check") return el("input", {attrs: {...common, type: "checkbox", checked: value === "true"}});
  if (kind === "long") return el("textarea", {attrs: {...common, rows: 4}, text: value});
  return el("input", {attrs: {...common, type: "text", value, inputmode: kind === "number" ? "numeric" : null}});
}

function fieldView(field, draft, change) {
  const input = fieldControl(field);
  input.dataset.key = draft + "." + field.name;
  input.addEventListener("input", () => {
    input.setCustomValidity("");
    change(field.name);
  });
  const check = field.kind === "check";
  return el("label", {className: check ? "ps-check" : "ps-field", data: {kind: field.kind}},
    check && input, el("span", {text: field.label}), !check && input);
}

function readFields(node, limits) {
  const fields = {};
  for (const input of node.querySelectorAll("[name]")) {
    input.setCustomValidity("");
    const value = input.type === "checkbox" ? String(input.checked) : input.value;
    const limit = limits[input.name];
    if (!Number.isInteger(limit) || Object.hasOwn(fields, input.name)) throw Error();
    if (utf8Bytes(value) > limit) {
      input.disabled = false;
      input.setCustomValidity("Shorten this value to fit.");
      input.reportValidity();
      return null;
    }
    fields[input.name] = value;
  }
  if (Object.keys(fields).length !== Object.keys(limits).length) throw Error();
  if (utf8Bytes(JSON.stringify(fields)) > maxDraftBytes) {
    const input = node.querySelector("[name]");
    input.disabled = false;
    input.setCustomValidity("Shorten the combined text in this section.");
    input.reportValidity();
    return null;
  }
  return fields;
}

function actionButton(action, press, active) {
  const {name, label, tone} = action;
  const className = ["primary", "danger"].includes(tone) ? tone : "";
  return button(label, event => {
    if (event.detail < 2 && event.currentTarget.isConnected) press(name);
  }, {className, data: {key: name}, attrs: {"aria-current": active ? "page" : null}});
}

function section(group, page) {
  const {title, detail, draft, fields = [], actions = []} = group;
  const node = el("section", {className: "ps-section", attrs: {"aria-label": title}}, heading(2, title));
  if (detail) node.append(note(detail, "ps-detail"));
  if (fields.length && draft && Object.hasOwn(page.snapshot.drafts, draft)) {
    const change = field => page.change(draft, field, () => readFields(node, page.snapshot.drafts[draft]));
    node.append(el("div", {className: "ps-fields"}, ...fields.map(field => {
      const value = page.restored?.get(draft + "." + field.name);
      if (value === undefined || value === field.value) return fieldView(field, draft, change);
      change(field.name);
      return fieldView({...field, value}, draft, change);
    })));
  }
  const offered = actions.filter(page.offered);
  if (offered.length) node.append(el("div", {className: "ps-actions"}, ...offered.map(a => actionButton(a, page.press))));
  return node;
}

export function settingsView(snapshot, change, press, restored) {
  const {title, sections, groups, section: selected} = snapshot.display;
  const offered = action => snapshot.proposals.includes(action.name);
  const links = sections.filter(offered).map(item => actionButton(item, press, item.name === selected));
  const page = {snapshot, offered, change, press, restored};
  const body = groups.map(group => section(group, page));
  return el("div", {className: "ps-body"}, heading(1, title),
    links.length > 0 && el("nav", {className: "ps-nav", attrs: {"aria-label": "Project settings"}}, ...links),
    ...(body.length ? body : [note("No settings are available here.")]));
}
