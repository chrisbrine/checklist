import {button, el, note} from "./dom.js";

const createKeys = ["name", "key_prefix", "icon", "accent"];
const bindKeys = ["project_id"];

export function createInstruction(fields, origin) {
  const args = Object.fromEntries(createKeys.filter(key => fields[key]?.trim()).map(key => [key, fields[key].trim()]));
  if (!args.name) throw new Error("Enter a project name.");
  if (args.key_prefix) args.key_prefix = args.key_prefix.toUpperCase();
  return [
    "Use the Checklist installation at " + origin + ".",
    "Check `project_resolve` and `project_list` first so you do not duplicate an existing project.",
    "Omit `command_id` on a fresh MCP write so the broker obtains a server-issued ID, then call `project_create` with these arguments (no `project_id` and no `root_path`).",
    JSON.stringify(args),
    "If a reply is lost, check `command_status` using your current enrolled `project_id` and reuse the original `command_id` only with these identical arguments. Never repeat `project_create` as a fresh write.",
    "Creating a project does not bind a folder, attach a conversation (`session_attach_task`), or claim work (`work_claim`). If `caller_access` is true, call `project_workspace_bind` separately from the enrolled top-level `/workspaces/<folder>` root with the returned `project_id`.",
  ].join("\n");
}

export function workspaceBindInstruction(project, origin) {
  if (!/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(project)) throw new Error("A valid project ID is required.");
  return [
    "Use the Checklist installation at " + origin + ".",
    "Creating a project does not bind a folder, attach a conversation, or claim work.",
    "From the top-level `/workspaces/<folder>` root of an enrolled container conversation with live access to this exact project, call `project_workspace_bind` with these arguments (omit `command_id`).",
    JSON.stringify({[bindKeys[0]]: project}),
    "If a reply is lost, check `project_resolve` before repeating the same `project_workspace_bind` call. Never repeat `project_create`. Folder binding leaves conversation attachment (`session_attach_task`) and ticket claims (`work_claim`) unchanged.",
  ].join("\n");
}

export function guidance(parent, project) {
  const status = note("", "hint");
  const text = el("textarea", {attrs: {readonly: true, rows: 7, "aria-label": "MCP instructions"}});
  text.hidden = true;
  const label = project ? "Copy workspace binding instructions" : "Copy project creation instructions";
  parent.append(button(label, async () => {
    text.hidden = true;
    try {
      const host = window.checklistDesktop;
      const origin = host ? (await host.request("place", {place: "settings:get"})).origin : location.origin;
      if (!origin || new URL(origin).protocol !== "https:" && host) throw new Error("Installation unavailable.");
      text.value = project ? workspaceBindInstruction(project, origin)
        : createInstruction(Object.fromEntries(new FormData(parent)), origin);
    } catch (error) { status.textContent = error.message; return; }
    text.hidden = false;
    text.select();
    try {
      await navigator.clipboard.writeText(text.value);
      status.textContent = "Instructions copied.";
    } catch { status.textContent = "Copy the selected instructions."; }
  }), status, text);
}
