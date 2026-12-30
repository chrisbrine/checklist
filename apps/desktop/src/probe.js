let changed = false;
addEventListener("checklistChange", event => {
  if (event.detail.project === "desktop-smoke" && event.detail.classes.includes("needs_you")) changed = true;
});
const deadline = Date.now() + 20000;
while (!document.getElementById("projects")?.textContent.includes("Native smoke")) {
  if (Date.now() >= deadline) throw new Error("Workspace failed to render");
  await new Promise(resolve => setTimeout(resolve, 50));
}
await place("smoke-rendered");
const commandId = "__COMMAND__";
const response = await host.write({
  method: "task_create", commandId, projectId: "desktop-smoke", args: {title: "Native verification"},
});
const receipt = await response.json();
if (!response.ok || receipt.command_id !== commandId || receipt.status !== "succeeded" ||
    receipt.result?.id !== "smoke-ticket" || receipt.result?.title !== "Native verification") {
  throw new Error("Receipt verification failed");
}
while (!changed) {
  if (Date.now() >= deadline) throw new Error("No live changes");
  await new Promise(resolve => setTimeout(resolve, 50));
}
await place("smoke-receipt");
