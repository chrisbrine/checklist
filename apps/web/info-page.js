import {replace} from "./dom.js";
import {announce, setPager, setStatus, ui} from "./layout.js";
import {infoView} from "./project-view.js";
import {placeOf} from "./routes.js";
import {readInfoPart} from "./workspace-info.js";

/** Keep the compatible Info tab until the workspace host advertises the extended project read. */
export async function loadInfo(pane, signal, mode) {
  const {app} = pane, project = app.state.project, parts = {};
  const results = await Promise.all(["project", "policy", "taxonomy"].map(async name => {
    const part = await readInfoPart(app.reader, project, name, signal, {extended: false});
    parts[name] = part.value;
    return part.failure;
  }));
  signal.throwIfAborted();
  if (project !== app.state.project) return false;
  const failure = results.find(Boolean);
  pane.clear(placeOf(app.state));
  ui.toolbar.replaceChildren();
  replace(ui.list, infoView(parts, app.shelf), {passive: mode === "passive", announce, placed: () => app.deck.place()});
  setPager({hasMore: false});
  setStatus(failure ? "Some project information couldn’t load. Try Refresh." : "", Boolean(failure));
  if (mode === "enter") ui.mainHeading.focus();
  if (failure && mode === "passive") throw failure;
  return failure ?? true;
}
