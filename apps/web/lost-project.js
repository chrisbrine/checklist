/* What leaves the page with a project that its reader may not see any more (CL-1026). Its rows, details, cursors and pictures go in the same step that takes over the new list
 * of projects. They cannot wait for the next read, because that one can fail or take long, and the page is in sight in the meantime. */
import {note, releaseMedia} from "./dom.js";
import {clearOpenExternalCards} from "./integrations-card.js";
import {nameMain, setHeadingIcon, setPager, ui} from "./layout.js";
import {dropLostDrafts} from "./write-view.js";
import {clearBrowserRowMenu} from "./ticket-row.js";

/** A list of several projects goes whole. Its order, its numbers, the choices of its filters and its cursor were made with the project that left. */
function forgetList(app) {
  releaseMedia(ui.list);
  for (const part of [app.deck, app.rounds, app.reviewPage, app.main]) part.clear();
  clearOpenExternalCards();
  clearBrowserRowMenu();
  ui.toolbar.replaceChildren();
  ui.list.replaceChildren(note("Loading…", "hint"));
  setPager({hasMore: false});
}

/** The page was about the lost project alone. The next read gives it another name. */
function forgetHeading() {
  setHeadingIcon(null);
  nameMain(null);
  ui.mainHeading.textContent = "Checklist";
  ui.tabs.replaceChildren();
}

/** A record of a lost project closes, and so does the way back to one. */
function forgetDetail({detail, state}, isKept) {
  if (detail.view && !isKept(detail.view.project)) {
    detail.clear();
    state.selected = null;
    ui.shell.dataset.view = "list";
  }
  detail.history.items = detail.history.items.filter(({view}) => isKept(view.project));
}

/**
 * `before` are the projects that the page knew. Gives whether its list went away and has to be read. Overview, Agents, Activity and Project info do the same by themselves: a new
 * start of the page builds them anew, and `applyGrants` tells them a change.
 */
export function forgetLost(app, before) {
  const {main, state} = app, kept = new Set(state.projects.map(({id}) => id)), isKept = id => kept.has(id), lost = before.filter(({id}) => !isKept(id));
  if (!lost.length) return false;
  if (!isKept(state.overviewProject)) state.overviewProject = null;
  if (!isKept(state.agentProject)) state.agentProject = null;
  const hasList = !main.tells && (state.surface !== "project" || !isKept(state.project));
  if (hasList) forgetList(app);
  if (main.needsYou) main.needsYou.forgetLost();
  forgetDetail(app, isKept);
  app.inspector.teardown();
  dropLostDrafts(app);
  for (const {id} of lost) state.icons.delete(id);
  if (state.surface === "project" && !isKept(state.project)) forgetHeading();
  app.paintRail();
  app.shelf.forgetHidden();
  app.notify("");
  return hasList;
}
