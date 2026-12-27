import {App} from "./app.js";
import {glyph} from "./glyphs.js";
import {announce, setNav, setStatus, ui} from "./layout.js";
import {Workspace} from "./live.js";
import {deadlineMilliseconds} from "./loader.js";
import {desktop, offerPage} from "./media-host.js";
import {loadWebCore} from "./read.js";
import {startAdmin} from "./workspace-admin.js";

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
  ui.back.addEventListener("click", () => { if (current.main.needsYou) current.main.needsYou.close(); else if (!current.pages.closeDetail()) current.detail.close(); });
  ui.navToggle.addEventListener("click", () => setNav(ui.shell.dataset.nav !== "open"));
  ui.loadMore.addEventListener("click", () => current.loadMore(true));
  current.main.observeScroll();
  current.reviewPage.observe();
  ui.native.addEventListener("click", () => {
    if (current.pages.openNative()) return;
    if (current.state.surface === "project" && current.state.tab === "media") return current.reviewPage.openNative();
    const page = current.state.surface === "project" && current.state.tab === "epics" ? "epics" : "tickets";
    void desktop().request("native_page", {project_id: current.state.project, page}).catch(() => {});
  });
  offerPage(window, {refresh: () => void workspace.bootstrap(true), move: delta => current.rounds.move(Math.sign(delta)),
    select: item => void current.rounds.jump(String(item)), playAll: () => current.reviewPage.playAll()});
  if (!current.main.host?.available && window.__checklistPage) {
    const page = window.__checklistPage;
    window.__checklistPage = Object.freeze({...page, find: () => current.pages.find(), back: () => current.pages.closeDetail()});
  }
  window.addEventListener("hashchange", () => current.syncFromHash());
  window.addEventListener("pagehide", () => workspace.revoke("Checklist closed this page's data. Reload to continue."));
  window.addEventListener("pageshow", event => { if (event.persisted) void workspace.bootstrap(false); });
  document.addEventListener("visibilitychange", () => {
    current.deck.wake();
    if (document.visibilityState === "visible") workspace.recheck();
  });
}

async function startWorkspace() {
  ui.navToggle.prepend(glyph("menu"));
  ui.refresh.prepend(glyph("refresh"));
  document.querySelector(".brand").prepend(glyph("check"));
  setStatus("Loading Checklist…");
  const core = await loadWebCore(deadlineMilliseconds);
  app = new App(core, clearAccess);
  workspace = new Workspace(app);
  wire(app);
  void workspace.bootstrap(false);
}

try {
  if (!await startAdmin()) await startWorkspace();
} catch {
  setStatus("Checklist could not start. Reload the page to try again.");
}
