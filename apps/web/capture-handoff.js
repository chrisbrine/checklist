import {button, el, note} from "./dom.js";
import {supported} from "./desktop-workspace.js";
import {ownerAllowed} from "./owner-actions.js";

function handoff(capability, args) {
  if (!supported(capability)) throw new Error("This desktop cannot complete the file handoff.");
  return window.checklistDesktop.request("place", {place: capability + ":" + JSON.stringify(args)});
}

// The host alone holds the local path, workspace binding and file identity.
// Only a private, project-bound selection handle can be saved in this draft.
const references = "capture_reference";
const clipboard = "capture_clipboard";
const processed = new WeakSet();
const opaque = id => typeof id === "string" && /^[\w-]{1,128}$/.test(id);

export function referenceFiles(files) {
  return files.filter(file => file.reference).map(({project_id, reference, name}) => ({project_id, reference, name}));
}

function checkReference(item, project) {
  if (item.project_id !== project || !opaque(item.reference) || !item.name || /[\\/]/.test(item.name)) {
    throw new Error("Choose the local file again for this project.");
  }
  return {project_id: project, reference: item.reference, name: item.name};
}

export function fileHandoff(form, files, receive) {
  const {project} = form.elements;
  const fieldset = form.querySelector("fieldset");
  const message = note("", "hint");
  if (supported(references)) {
    const keepProject = event => {
      const local = files.find(file => file.reference);
      if (!local || project.value === local.project_id) return;
      event.stopImmediatePropagation();
      if (event.type === "input") return;
      project.value = local.project_id;
      message.textContent = "Remove local references before changing the project.";
    };
    project.addEventListener("input", keepProject, true);
    project.addEventListener("change", keepProject, true);
    const mode = el("select", {attrs: {name: "file_mode", "aria-label": "File storage"}},
      new Option("Managed copy", "managed"), new Option("Local reference", "reference"));
    const choose = button("Choose local file", async () => {
      const project_id = project.value;
      choose.disabled = true;
      try {
        const reply = await handoff(references, {action: "pick", project_id});
        if (reply.cancelled || !form.isConnected || fieldset.disabled || project_id !== project.value) return;
        receive([checkReference(reply, project_id)]);
      } catch (error) { message.textContent = error.message; }
      finally { choose.disabled = false; }
    });
    fieldset.append(mode, choose, message);
    const input = form.querySelector('[type="file"]');
    const update = () => {
      choose.hidden = mode.value !== "reference";
      input.hidden = !choose.hidden;
      message.textContent = choose.hidden ? "" : "Choose the original file on this device. Pasted bytes cannot identify a local file.";
    };
    mode.onchange = update;
    update();
    form.addEventListener("checklist:restored", () => {
      update();
      receive(files.splice(0).map(item => checkReference(item, project.value)));
    });
  }
  return async () => {
    const id = window.checklistDesktop?.capabilities?.start?.capture_clipboard;
    if (!supported(clipboard) || !opaque(id) || processed.has(window.checklistDesktop)) return;
    const reply = await handoff(clipboard, {id});
    if (!form.isConnected || reply.id !== id || !reply.text) return;
    processed.add(window.checklistDesktop);
    const {title, brief} = form.elements;
    if (!title.value && !brief.value) {
      const [first, ...rest] = reply.text.split(/\r?\n/);
      title.value = first;
      brief.value = rest.join("\n");
    } else brief.value += (brief.value ? "\n" : "") + reply.text;
    brief.dispatchEvent(new Event("input", {bubbles: true}));
  };
}

export async function attachReference(part, project_id, task_id, revision, file) {
  const {reference} = checkReference(file, project_id);
  if (!ownerAllowed(part.app, project_id) || !revision) throw new Error("Check the project and ticket again.");
  part.referenceCommand ??= crypto.randomUUID();
  const args = {action: "attach", project_id, task_id, reference, command_id: part.referenceCommand, expected_revision: revision};
  const receipt = await handoff(references, args);
  if (receipt.command_id !== args.command_id || receipt.result?.task_id !== task_id || receipt.result.project_id !== project_id) {
    throw new Error("Could not verify the local reference.");
  }
  part.completed.set("attachment_add", receipt);
  return receipt;
}
