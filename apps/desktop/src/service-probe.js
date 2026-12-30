// Only installed in an isolated profile connected to the disposable loopback fixture.
const waitFor = async check => {
  const until = Date.now() + 10000;
  while (Date.now() < until) {
    const result = check();
    if (result) return result;
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  throw new Error("Form did not reach the expected state");
};
await waitFor(() => document.getElementById("projects")?.textContent.includes("Native smoke"));
await place("smoke-rendered");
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
await place("smoke-receipt");
