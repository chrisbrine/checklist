import {el, replace} from "./dom.js";
import {announce, setPager, setStatus, ui} from "./layout.js";
import {infoView} from "./project-view.js";
import {placeOf} from "./routes.js";
import {infoRetry, readInfoPart} from "./workspace-info.js";
import {cancelled} from "./workspace-overview-reads.js";

const names = ["project", "policy", "taxonomy"];

/** Keep compatible GETs until the workspace host advertises the extended read. Reuse only visible
 * sections for this exact project, so the normal session wipe also forgets any stale copies. */
export async function loadInfo(pane, signal, mode) {
  const {app} = pane, project = app.state.project;
  const existing = [...ui.list.childNodes];
  const sections = infoView({}, app.shelf).map((loading, index) => {
    const previous = existing[index];
    return previous?.dataset?.infoProject === project ? previous : el("div", {data: {infoProject: project}}, loading);
  });
  const draw = passive => replace(ui.list, sections, {passive, announce, placed: () => app.deck.place()});
  pane.clear(placeOf(app.state));
  ui.toolbar.replaceChildren();
  setPager({hasMore: false});
  draw(mode === "passive");
  if (mode === "enter") ui.mainHeading.focus();
  const results = await Promise.all(names.map(async (name, index) => {
    const part = await readInfoPart(app.reader, project, name, signal, {extended: false});
    if (cancelled(signal) || project !== app.state.project || ui.list.childNodes[index] !== sections[index]) return;
    const old = sections[index], stale = part.retryable && old.dataset.loaded;
    const content = stale ? old.childNodes[0] : infoView({[name]: part.value}, app.shelf)[index];
    const retry = part.value.error && infoRetry(name, () => pane.load("refresh"), stale);
    const slot = el("div", {data: {infoProject: project}}, content, retry);
    if (part.value.data || stale) slot.dataset.loaded = "true";
    sections[index] = slot;
    draw(true);
    return part.failure;
  })).catch(error => {
    // A lost session can interrupt one read while its siblings are still pending.
    if (!cancelled(signal) && ui.list.childNodes[0] === sections[0]) ui.list.replaceChildren();
    throw error;
  });
  if (cancelled(signal) || project !== app.state.project) return false;
  const failure = results.find(Boolean);
  setStatus(failure ? "Some project information couldn’t load. Try Refresh." : "", Boolean(failure));
  if (failure && mode === "passive") throw failure;
  return failure ?? true;
}
