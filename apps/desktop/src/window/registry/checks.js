const phase = __PHASE__;
const waitUntil = async read => {
  const stop = Date.now() + 9000;
  while (!read()) {
    if (Date.now() > stop) throw new Error("Secondary view timed out");
    await new Promise(done => setTimeout(done, 40));
  }
  return read();
};
await waitUntil(() => document.querySelector(".owner-controls:not([hidden])"));
const start = desktop.capabilities.start;
const keyed = key => document.querySelector('[data-key="' + key + '"]');
const selected = key => keyed(key)?.getAttribute("aria-current") === "page";
if (phase === 1) {
  if (Object.keys(start).length) throw new Error("New window inherited a route");
  const {settings} = await place("settings:get");
  await place("settings:" + JSON.stringify({...settings, zoom: 120, muted: ["desktop-smoke"]}));
  (await waitUntil(() => keyed("project:desktop-smoke"))).click();
  (await waitUntil(() => keyed("tab:epics"))).click();
  await waitUntil(() => selected("tab:epics") && location.hash.includes("tab=epics"));
  await place("window:close");
} else if (phase === 2) {
  await waitUntil(() => selected("project:desktop-smoke") && selected("tab:epics"));
  const {settings} = await place("settings:get");
  if (start.project !== "desktop-smoke" || start.tab !== "epics" ||
      settings.zoom !== 120 || !settings.muted.includes("desktop-smoke")) throw new Error("Workspace restore failed");
  await place("window:close");
} else {
  const title = await waitUntil(() => document.querySelector('dialog[open] form[data-owner="task_create"] input[name="title"]'));
  if (window.checklistMacCapture && !window.checklistMacCapture([])) throw new Error("Capture focus failed");
  const brief = title.form.elements.namedItem("brief");
  const notes = "Notes 📘".repeat(2500);
  if (phase === 3) {
    brief.value = notes;
    title.value = "Unsent floating ticket";
    title.dispatchEvent(new Event("input", {bubbles: true}));
  } else {
    await waitUntil(() => title.value === "Unsent floating ticket" && brief.value === notes);
  }
  await window.checklistCloseCapture();
}
