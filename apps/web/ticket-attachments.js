import {button, el, note} from "./dom.js";
import {ticketReads} from "./ticket-routes.js";

export async function ticketFiles(work, project, ticket, cursor) {
  const page = await work.page(ticketReads.attachmentsMore(project, ticket, cursor));
  if (!page.rows.every(row => row.project_id === project && row.task_id === ticket)) {
    throw new Error("The ticket changed. Reopen the list of files.");
  }
  return page;
}

export function managedPicker(form, work, project, ticket) {
  const files = new Map();
  const list = el("div");
  const status = note("", "hint");
  let cursor;
  const more = button("Use existing ticket files", async () => {
    more.disabled = true;
    try {
      const page = await ticketFiles(work.part("originals"), project, ticket, cursor);
      for (const row of page.rows) {
        if (row.is_reference || row.availability !== "available" || !row.sha256) continue;
        const input = el("input", {attrs: {type: "checkbox"}});
        input.onchange = () => input.checked ? files.set(row.id, row) : files.delete(row.id);
        list.append(el("label", {className: "owner-check"}, input, row.display_name));
      }
      cursor = page.next_cursor;
      more.hidden = !cursor;
      more.textContent = "Load more files";
      status.textContent = list.childElementCount ? "" : "No available managed files here.";
    } catch { status.textContent = "Could not load these files. Try again."; }
    finally { more.disabled = false; }
  });
  form.querySelector("fieldset").append(more, status, list);
  return files;
}
