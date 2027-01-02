import {clearCaptures, pruneCaptures} from "./capture-session.js";
import {openNeedsYouTicket} from "./list-page.js";
import {floating, installWindows, supported, windowAction} from "./desktop-workspace.js";
import {button, el, note} from "./dom.js";
import {host} from "./host.js";
import {glyph} from "./glyphs.js";
import {selectedEpic} from "./ticket-select.js";
import {setNav} from "./layout.js";
import {Lane, Reader} from "./loader.js";
import {totalsPath} from "./needs-you-reads.js";
import {ownerAllowed} from "./owner-actions.js";
import {adminMenu, openAdmin, syncAdmission} from "./owner-admin.js";
import {modal, openActions} from "./owner-dialog.js";
import {bindIntents} from "./owner-intents.js";
import {createProject, projectForms} from "./owner-project-forms.js";
import {capture} from "./owner-ticket-forms.js";
import {Updates} from "./owner-updates.js";

export function shortcut(event) {
  if (event.altKey || event.shiftKey || !(event.metaKey || event.ctrlKey)) return null;
  return {k: "switch", n: "capture", f: "search"}[event.key.toLowerCase()] ?? null;
}

export function matchingProjects(projects, text) {
  const needle = text.trim().toLowerCase();
  return projects.filter(row => !row.archived && (row.name + " " + (row.key_prefix ?? "")).toLowerCase().includes(needle));
}

function switcher(app) {
  const {body, dialog} = modal(app, "Switch project");
  const input = el("input", {attrs: {type: "search", placeholder: "Find a project", "aria-label": "Find a project"}});
  const list = el("div", {className: "owner-picker"});
  function draw() {
    const matches = matchingProjects(app.state.projects, input.value);
    list.replaceChildren(...matches.map(row => button(row.name, () => {
      dialog.close();
      setNav(false);
      void app.go({surface: "project", project: row.id});
    }, {className: "owner-option"})));
    if (!matches.length) list.append(note("No matching projects", "hint"));
  }
  input.addEventListener("input", draw);
  input.addEventListener("keydown", event => {
    if (event.key === "Enter") list.querySelector("button")?.click();
  });
  body.append(input, list);
  draw();
  input.focus();
}

function search(app) {
  const input = el("input", {attrs: {type: "search", placeholder: "Search all tickets", "aria-label": "Search all tickets"}});
  const form = el("form", {attrs: {role: "search"}, on: {submit: event => {
    event.preventDefault();
    form.closest("dialog")?.close();
    setNav(false);
    void app.go({surface: "all", filters: {text: input.value.trim()}});
  }}}, glyph("search"), input);
  return {input, form};
}

class OwnerShell {
  bulk = new Map();
  count = new Lane();

  constructor(app, release, workspace) {
    this.app = app;
    this.workspace = workspace;
    this.start = host().capabilities?.start;
    this.countReader = new Reader(app.cache, app.core);
    this.updates = new Updates(app, release);
    installWindows(app);
    this.search = search(app);
    this.connection = note("Connecting…", "small quiet");
    this.settings = button("Settings", () => adminMenu(app, this.updates));
    this.switch = button("Switch project", () => switcher(app), {className: "owner-switch", attrs: {title: "Switch project (⌘/Ctrl+K)"}});
    this.settings.prepend(glyph("settings"));
    this.switch.replaceChildren(el("span", {text: "Switch project"}), glyph("switch"));
    this.controls = el("div", {className: "owner-controls"}, this.search.form);
    this.tools = el("div", {className: "owner-tools"}, this.settings,
      el("div", {className: "owner-status"}, this.connection, this.updates.indicator));
    this.compact = button("⋯", () => this.menu(), {className: "owner-compact", attrs: {"aria-label": "Workspace actions"}});
    document.querySelector(".brand").after(this.controls, this.compact);
    (document.querySelector(".rail-archived-host") ?? document.getElementById("projects")).after(this.tools);
    document.getElementById("tabs").after(this.switch);
    document.addEventListener("keydown", event => this.key(event), true);
    bindIntents(app, app.main.host, () => app.state.project);
    bindIntents(app, app.detail.host, () => app.detail.view?.project);
    this.clear();
  }

  menu() {
    const {dialog, body} = modal(this.app, "Workspace actions");
    const archived = document.querySelector(".rail-archived-host");
    body.append(this.controls);
    if (archived) body.append(archived);
    body.append(this.tools);
    this.search.input.focus();
    dialog.addEventListener("close", () => {
      this.compact.before(this.controls);
      document.getElementById("projects").after(...(archived ? [archived] : []), this.tools);
    }, {once: true});
  }

  writable(project) { return ownerAllowed(this.app, project); }
  get canWrite() { return this.writable(); }
  connected(value) {
    this.connection.textContent = value ? "Connected" : "Reconnecting…";
    this.connection.dataset.connected = String(value);
  }

