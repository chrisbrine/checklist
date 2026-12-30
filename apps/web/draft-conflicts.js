import {el, button} from "./dom.js";

// Keep the original field editable. Only a deliberate choice against the exact
// displayed snapshot may replace it and retire the other saved alternatives.
const conflicts = new Map();

export function conflictNotice(name, message, target) {
  const conflict = conflicts.get(name);
  const node = target ?? el("div", {className: "form-status warning", attrs: {role: "alert"},
    data: {draftWarning: name}});
  node.hidden = !message && !conflict;
  node.textContent = message;
  if (!conflict) return node;
  const {snapshot, choose} = conflict;
  const options = [snapshot.text ?? "", ...new Set(Object.values(snapshot.alternatives))];
  const choices = options.map((text, index) => el("div", {},
    el("pre", {text: text || "(empty)"}),
    button(index === 0 ? "Keep saved draft" : "Keep this edit", () => choose(text))));
  node.append(el("details", {}, el("summary", {text: "Compare drafts and choose one"}), ...choices));
  return node;
}

export function conflict(name, snapshot, choose) {
  if (snapshot) conflicts.set(name, {snapshot, choose});
  else conflicts.delete(name);
}
