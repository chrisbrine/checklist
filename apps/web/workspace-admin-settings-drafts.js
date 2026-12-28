import {button, el, heading, note} from "./dom.js";

// The native encoder may reorder dictionary keys. Array order, selection, target
// captions, surrounding facts and all untouched values must still match exactly.
function stableJSON(value) {
  return JSON.stringify(value, (_, item) => {
    if (!item || typeof item !== "object" || Array.isArray(item)) return item;
    return Object.fromEntries(Object.keys(item).sort().map(key => [key, item[key]]));
  });
}

export function matches(before, after, name, values) {
  if (name === "select_kind") return false;
  if (stableJSON(before.drafts) !== stableJSON(after.drafts) ||
      stableJSON(before.proposals) !== stableJSON(after.proposals)) return false;
  const display = structuredClone(before.display);
  if (name) {
    const group = display.groups.find(group => group.draft === name);
    for (const field of group.fields) field.value = values[field.name];
  }
  return stableJSON(display) === stableJSON(after.display);
}

export function collect(content, before, pending) {
  const entries = [];
  for (const group of before.display.groups) {
    const fields = pending.get(group.draft);
    if (!fields) continue;
    for (const field of group.fields) {
      if (!fields.has(field.name)) continue;
      const key = group.draft + "." + field.name;
      const input = [...content.querySelectorAll("[name]")].find(node => node.dataset.key === key);
      if (!input) continue;
      const text = input.type === "checkbox" ? String(input.checked) : input.value;
      const label = group.title + " · " + field.label;
      entries.push({key, text, label, value: input.selectedOptions?.[0]?.label ?? text});
    }
  }
  return entries;
}

// Never put an old value into a new target. Offer a local, selectable copy of the
// unsent text, labelled with its original group, until the user dismisses it.
export function recovery(entries, dismiss) {
  if (!entries.length) return null;
  const notes = entries.map(({label, value}) => el("label", {className: "ps-field"}, el("span", {text: label}),
    el("textarea", {text: value, attrs: {readonly: true, rows: 2}})));
  const panel = el("section", {className: "ps-section"}, heading(2, "Your earlier edits"),
    note("Check these against the current settings before copying them back.", "ps-detail"),
    ...notes, button("Dismiss earlier edits", () => { dismiss(); panel.remove(); }));
  return panel;
}