  creation(project) {
    if (!this.canWrite) return [];
    const actions = [button("New project", () => openActions(this.app, null, "New project", [createProject()]))];
    if (this.canCapture && (!project || this.available(project))) {
      actions.unshift(button("New ticket", () => this.capture(true, project), {className: "primary"}));
    }
    return actions;
  }

  available(id) {
    return this.app.state.projects.some(row => row.id === id && !row.archived && this.writable(id));
  }

  captureEpic(project) {
    const state = this.app.state;
    if (!project || state.surface !== "project" || state.project !== project || state.tab !== "tickets") return;
    return selectedEpic(state.filters);
  }

  capture(inline = false, selected = this.app.state.project) {
    if (!this.canCapture || (selected && !this.available(selected))) return;
    if (supported("workspaces") && !floating() && !inline) return windowAction("capture");
    openActions(this.app, null, "Quick capture", [capture(this.app, selected, this.captureEpic(selected))]);
  }
  admin(area, project) { openAdmin(this.app, area, project); }

  restore(row) {
    const restore = projectForms(row).find(spec => spec.method === "project_archive");
    openActions(this.app, null, row.name, [{...restore, run: (work, args) => work.send(restore.method, row.id, args)}]);
  }

  key(event) {
    const name = shortcut(event);
    if (!name || this.controls.hidden || document.querySelector("dialog[open]")) return;
    if (name === "capture" && !this.canCapture) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (name === "capture") return this.capture();
    if (name === "switch") return switcher(this.app);
    this.app.main.rail.setRailHidden(false);
    if (this.compact.offsetWidth) return this.menu();
    setNav(true);
    this.search.input.focus();
  }

  clear() {
    clearCaptures(this.app.state);
    this.tools.hidden = this.controls.hidden = this.switch.hidden = this.compact.hidden = true;
    this.search.input.value = "";
    this.projects = null;
    this.latestBackup = null;
    this.bulk.clear();
    this.count.abort();
    syncAdmission(this.app, false);
    this.dismiss();
  }

  dismiss() {
    for (const [key, state] of this.app.writes.forms) {
      if (state.noteProject && !this.writable(state.noteProject)) this.app.writes.forms.delete(key);
    }
    for (const dialog of document.querySelectorAll(".owner-dialog")) {
      dialog.close();
      dialog.remove();
    }
  }

  sync() {
    const {projects} = this.app.state;
    this.tools.hidden = this.controls.hidden = this.switch.hidden = this.compact.hidden = false;
    if (this.start?.surface === "administration" && this.canWrite) {
      this.admin(this.start.area, this.start.project_id);
      this.start = null;
    }
    this.canCapture = projects.some(row => !row.archived && ownerAllowed(this.app, row.id));
    if (this.start?.ticket && projects.some(p => p.id === this.start.project)) {
      const {project, ticket} = this.start;
      this.start = null;
      void openNeedsYouTicket(this.app, project, ticket);
    }
    if (floating() && !this.captureOpened && this.canCapture) {
      this.captureOpened = true;
      this.capture();
    }
    if (this.projects === projects) return;
    this.settings.disabled = !this.app.session.active;
    pruneCaptures(this.app.state, id => this.available(id));
    if (this.projects?.some(p => !projects.some(other => p.id === other.id && other.writable_actions?.join() === p.writable_actions?.join()))) {
      this.dismiss();
      this.bulk.clear();
    }
    this.projects = projects;
    syncAdmission(this.app, true);
    void this.badge();
  }

  onBatch(batch) {
    if (batch.all || [...batch.changes.values()].some(group => group.has("needs_you"))) void this.badge();
  }

  async badge() {
    const nav = document.querySelector('[data-key="nav:inbox"]');
    if (!nav) return;
    const allowed_projects = this.app.state.projects.map(row => row.id);
    try {
      const {data} = await this.app.run(this.count, signal =>
        this.countReader.json(totalsPath({project: ""}), "decodeNeedsYou", {allowed_projects}, signal));
      nav.querySelector(".owner-count")?.remove();
      if (Number(data.open_count) > 0) nav.append(el("span", {className: "badge owner-count", text: data.open_count}));
    } catch (error) {
      if (error.name !== "AbortError") nav.querySelector(".owner-count")?.remove();
    }
  }

  refreshAdmission() { syncAdmission(this.app, true); }

  refresh(method) {
    this.app.notify("Change saved.");
    syncAdmission(this.app, true);
    if (method.startsWith("project_")) {
      // Bootstrap clears the session. Wait for sync to adopt fresh grants before offering Settings.
      this.settings.disabled = true;
      return this.workspace.bootstrap(true);
    }
    void this.badge();
    const parts = [this.app.main.load("passive")];
    if (this.app.detail.view) parts.push(this.app.detail.load("passive"));
    void Promise.allSettled(parts);
  }
}

export function mountOwnerShell(app, release, workspace) {
  if (document.documentElement.dataset.workspace === "embedded") return;
  app.owner = new OwnerShell(app, release, workspace);
}
