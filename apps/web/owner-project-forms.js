import {button, el} from "./dom.js";
import {guidance} from "./project-guidance.js";
import {ticketPreferences} from "./ticket-preferences.js";
import {offerWorkspace, supported, verifyWorkspace} from "./desktop-workspace.js";
import {action, field, read, reason, required, revision} from "./owner-dialog.js";
import {fileField, upload} from "./owner-uploads.js";

const identity = project => [required("name", "Name", "text", project?.name),
  field("key_prefix", "Ticket prefix", "text", project?.key_prefix),
  field("icon", "Icon name"), field("accent", "Accent color")];

export const createProject = () => action("New project", "project_create", identity(), undefined, {
  global: true, prepare(form) {
    const options = el("details", {}, el("summary", {text: "Project options"}),
      ...[...form.querySelectorAll("fieldset label")].slice(1));
    form.querySelector("fieldset").append(options);
    guidance(form);
    options.append(...[...form.querySelectorAll(":scope > button[type=button], :scope > .hint, :scope > textarea")]);
  },
  present: projectCreated,
});

function projectCreated(view, receipt) {
  const {app, body, dialog} = view;
  const {id, project_id} = receipt.result;
  const project = project_id ?? id;
  const status = el("p", {text: "Project created. Checking ticket access…", attrs: {role: "status"}});
  body.replaceChildren(status);
  view.close.focus();
  async function check(refresh) {
    retry.disabled = true;
    try { await refresh; } catch { return pending(); }
    if (!dialog.open) return;
    if (!project || (id && id !== project) || !app.owner.available(project)) {
      return pending();
    }
    const next = button("Add first ticket", () => {
      if (!app.owner.available(project)) return pending();
      dialog.close();
      app.owner.capture(true, project);
    }, {className: "primary"});
    status.textContent = "Project created. Add a ticket or close to finish.";
    const options = el("details", {}, el("summary", {text: "Connect a workspace folder"}));
    if (supported("verify_workspace")) offerWorkspace({...view, body: options}, receipt);
    else guidance(options, project);
    body.replaceChildren(status, next, options);
    next.focus();
  }
  function pending() {
    status.textContent = "Project saved. Ticket access is unavailable. Refresh access before continuing.";
    retry.disabled = false;
    body.replaceChildren(status, retry);
    retry.focus();
  }
  const retry = button("Refresh access", () => void check(app.owner.workspace.bootstrap(true)));
  void check(view.refresh);
}

function taxonomy(kind) {
  const status = kind === "status";
  const id = required(kind + "_id", status ? "Status ID" : "Tag ID");
  const fields = [required("name", "Name"), field("color", "Color"), field("sort_order", "Order", "number")];
  const category = required("category", "Category", "text");
  const remap = [field("remap_target_status_id", "Move tickets to status"),
    field("expected_task_revisions", "Affected ticket revisions", "json")];
  return [
    action("New " + kind, kind + "_create", status ? [...fields, category] : fields),
    action("Edit " + kind, kind + "_edit", [id, revision(), ...fields]),
    action("Retire " + kind, kind + "_retire", [id, revision(), ...(status ? remap : [])]),
  ];
}

function policyForms() {
  return [
    action("Propose policy", "policy_propose", [revision(), required("policy", "Policy changes", "json")], undefined,
      {show: receipt => receipt.result}),
    action("Apply policy", "policy_apply", [revision(), required("proposal_id", "Proposal"),
      required("digest", "Proposal digest"), required("reason", "Reason", "area")]),
  ];
}

export function projectForms(project) {
  const rev = revision(project);
  const rule = field("rule", "Who can change rules?", [["", "Leave unchanged"], ["owner_only", "Owner only"], ["allowed", "Owner and agents"]]);
  return [
    action("Workspace", "project_settings_get", [], undefined, {
      prepare: form => {
        guidance(form, project.id);
        const submit = form.querySelector('[type="submit"]');
        submit.textContent = "Choose workspace folder…";
        submit.hidden = !supported("verify_workspace");
      },
      local: true, hint: project.workspace_binding?.label ?? "Folder binding requires an enrolled machine.",
      run: async () => verifyWorkspace(project.id), show: result => result,
    }),
    read("Current settings", "project_settings_get", {project_id: project.id}),
    ticketPreferences(project),
    action("Edit project", "project_edit", [rev, ...identity(project), field("capture_defaults", "Ticket defaults", "json")]),
    action("Save settings", "project_settings_save", [rev, field("brief", "Project brief", "area", project.brief), rule,
      field("work_health_settings", "Work health", "json"), field("pinned_decisions", "Pinned decisions", "json")],
    ({rule, ...args}) => rule ? {...args, policy: {agent_rule_changes: rule}} : args),
    action("Upload icon", "project_icon_import", [rev, fileField], undefined, {
      run: async (work, {file, expected_revision}, id) => {
        const saved = await upload(work, id, file);
        return work.send("project_icon_import", id, {expected_revision, staged_upload: saved.result.upload_id});
      },
    }),
    action("Clear icon", "project_icon_clear", [rev]),
    action(project.archived ? "Restore project" : "Archive project", "project_archive", [rev, reason],
      args => ({...args, archived: !project.archived})),
    ...taxonomy("status"), ...taxonomy("tag"), ...policyForms(),
  ];
}
