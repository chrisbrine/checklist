// Only installed in an isolated profile connected to the disposable loopback fixture.
const waitFor = async check => {
  const until = Date.now() + 10000;
  while (Date.now() < until) {
    const result = check();
    if (result) return result;
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  throw new DOMException("Form did not reach the expected state", "TimeoutError");
};
await waitFor(() => document.getElementById("projects")?.textContent.includes("Native smoke"));
await place("smoke-rendered");
smokeStage = "ticket";
const title = "Native verification __COMMAND__";
const projectId = "desktop-smoke";
const project = "/v1/projects/p1_6465736b746f702d736d6f6b65";
const create = await waitFor(() => [...document.querySelectorAll("button")].find(b => b.textContent === "New ticket"));
create.click();
const form = await waitFor(() => document.querySelector('dialog[open] form[data-owner="task_create"]'));
form.elements.namedItem("title").value = title;
form.elements.namedItem("epic_id").value = "epic";
form.elements.namedItem("brief").value = "Shared form verification";
form.elements.namedItem("kind").value = "question";
form.elements.namedItem("readiness").value = "ready";
form.requestSubmit();
// finishForm closes this dialog only after OwnerWrites has decoded a successful receipt.
await waitFor(() => !form.closest("dialog")?.open);
const page = await host.fetch(project + "/tickets");
if (!page.ok || !(await page.text()).includes(title)) throw new Error("Missing persisted ticket");

smokeStage = "upload";
const write = async (suffix, args) => {
  const response = await host.httpWrite({
    path: project + "/uploads" + suffix, projectId, args, commandId: crypto.randomUUID(),
  });
  if (!response.ok) throw new Error("Upload operation rejected");
  return response.json();
};
const bytes = new TextEncoder().encode("Checklist desktop attachment");
const sha256 = "632484c78f61a75b462e4af23fc09998c9f67d5328f5d83a9939046656a23967";
const {result: reservation} = await write("", {
  kind: "attachment", task_id: "ticket-one", name: "check.txt", size: bytes.length, sha256,
});
const {upload_id, reservation_command_id, object_version} = reservation;
const put = transfer => host.uploadBytes({path: transfer.path, uploadToken: transfer.upload_token, body: bytes});
const interrupted = await put(reservation.transfer).catch(() => null);
if (interrupted?.ok) throw new Error("Expected the fixture to interrupt the first PUT");
const {data} = await write("/" + upload_id + "/reissue", {reservation_command_id, object_version, sha256});
if (!(await put(data.transfer)).ok) throw new Error("Reissued transfer failed");
const {result} = await write("/" + upload_id + "/commit", {});
if (result.state !== "published" || result.sha256 !== sha256) throw new Error("Publish failed");
const binding = await import(new URL("./checklist_web_core.js", location.href).href);

smokeStage = "inbox";
const observed = new Set();
addEventListener("checklistChange", ({detail}) => {
  if (detail.project === projectId && detail.kind === "request" && detail.classes.includes("needs_you")) {
    observed.add(detail.id);
  }
});
const nav = document.querySelector('[data-key="nav:inbox"]');
nav.click();
for (const [id, count] of [["answer", "1"], ["cancel", "2"]]) {
  await waitFor(() => {
    smokeStage = id + " event";
    if (!observed.has(id)) return false;
    smokeStage = id + " row";
    if (!document.body.textContent.includes("Native inbox " + id)) return false;
    smokeStage = id + " count";
    return nav.querySelector(".owner-count")?.textContent === count;
  });
}

smokeStage = "request receipts";
const checkRequest = async (suffix, id, rev, expected, extra = {}) => {
  const method = "human_request_" + suffix;
  const commandId = crypto.randomUUID();
  const args = {request_id: id, expected_revision: rev, form_revision: 1, ...extra};
  for (let attempt = 0; attempt < 2; attempt++) {
    const response = await host.write({method, projectId, args, commandId});
    const scope = {method, command_id: commandId, project_id: projectId};
    const {result} = host.decodeReceipt(binding, await response.text(), scope);
    if (result.request_id !== id || result.state !== expected || result.revision !== String(rev + 1)) {
      throw new Error("Unexpected request receipt");
    }
  }
};
await checkRequest("snooze", "cancel", 1, "pending", {snoozed: true});
await checkRequest("cancel", "cancel", 2, "canceled");
await checkRequest("answer", "answer", 1, "answered");
const requests = await host.fetch(project + "/requests/answer");
if (!requests.ok || !(await requests.text()).includes('"answered"')) throw new Error("Missing answer");

smokeStage = "composer";
// Drive the packaged composer through its normal input, persistence and submit listeners.
document.querySelector('[data-key="nav:all"]').click();
const ticket = await waitFor(() => {
  const row = document.querySelector('button.ticket[data-key*="ticket-one"]');
  if (!row) document.querySelectorAll('#list [aria-expanded="false"]').forEach(button => button.click());
  return row;
});
ticket.click();
const notes = await waitFor(() => document.querySelector('#detail [data-segment="notes"]'));
notes.click();
const note = "Note __COMMAND__";
const trigger = await waitFor(() => document.querySelector('[data-key="notes:focus-strip"]'));
trigger.click();
const field = await waitFor(() => document.querySelector('dialog[open] form[data-owner="message_send"] textarea[data-draft-key]'));
const ui = field.closest("form");
const edit = text => {
  field.value = text;
  field.dispatchEvent(new Event("input", {bubbles: true}));
};
edit("x".repeat(16385));
const alert = ui.querySelector("[data-draft-warning]");
await waitFor(() => !alert.hidden);
edit("  " + note + "\n");
await waitFor(() => alert.hidden);
ui.requestSubmit();
await waitFor(() => !ui.closest("dialog")?.open);
const draftKey = JSON.parse(field.dataset.draftKey);
const deadline = Date.now() + 3000;
while (await window.checklistDrafts.get(draftKey)) {
  if (Date.now() > deadline) throw new Error("Confirmed draft remained");
  await new Promise(resolve => setTimeout(resolve, 50));
}
const history = await host.fetch(project + "/history?task_id=ticket-one&limit=50");
if (!history.ok || !(await history.text()).includes(note)) throw new Error("Missing note");
const messageId = crypto.randomUUID();
const method = "message_send";
const args = {task_id: "ticket-one", body: "Replay __COMMAND__"};
let original;
for (let attempt = 0; attempt < 2; attempt++) {
  const response = await host.write({method, projectId, args, commandId: messageId});
  const scope = {method, command_id: messageId, project_id: projectId};
  const receipt = host.decodeReceipt(binding, await response.text(), scope);
  if (!receipt.result.message_id || (original && original !== receipt.result.message_id)) {
    throw new Error("Unexpected message replay");
  }
  original = receipt.result.message_id;
}
smokeStage = "workspace checks";
