import {button, el, note} from "./dom.js";
import {upload} from "./owner-uploads.js";

export function captureFiles(form, files) {
  const area = form.querySelector("fieldset");
  const input = el("input", {attrs: {type: "file", multiple: true, "aria-label": "Attach files"}});
  const list = el("ul", {attrs: {"aria-live": "polite"}});
  function draw() {
    list.replaceChildren(...files.map((file, index) => el("li", {}, file.name + " ",
      button("Remove", () => { files.splice(index, 1); draw(); input.focus(); },
        {className: "link", attrs: {"aria-label": "Remove " + file.name}}))));
  }
  function receive(items) {
    if (area.disabled) return;
    files.push(...items);
    draw();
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
}

export async function createWithFiles(work, {status, ...args}, project, files) {
  const created = await work.send("task_create", project, args);
  await work.capture?.checkpoint();
  const {id, revision} = created.result;
  if (!id) throw new Error("The ticket was created but its ID could not be verified.");
  const result = status === "queue" ? created
    : await work.send("task_transition", project, {task_id: id, expected_revision: Number(revision), action: status});
  for (const [index, file] of files.entries()) {
    const part = work.part(index);
    if (part.completed.has("attachment_add")) continue;
    try {
      await upload(part, project, file, id, {});
    } catch (error) {
      throw new Error("Ticket created. Could not attach " + file.name + ". " + error.message);
    }
  }
  return result;
}
