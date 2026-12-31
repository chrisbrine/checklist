import {orchestrator, sessionHelp} from "./owner-admin-orchestrator.js";
import {recentChanges, syncAdmission} from "./owner-admin-admission.js";
import {desktopSettings, supported, windowAction} from "./desktop-workspace.js";
import {button, el} from "./dom.js";
import {ownerAllowed, ownerQuery} from "./owner-actions.js";
import {deviceForms} from "./owner-devices.js";
import {modal, openActions} from "./owner-dialog.js";
import {createProject} from "./owner-project-forms.js";
import {newGroup} from "./owner-group-forms.js";
import {integrationForms} from "./owner-integrations-forms.js";
import {intakeForms, roundForms} from "./owner-media-actions.js";
import {settingsForms} from "./owner-admin-settings.js";
import {retentionControls} from "./owner-admin-retention.js";
import {backupControls} from "./owner-admin-backup.js";
import {storageForms} from "./owner-storage-actions.js";

export {syncAdmission};

function storage(app, project) {
  const latest = app.owner.latestBackup;
  const keep = ["diagnostics_summary", "backup_create", "backup_get", "backup_export", "export_project",
    "backup_retention_get", "backup_retention_status"];
  return [...backupControls(latest), ...storageForms(project.id, latest).filter(spec => keep.includes(spec.method)),
    ...retentionControls()];
}

const areas = {
  settings: ["Project settings", (_, project) => settingsForms(project)],
  groups: ["Epics and Triages", () => [newGroup("epic"), newGroup("triage")]],
  integrations: ["Integrations", (app, project) => integrationForms(app, project.id)],
  devices: ["Devices and access", () => deviceForms()],
  storage: ["Storage and backups", storage],
  rounds: ["Media rounds", (app, project) => roundForms(project.id, app.rounds.project === project.id ? app.rounds.header?.summary : null)],
  intake: ["Review types and intake", (_, project) => intakeForms(project.id)],
};

async function showPanel(app, area, project, label, forms) {
  const current = app.state;
  try {
    const panel = await app.adminPanel?.(area);
    let observed = project;
    if (area === "settings") {
      const settings = await ownerQuery(app, "project_settings_get", {project_id: project.id});
      if (settings) observed = {...project, ...settings};
    }
    if (current === app.state && app.session.active && ownerAllowed(app, project.id)) {
      openActions(app, project.id, label + " · " + project.name, forms(app, observed), panel?.ownerSections);
    }
  } catch { app.notify("Could not open " + label + ". Try again."); }
}

export function openAdmin(app, area, projectId = app.state.project) {
  if (!Object.hasOwn(areas, area)) return;
  const [label, forms] = areas[area];
  const projects = app.state.projects.filter(p => ownerAllowed(app, p.id));
  const project = projects.find(row => row.id === projectId) ?? (projects.length === 1 ? projects[0] : null);
  if (project) return showPanel(app, area, project, label, forms);
  const {dialog, body} = modal(app, "Choose a project");
  for (const row of projects) body.append(button(row.name, () => {
    dialog.close();
    openAdmin(app, area, row.id);
  }, {className: "owner-option"}));
}

export function adminMenu(app, updates) {
  const {body, dialog} = modal(app, "Settings");
  body.classList.add("settings-index");
  const group = text => body.append(el("h3", {text}));
  function option(label, open) {
    body.append(button(label, () => { dialog.close(); open(); }, {className: "owner-option"}));
  }
  if (ownerAllowed(app)) {
    const area = key => option(areas[key][0], () => openAdmin(app, key));
    group("Project");
    for (const key of ["settings", "groups", "rounds", "intake"]) area(key);
    if (app.owner.canCapture) option("New ticket", () => app.owner.capture(true));
    option("New project", () => openActions(app, null, "New project", [createProject()]));
    group("Connections");
    area("integrations");
    option("Integration status", () => void app.go({surface: "integrations"}));
    area("devices");
    group("Maintenance");
    area("storage");
    option("Recent changes", () => recentChanges(app));
    option("Installation orchestrator", () => orchestrator(app));
  }
  group("Workspace");
  if (supported("workspaces")) {
    option("New Window", () => windowAction("new"));
    option("Reopen Last Workspace", () => windowAction("reopen"));
    if (app.owner.canCapture) option("Quick Capture", () => windowAction("capture"));
    option("Quit Checklist", () => windowAction("quit"));
  }
  if (supported("desktop_settings")) option("Desktop settings", () => desktopSettings(app, modal(app, "Desktop settings").body));
  option("Agent sessions and setup", () => sessionHelp(app));
  option("Appearance and updates", () => updates.open());
}
