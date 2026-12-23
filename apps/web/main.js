import {App} from "./app.js";
import {announce, setNav, setStatus, ui} from "./layout.js";
import {Workspace} from "./live.js";
import {deadlineMilliseconds} from "./loader.js";
import {loadWebCore} from "./read.js";

let workspace;
let app;

/** Explicit authorization refusal: clear saved navigation, protected page memory and stop reconnecting. */
function clearAccess() {
  app?.forgetNav();
  workspace.revoke("Checklist access is required. Use Refresh after signing in.");
  announce("Checklist access ended.");
}

function wire(current) {
  ui.refresh.disabled = false;
  ui.refresh.addEventListener("click", () => void workspace.bootstrap(true));
  ui.back.addEventListener("click", () => current.detail.close());
  ui.navToggle.addEventListener("click", () => setNav(ui.shell.dataset.nav !== "open"));
  ui.loadMore.addEventListener("click", () => current.loadMore(true));
  current.main.observeScroll();
  window.addEventListener("hashchange", () => current.syncFromHash());
  window.addEventListener("pagehide", () => workspace.revoke("Checklist closed this page's data. Reload to continue."));
  window.addEventListener("pageshow", event => { if (event.persisted) void workspace.bootstrap(false); });
  document.addEventListener("visibilitychange", () => {
    current.deck.wake();
    if (document.visibilityState === "visible") workspace.recheck();
  });
}

try {
  setStatus("Loading Checklist…");
  const core = await loadWebCore(deadlineMilliseconds);
  app = new App(core, clearAccess);
  workspace = new Workspace(app);
  wire(app);
  void workspace.bootstrap(false);
} catch {
  setStatus("Checklist could not start. Reload the page to try again.");
}
