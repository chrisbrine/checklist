import {button, el, note} from "./dom.js";
import {action, openActions, required} from "./owner-dialog.js";
import {exactRevision} from "./work-context.js";

export const digest = /^[0-9a-f]{64}$/;
export const resultOf = receipt => receipt.result;

export function integer(name, label, value, min = 1, max = Number.MAX_SAFE_INTEGER) {
  return {...required(name, label, "number", value), min, max, step: 1};
}

export function inspect(label, method, run, present) {
  return action(label, method, [], undefined, {inspect: true, run, present});
}

export function detail(title, value) {
  return el("details", {}, el("summary", {text: title}),
    el("pre", {className: "owner-result", text: JSON.stringify(value, null, 2), attrs: {tabindex: 0}}));
}

// Replace the previous view. Its work and abort lane are released by the dialog close handler.
export function follow(view, spec, label = spec.label) {
  return button(label, () => {
    if (!view.dialog.open) return;
    view.dialog.close();
    openActions(view.app, view.project, spec.label, [spec]);
  }, {className: "owner-option"});
}

export function settingsStep(label, build) {
  return action(label, "project_settings_get", [], undefined, {
    inspect: true, async next(work, _, project_id) {
      const current = await work.readFresh("project_settings_get", {project_id});
      if (current.id !== project_id) throw new Error("Refresh the project settings.");
      return build(current, exactRevision(current.revision), work);
    },
  });
}

export function confirm(label, method, args, hint, options = {}) {
  return action(label, method, [], () => ({...args}), {hint, show: resultOf, ...options});
}

export function receipt(view, result, message, reload) {
  view.body.replaceChildren(note(message, "notice"), detail("View receipt", result), follow(view, reload, "Reload"));
}
