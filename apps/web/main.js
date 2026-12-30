import {host} from "./host.js";

async function boot() {
  const transport = host();
  if (transport.kind === "desktop" && transport.capabilities?.chrome !== "app" && transport.capabilities?.start?.surface === "administration") {
    const {startAdmin} = await import("./workspace-admin.js");
    if (await startAdmin()) return;
  }
  const {startWorkspace} = await import("./workspace-boot.js");
  await startWorkspace(async area => (await import("./workspace-admin.js")).loadAdminPanel(area));
}

boot().catch(() => {
  const status = document.getElementById("status");
  if (status) status.textContent = "Checklist could not start. Reload the page to try again.";
});
