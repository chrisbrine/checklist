import {desktopSettings, supported, windowAction} from "./desktop-workspace.js";
import {button} from "./dom.js";
import {ownerAllowed, ownerQuery} from "./owner-actions.js";
import {deviceForms} from "./owner-devices.js";
import {modal, openActions} from "./owner-dialog.js";
import {newGroup} from "./owner-group-forms.js";
import {integrationForms} from "./owner-integrations-forms.js";
import {intakeForms, roundForms} from "./owner-media-actions.js";
import {projectForms} from "./owner-project-forms.js";
import {storageForms} from "./owner-storage-actions.js";

const areas = {
  settings: ["Project settings", (_, project) => projectForms(project)],
  groups: ["Epics and Triages", () => [newGroup("epic"), newGroup("triage")]],
  integrations: ["Integrations", (app, project) => integrationForms(app, project.id)],
  devices: ["Devices and access", () => deviceForms()],
  storage: ["Storage and backups", (app, project) => storageForms(project.id, app.owner.latestBackup)],
  rounds: ["Media rounds", (app, project) => roundForms(project.id, app.rounds.project === project.id ? app.rounds.header?.summary : null)],
  intake: ["Review types and intake", (_, project) => intakeForms(project.id)],
};

async function showPanel(app, area, project, label, forms) {
  const current = app.state;
  try {
    const panel = await app.adminPanel?.(area);
    let observed = project;
    if (area === "settings" && !project.revision) {
      const settings = await ownerQuery(app, "project_settings_get", {project_id: project.id}).catch(() => null);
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
  function option(label, open) {
    body.append(button(label, () => { dialog.close(); open(); }, {className: "owner-option"}));
  }
  if (ownerAllowed(app)) {
    for (const [key, [label]] of Object.entries(areas)) option(label, () => openAdmin(app, key));
    option("Integration status", () => void app.go({surface: "integrations"}));
  }
  if (supported("workspaces")) {
    option("New Window", () => windowAction("new"));
    option("Reopen Last Workspace", () => windowAction("reopen"));
    option("Quick Capture", () => windowAction("capture"));
    option("Quit Checklist", () => windowAction("quit"));
  }
  if (supported("desktop_settings")) option("Desktop settings", () => desktopSettings(app, modal(app, "Desktop settings").body));
  option("Appearance and updates", () => updates.open());
}
