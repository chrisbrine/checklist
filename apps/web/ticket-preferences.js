import {action, field, required} from "./owner-dialog.js";

export const captureKinds = ["work", "bug", "asset", "playtest", "question"];
const defaults = {default_kind: "work", enabled_kinds: captureKinds, starter_overrides: []};

function kindFields(kind, settings) {
  const hints = settings.starter_overrides.find(row => row.kind === kind);
  return [
    ...kind === "work" ? [] : [field(kind, "Enable " + kind, "checkbox", settings.enabled_kinds.includes(kind))],
    field(kind + "_brief", kind + " · Brief hint", "text", hints?.brief_hint),
    field(kind + "_outcome", kind + " · Expected outcome hint", "text", hints?.outcome_hint),
  ];
}

function captureDefaults(input) {
  const {default_kind} = input;
  const enabled_kinds = captureKinds.filter(kind => kind === "work" || input[kind]);
  if (!enabled_kinds.includes(default_kind)) throw new Error("Enable the default kind or select a different one.");
  const starter_overrides = [];
  for (const kind of captureKinds) {
    const brief_hint = input[kind + "_brief"], outcome_hint = input[kind + "_outcome"];
    if (brief_hint || outcome_hint) starter_overrides.push({kind, brief_hint, outcome_hint});
  }
  return {default_kind, enabled_kinds, starter_overrides};
}

function preferencesForm(project) {
  const settings = project.capture_defaults ?? defaults;
  const {group_by, order_by} = project.default_view ?? {};
  const expected_revision = Number(project.revision);
  if (!Number.isSafeInteger(expected_revision)) throw new Error("Refresh project settings before editing.");
  return action("Save ticket preferences", "project_edit", [
    required("group_by", "Group tickets by", ["status", "epic", "none"], group_by),
    required("order_by", "Order tickets by", ["manual", "priority", ["updated_desc", "Recently updated"]], order_by),
    required("alert_override", "Desktop alerts", [["inherit", "Use desktop default"], ["needs_you", "Needs You"], "quiet"], project.alert_override),
    required("default_kind", "Default ticket kind", captureKinds, settings.default_kind),
    ...captureKinds.flatMap(kind => kindFields(kind, settings)),
  ], ({group_by, order_by, alert_override, ...input}) => ({
    expected_revision, default_view: {group_by, order_by}, alert_override, capture_defaults: captureDefaults(input),
  }));
}

export function ticketPreferences(project) {
  return action("Ticket preferences", "project_settings_get", [], undefined, {
    inspect: true,
    next: async work => preferencesForm(await work.readOwner("project_settings_get", {project_id: project.id})),
  });
}
