import {App} from "./app.js";
import {announce, setNav, setStatus, ui} from "./layout.js";
import {Workspace} from "./live.js";
import {deadlineMilliseconds} from "./loader.js";
import {loadWebCore} from "./read.js";

let workspace;

/** Explicit authorization refusal: clear all protected page memory and stop reconnecting. */
function clearAccess() {
  workspace.revoke("Checklist access is required. Use Refresh after signing in.");
  announce("Checklist access ended.");
}

function wire(app) {
  ui.refresh.disabled = false;
  ui.refresh.addEventListener("click", () => void workspace.bootstrap(true));
  ui.back.addEventListener("click", () => app.detail.close());
  ui.navToggle.addEventListener("click", () => setNav(ui.shell.dataset.nav !== "open"));
  ui.next.addEventListener("click", () => app.page(1));
  ui.previous.addEventListener("click", () => app.page(-1));
  window.addEventListener("pagehide", () => workspace.revoke("Checklist closed this page's data. Reload to continue."));
  window.addEventListener("pageshow", event => { if (event.persisted) void workspace.bootstrap(false); });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") workspace.recheck();
  });
}

try {
  setStatus("Loading Checklist…");
  const core = await loadWebCore(deadlineMilliseconds);
  const app = new App(core, clearAccess);
  workspace = new Workspace(app);
  wire(app);
  void workspace.bootstrap(false);
} catch {
  setStatus("Checklist could not start. Reload the page to try again.");
}
