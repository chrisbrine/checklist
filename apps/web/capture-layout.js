import {el} from "./dom.js";

function disclosure(title, ...fields) {
  return el("details", {className: "capture-section"}, el("summary", {text: title}), ...fields);
}

export function arrangeCapture(form) {
  const area = form.querySelector("fieldset");
  const input = name => form.elements.namedItem(name);
  const label = name => input(name).closest("label");
  input("title").setAttribute("data-initial-focus", "");
  input("brief").rows = 3;
  const choices = area.querySelector(".capture-choices");
  label("title").after(el("div", {className: "capture-pair"}, choices, el("div", {}, label("kind"), area.querySelector(".capture-bug"))));
  const fields = ["priority", "readiness", "status", "triage_id", "tag_ids", "acceptance"];
  const options = disclosure("Ticket options", el("div", {className: "capture-options"}, ...fields.map(label)));
  const drop = area.querySelector(".owner-drop");
  const files = disclosure("Attach files");
  while (drop.nextElementSibling) files.append(drop.nextElementSibling);
  files.children[0].after(drop);
  area.append(options, files);
  const defaults = Object.fromEntries(fields.map(key => [key, input(key).value]));
  function update() {
    const selected = fields.filter(key => input(key).value !== (defaults[key] ?? ""));
    const summary = selected.map(key => input(key).tagName === "SELECT" ? input(key).value : label(key).firstChild.textContent);
    options.querySelector("summary").textContent = ["Ticket options", ...summary].join(" · ");
    return selected.length;
  }
  form.addEventListener("input", update);
  form.addEventListener("change", update);
  form.addEventListener("checklist:restored", () => {
    options.open = Boolean(update());
    if (input("file_mode")?.value === "reference") files.open = true;
  });
}
