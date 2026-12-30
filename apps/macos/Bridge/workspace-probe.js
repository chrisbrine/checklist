
// Runs only in the signed bundle against the isolated service, after the
// shared owner write and read-back. Never submit an administrative form.
{
  const attachment = "/v1/web" + project.slice(3) + "/tickets/ticket-one/attachments/" + result.object_series_id;
  const path = attachment + "/original?object_version=" + object_version + "&sha256=" + sha256 + "&download=1";
  window.webkit.messageHandlers.checklistMac.postMessage({probeDownload: path});
  await waitFor(() => window.checklistMacDownloadVerified !== undefined);
  if (!window.checklistMacDownloadVerified) throw new Error("Native file verification failed");
  const wrong = path.replace(sha256, "0".repeat(64));
  const refused = await window.checklistMacDownload(wrong).then(() => false, () => true);
  if (!refused) throw new Error("Stale download accepted");
  const keyed = key => document.querySelector('[data-key="' + key + '"]');
  const open = () => document.querySelector("dialog.owner-dialog[open]");
  const button = (parent, label) => [...parent.querySelectorAll("button")]
    .find(node => node.textContent === label && !node.disabled);
  const select = async key => {
    const node = await waitFor(() => keyed(key));
    node.click();
    await waitFor(() => keyed(key)?.getAttribute("aria-current") === "page");
  };
  for (const surface of ["overview", "activity", "agents", "all"]) await select("nav:" + surface);
  await select("project:" + projectId);
  for (const tab of ["epics", "info", "tickets"]) await select("tab:" + tab);
  if (!window.checklistMacAction("switch")) throw new Error("Missing project switcher");
  await waitFor(() => open()?.querySelector(".owner-picker button")?.textContent === "Native smoke");
  open().close();
  if (!window.checklistMacAction("project")) throw new Error("Missing project action");
  await waitFor(() => open()?.querySelector('form[data-owner="project_create"]'));
  open().close();
  if (!window.checklistMacAction("settings")) throw new Error("Missing settings action");
  button(open(), "Desktop settings").click();
  await waitFor(() => button(open(), "Save Diagnostics…") && button(open(), "Restore default"));
  open().close();
  const areas = [
    ["Project settings", "project_settings_save"],
    ["Epics and Triages", "triage_create"],
    ["Integrations", "integration_check_start"],
    ["Devices and access", "rename_computer"],
    ["Storage and backups", "backup_create"],
    ["Media rounds", "media_round_create"],
    ["Review types and intake", "media_intake_preview"],
  ];
  for (const [label, method] of areas) {
    if (!window.checklistMacAction("settings")) throw new Error("Missing settings action");
    button(open(), label).click();
    const action = await waitFor(() => open()?.querySelector('[data-action="' + method + '"]'));
    action.click();
    await waitFor(() => open()?.querySelector('form[data-owner="' + method + '"]'));
    open().close();
  }
}
