import {guidance} from "./project-guidance.js";
import {button, el, note} from "./dom.js";
import {invalidateLayoutCache} from "./web-helpers.js";

const desktop = () => globalThis.window?.checklistDesktop;
export const supported = name => desktop()?.capabilities?.capabilities?.includes(name) === true;
const send = place => desktop().request("place", {place});
export const windowAction = action => send("window:" + action);
const settings = (value = "get") => send("settings:" + value);
export const floating = () => supported("workspaces") && desktop().capabilities.place === "capture";

export function rememberRoute(hash) {
  if (!supported("workspaces") || floating()) return;
  const route = Object.fromEntries(new URLSearchParams(hash.replace(/^#/, "")));
  void windowAction("route:" + JSON.stringify(route)).catch(() => {});
}

export function shortcutValue(event) {
  const modifiers = [["Control", event.ctrlKey], ["Alt", event.altKey], ["Shift", event.shiftKey], ["Meta", event.metaKey]];
  if (!/^Key[A-Z]$/.test(event.code) || !(event.ctrlKey || event.altKey || event.metaKey)) return null;
  return [...modifiers.filter(([, down]) => down).map(([name]) => name), event.code.slice(-1)].join("+");
}

function scale(value) {
  const {style} = document.documentElement, next = String(value / 100);
  if (style.getPropertyValue("--text-scale") === next) return;
  style.setProperty("--text-scale", next);
  invalidateLayoutCache();
  window.dispatchEvent(new Event("resize"));
}

export function installWindows(app) {
  if (!supported("workspaces")) return;
  const report = () => app.notify("Could not update desktop settings.");
  const reload = () => settings().then(result => scale(result.settings.zoom)).catch(report);
  void reload();
  window.addEventListener("focus", reload);
  window.checklistCloseCapture = () => windowAction("close");
  document.addEventListener("keydown", event => {
    if (!event.isTrusted || event.repeat || event.target?.dataset?.recording || !(event.ctrlKey || event.metaKey)) return;
    if (event.code === "KeyN" && (event.metaKey ? event.altKey && !event.ctrlKey : event.shiftKey)) {
      event.preventDefault();
      void windowAction("new").catch(report);
    } else if (["+", "=", "-", "0"].includes(event.key) && !event.altKey) {
      event.preventDefault();
      void changeZoom(event.key).catch(report);
    }
  }, true);
}

async function changeZoom(key) {
  const operation = key === "0" ? "actual" : key === "-" ? "smaller" : "larger";
  const result = await settings(operation);
  scale(result.settings.zoom);
}

function toggle(label, checked, change) {
  const input = el("input", {attrs: {type: "checkbox"}});
  input.checked = checked;
  input.addEventListener("change", () => change(input.checked));
  return el("label", {className: "owner-check"}, input, label);
}

function recorder(current, reset, save, status) {
  const record = button(current ?? "Record shortcut", () => {
    record.dataset.recording = "true";
    record.textContent = "Press a shortcut…";
  });
  record.addEventListener("keydown", event => {
    if (!record.dataset.recording) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    const value = shortcutValue(event);
    if (value) save({shortcut: value});
    else if (event.key === "Escape") save({});
    else status.textContent = "Use a letter with Control, Alt or Command.";
  });
  return el("div", {className: "owner-strip"}, record, button("Disable", () => save({shortcut: null})),
    button("Restore default", () => save({shortcut: reset})));
}

export function desktopSettings(app, body) {
  const status = note("", "warning");
  const controls = el("div", {className: "owner-body"});
  body.append(controls, status);
  async function update(value) {
    controls.inert = true;
    try {
      const {settings: current, defaultKey, permission} = await settings(value);
      scale(current.zoom);
      const save = changes => update(JSON.stringify(changes));
      const projects = app.state.projects.map(({id, name}) => toggle(name, !current.muted.includes(id), enabled => {
        const muted = new Set(current.muted);
        if (enabled) muted.delete(id); else muted.add(id);
        save({muted: [...muted]});
      }));
      controls.replaceChildren(note("Global Quick Capture shortcut", "hint"), recorder(current.shortcut, defaultKey, save, status),
        toggle("Show menu bar or tray icon", current.tray, tray => save({tray})),
        toggle("Desktop alerts", current.alerts, alerts => save({alerts})), note(permission, "hint"),
        ...projects, note("Text size " + current.zoom + "% · Use +, − or 0 with " + desktop().capabilities.modifier, "hint"),
        el("div", {className: "owner-strip"}, button("Smaller", () => update("smaller")),
          button("Actual size", () => update("actual")), button("Larger", () => update("larger"))),
        button("Save Diagnostics…", () => update("diagnostics")), button("Show App Data Folder", () => update("folder")));
      status.textContent = "";
    } catch { status.textContent = "Could not apply that change. Check the shortcut or destination and try again."; }
    finally { controls.inert = false; }
  }
  void update();
}

export async function verifyWorkspace(project) {
  try {
    const result = await send("verify-folder:" + project);
    if (result.cancelled) return "No folder selected.";
    if (result.verified === true) return "Verified workspace · " + result.label;
  } catch {}
  return "Could not verify this folder. An enrolled machine must bind this project to the selected folder first.";
}

export function offerWorkspace(view, receipt) {
  const project = receipt.result.project_id ?? receipt.result.id;
  const status = note("Project created. Verify its folder after the machine has enrolled it.", "hint");
  view.body.replaceChildren(status);
  if (project) guidance(view.body, project);
  if (project) view.body.append(button("Choose workspace folder…", async () => {
    status.textContent = await verifyWorkspace(project);
  }));
}
