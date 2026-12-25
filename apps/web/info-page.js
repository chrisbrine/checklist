import {replace} from "./dom.js";
import {announce, setPager, setStatus, ui} from "./layout.js";
import {failureText, interrupted, settledFailure} from "./loader.js";
import {infoView} from "./project-view.js";
import {paths, placeOf} from "./routes.js";

async function readPart(app, path, decoder, signal) {
  try { return {value: await app.reader.json(path, decoder, {project_id: app.state.project}, signal), failure: null}; }
  catch (error) {
    if (interrupted(error)) throw error;
    return {value: {error: failureText(error, false, "empty")}, failure: settledFailure(error) ? null : error};
  }
}

/** The Info tab of the list pane. Each part is read on its own, so a refused one does not hide the others. */
export async function loadInfo(pane, signal, mode) {
  const {app} = pane, project = app.state.project, parts = {};
  let failure = null;
  for (const [name, path, decoder] of [
    ["project", paths.project(project), "decodeProjectDetail"], ["policy", paths.policy(project), "decodePolicy"],
    ["taxonomy", paths.taxonomy(project), "decodeTaxonomy"],
  ]) {
    const part = await readPart(app, path, decoder, signal);
    parts[name] = part.value;
    failure ??= part.failure;
  }
  pane.clear(placeOf(app.state));
  ui.toolbar.replaceChildren();
  replace(ui.list, infoView(parts, app.shelf), {passive: mode === "passive", announce, placed: () => app.deck.place()});
  setPager({hasMore: false});
  setStatus(failure ? failureText(failure, false, "empty") : "", Boolean(failure));
  if (mode === "enter") ui.mainHeading.focus();
  if (failure && mode === "passive") throw failure;
  return failure ?? true;
}
