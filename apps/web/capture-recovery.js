import {button, el} from "./dom.js";

// Durable identifiers only. The journal owns the signed requests, grants and
// receipts. File objects and upload credentials never enter the draft store.
function fileStatus(work, file, index) {
  const part = work.part(index);
  const reservation = part.completed.get("upload_reserve");
  const added = part.completed.get("attachment_add");
  const uncertain = [...part.keys].map(k => part.app.writes.unresolved(k)?.commandId).filter(Boolean);
  return {name: file.name, size: file.size, sha256: reservation?.result?.sha256,
    upload: reservation?.result?.upload_id, reservedBy: reservation?.command_id,
    attachedBy: added?.command_id, uncertain};
}

export function captureReceipt(work, files) {
  const receipt = work.completed.get("task_create");
  const pending = [...work.keys].map(k => work.app.writes.unresolved(k)?.commandId).filter(Boolean);
  return {command: receipt?.command_id, ticket: receipt?.result?.id, revision: receipt?.result?.revision,
    pending, files: files.map((file, index) => fileStatus(work, file, index))};
}

export function showRecovery(form, record, reset) {
  const recovery = record.captureRecovery;
  form.querySelector("fieldset").disabled = true;
  form.querySelector('[type="submit"]').disabled = true;
  const warning = form.querySelector('[role="alert"]');
  warning.textContent = recovery.ticket
    ? "Ticket " + recovery.ticket + " was created. Check the ticket before attaching missing files."
    : "A previous send was interrupted. Check the project and pending commands before starting another ticket.";
  const list = el("ul");
  for (const file of recovery.files) list.append(el("li", {text: file.name +
    (file.attachedBy ? " — attached" : " — check attachment")}));
  const fresh = button("Start a different ticket", async () => {
    if (!window.confirm("Keep the previous receipt and start a blank ticket?")) return;
    fresh.disabled = true;
    try {
      await reset();
      form.reset();
      list.remove();
      fresh.remove();
      warning.textContent = "";
      form.querySelector("fieldset").disabled = false;
      form.querySelector('[type="submit"]').disabled = false;
    } catch {
      warning.textContent = "Receipt could not be archived. The previous ticket is protected.";
      fresh.disabled = false;
    }
  });
  warning.after(list, fresh);
}
