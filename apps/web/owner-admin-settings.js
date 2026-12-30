import {facts, note} from "./dom.js";
import {action, field, required} from "./owner-dialog.js";
import {follow, inspect, integer, receipt, settingsStep} from "./owner-admin-controls.js";
import {policyControls} from "./owner-admin-policy.js";
import {projectForms} from "./owner-project-forms.js";
import {paths} from "./routes.js";
import {exactRevision} from "./work-context.js";

const categories = ["queued", "active", "review", "blocked", "parked", "done", "canceled"];

function workspace(original, project) {
  return {...original, prepare(form) {
    const binding = project.workspace_binding;
    original.prepare(form);
    form.prepend(note("Choose a folder to verify an existing grant. To bind or change a folder, use the instructions below in an enrolled conversation, then reopen settings.", "hint"));
    if (binding) form.prepend(facts([["Workspace", binding.label], ["Machine", binding.machine_id], ["Binding revision", binding.revision]]));
  }};
}

function health() {
  return settingsStep("Work health", ({work_health_settings: settings, policy}, expected_revision) => {
    const rule = policy?.agent_rule_changes;
    if (rule !== "allowed" && rule !== "owner_only") throw new Error("Refresh the project settings.");
    return action("Save work health", "project_settings_save", [
      field("enabled", "Check active work for inactivity", "checkbox", settings.enabled),
      integer("inactivity_minutes", "Minutes without progress", settings.inactivity_minutes, 1, 10080),
      integer("response_grace_minutes", "Minutes to wait for a reply", settings.response_grace_minutes, 1, 10080),
    ], work_health_settings => ({expected_revision, policy: {agent_rule_changes: rule}, work_health_settings}), {
      hint: "These checks flag quiet work. They never start an agent or release a claim.",
      present: (view, {result}) => receipt(view, result, "Work health settings saved.", health()),
    });
  });
}

function taxonFields(kind, row) {
  const fields = [required("name", "Name", "text", row?.name), field("color", "Color", "text", row?.color),
    {...field("sort_order", "Order", "number", row?.sort_order), min: Number.MIN_SAFE_INTEGER}];
  if (kind === "status") fields.push(required("category", "Category", categories, row?.category));
  return fields;
}

function taxonomyAction(kind, row, rows, retire) {
  const target = {[kind + "_id"]: row.id, expected_revision: exactRevision(row.revision)};
  const remap = rows.filter(other => other.id !== row.id && other.category === row.category);
  const fields = kind === "tag" ? [] : [
    field("remap_target_status_id", "Move tickets to", [["", "No tickets to move"], ...remap.map(s => [s.id, s.name])]),
    field("expected_task_revisions", "Affected ticket IDs and revisions", "json")];
  return action((retire ? "Retire " : "Save ") + row.name, kind + (retire ? "_retire" : "_edit"),
    retire ? fields : taxonFields(kind, row), args => ({...args, ...target}), {
      hint: retire ? "Retiring removes this choice from new tickets. Remap used statuses within the same category." : undefined,
      present: (view, {result}) => receipt(view, result, "Saved " + kind + ".", taxonomy()),
    });
}

function taxonomy() {
  return inspect("Statuses and tags", "taxonomy", async (work, _, project) => {
    const {item} = await work.page(paths.taxonomy(project));
    if (item?.project_id !== project) throw new Error("Reload the project taxonomy.");
    return item;
  }, (view, item) => {
    view.body.replaceChildren(follow(view, taxonomy(), "Reload taxonomy"));
    for (const kind of ["status", "tag"]) {
      const rows = (kind === "status" ? item.statuses : item.tags).filter(r => !r.retired && r.project_id === view.project);
      view.body.append(follow(view, action("New " + kind, kind + "_create", taxonFields(kind))));
      for (const row of rows) {
        view.body.append(note([row.name, row.category, row.color].filter(Boolean).join(" · "), "notice"),
          follow(view, taxonomyAction(kind, row, rows, false), "Edit " + row.name),
          follow(view, taxonomyAction(kind, row, rows, true)));
      }
    }
  });
}

export function settingsForms(project) {
  const forms = projectForms(project)
    .filter(form => !/^(status_|tag_|policy_propose)/.test(form.method))
    .map(form => form.method === "project_settings_get" && form.local ? workspace(form, project) : form);
  return [...forms, health(), taxonomy(), ...policyControls()];
}
