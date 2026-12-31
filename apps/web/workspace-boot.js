import {App} from "./app.js";
import {glyph} from "./glyphs.js";
import {announce, setNav, setStatus, ui} from "./layout.js";
import {Workspace} from "./live.js";
import {deadlineMilliseconds} from "./loader.js";
import {offerPage} from "./media-host.js";
import {mountOwnerShell} from "./owner-shell.js";
import {loadWebCore} from "./read.js";
import {ReleaseNotice} from "./release-notice.js";

let workspace;
let app;
let release;

/** Explicit authorization refusal: clear saved navigation, protected page memory and stop reconnecting. A new web release ends every session too, and then the page says that. */
function clearAccess() {
  const ended = "Checklist access is required. Use Refresh after signing in.";
  app?.forgetNav();
  workspace.revoke(ended);
  announce("Checklist access ended.");
  const wasShown = release.isShown; // Then the access can have ended for another reason.
  void release.look(true).then(isUpdated => { if (isUpdated && !wasShown) app.unsay(ended); });
}

function wire(current) {
  ui.refresh.disabled = false;
  ui.refresh.addEventListener("click", () => void workspace.bootstrap(true));
  ui.back.addEventListener("click", () => { if (current.main.needsYou) current.main.needsYou.close(); else if (!current.pages.closeDetail()) void current.detail.back(); });
  ui.navToggle.addEventListener("click", () => setNav(ui.shell.dataset.nav !== "open"));
  ui.loadMore.addEventListener("click", () => current.loadMore(true));
  current.main.observeScroll();
  current.observeMedia();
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

/** Boot the interactive Checklist workspace after checking that this view is not a desktop administration sheet. */
export async function startWorkspace(adminPanel) {
  ui.navToggle.prepend(glyph("menu"));
  ui.refresh.prepend(glyph("refresh"));
  document.querySelector(".brand").prepend(glyph("check"));
  setStatus("Loading Checklist…");
  const core = await loadWebCore(deadlineMilliseconds);
  app = new App(core, clearAccess);
  app.adminPanel = adminPanel;
  workspace = new Workspace(app);
  release = new ReleaseNotice(app.writes.forms, document.querySelector(".topbar"));
  release = (await import("./release-reload.js")).watchRelease(release);
  app.reader.onMisfit = () => void release.look();
  let known = null;
  workspace.onSession = ({csrfToken}) => { // The same token comes from the same gateway, and a release brings a new one.
    if (known !== null && csrfToken !== known) void release.look(true);
    known = csrfToken;
  };
  wire(app);
  mountOwnerShell(app, release, workspace);
  void workspace.bootstrap(false);
}
