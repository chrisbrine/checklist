import {attachReference, fileHandoff} from "./capture-handoff.js";
import {button, el, note} from "./dom.js";
import {upload} from "./owner-uploads.js";

export function captureFiles(form, files, handoff = true) {
  const area = form.querySelector("fieldset");
  const input = el("input", {attrs: {type: "file", multiple: true, "aria-label": "Attach files"}});
  const list = el("ul", {attrs: {"aria-live": "polite"}});
  function draw() {
    const summary = input.closest("details")?.querySelector("summary");
    if (summary) summary.textContent = files.length ? "Attach files · " + files.length : "Attach files";
    list.replaceChildren(...files.map((file, index) => el("li", {}, file.name + (file.reference ? " · Local reference " : " · Managed copy "),
      button("Remove", () => { files.splice(index, 1); draw(); changed(); input.focus(); },
        {className: "link", attrs: {"aria-label": "Remove " + file.name}}))));
  }
  function changed() { form.dispatchEvent(new Event("input")); }
  function receive(items) {
    if (area.disabled && !items[0]?.reference) return;
    if (form.elements.file_mode?.value === "reference" && !items[0]?.reference) {
      form.querySelector('[role="alert"]').textContent = "Choose the local file or switch to Managed copy.";
      return;
    }
    files.push(...items);
    const group = input.closest("details");
    if (group && files.length) group.open = true;
    draw();
    changed();
  }
  input.addEventListener("change", () => {
    receive(input.files);
    input.value = "";
  });
  form.addEventListener("paste", event => {
    if (!event.clipboardData?.files.length) return;
    event.preventDefault();
    receive(event.clipboardData.files);
  });
  form.addEventListener("dragover", event => {
    if (event.dataTransfer.types.includes("Files")) event.preventDefault();
  });
  form.addEventListener("drop", event => {
    if (!event.dataTransfer.files.length) return;
    event.preventDefault();
    receive(event.dataTransfer.files);
  });
  area.append(el("div", {className: "owner-drop"}, input, note("Choose, drop or paste files here.", "hint"), list));
  if (handoff) return fileHandoff(form, files, receive);
}

export async function createWithFiles(work, {status, ...args}, project, files) {
  if (files.some(file => file.reference && file.project_id !== project)) throw new Error("Remove local files from the other project first.");
  const created = await work.send("task_create", project, args);
  await work.capture?.checkpoint();
  const {id, revision} = created.result;
  if (!id || (created.result.project_id && created.result.project_id !== project)) throw new Error("The ticket was created but its ID could not be verified.");
  const result = status === "queue" ? created
    : await work.send("task_transition", project, {task_id: id, expected_revision: Number(revision), action: status});
  let current = Number(result.result.revision);
  for (const [index, file] of files.entries()) {
    const part = work.part(index);
    try {
      const attached = part.completed.get("attachment_add") ?? await (file.reference
        ? attachReference(part, project, id, current, file) : upload(part, project, file, id, {}));
      current = Number(attached.result.task_revision ?? current);
      await work.capture?.checkpoint();
    } catch (error) {
      throw new Error("Ticket created. Could not attach " + file.name + ". " + error.message);
    }
  }
  return created;
}
