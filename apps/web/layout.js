import {el, replace} from "./dom.js";
import {glyph} from "./glyphs.js";
import {integrationGlyph} from "./integrations-model.js";
import {host} from "./host.js";
import {interrupted} from "./loader.js";
import {desktop} from "./media-host.js";
import {desktopOverview} from "./read.js";
import {navToHash, parseNavHash, paths} from "./routes.js";
import {canShowVersions} from "./workspace-pages.js";

const navStorageKey = "checklist.nav.v1";

const byId = id => document.getElementById(id);

export const ui = {
  shell: byId("shell"),
  main: byId("main"),
  versions: byId("versions"),
  rail: byId("rail"),
  workspaceNav: byId("workspace-nav"),
  projects: byId("projects"),
  mainHeading: byId("main-heading"),
  headingIcon: byId("heading-icon"),
  tabs: byId("tabs"),
  toolbar: byId("toolbar"),
  list: byId("list"),
  status: byId("status"),
  pager: byId("pager"),
  pagerStatus: byId("pager-status"),
  loadMore: byId("load-more"),
  detailHeading: byId("detail-heading"),
  detailBody: byId("detail-body"),
  back: byId("back"),
  navToggle: byId("nav-toggle"),
  announcer: byId("announcer"),
  refresh: byId("refresh"),
  native: byId("native-page"),
  mode: byId("mode"),
};

/** The layouts of style.css. Their limits grow with the text, as its container queries do: 1,100 and 720 px at the usual size. */
const rootPixels = () => Number.parseFloat(globalThis.getComputedStyle?.(document.documentElement)?.fontSize) || 15;
const isWide = () => window.innerWidth >= 73.3 * rootPixels();
const isNarrow = () => window.innerWidth < 48 * rootPixels();

export function announce(text) {
  ui.announcer.textContent = "";
  window.requestAnimationFrame(() => { ui.announcer.textContent = text; });
}

/** The header badge: owner writes are available only where a project grants them. */
export function setMode(writable) {
  ui.mode.textContent = writable ? "Owner actions" : "Read-only";
}

export function setStatus(text, stale = false) {
  ui.status.textContent = text;
  ui.shell.classList.toggle("stale", stale);
}

export function setNav(open) {
  ui.shell.dataset.nav = open ? "open" : "closed";
  ui.navToggle.setAttribute("aria-expanded", open ? "true" : "false");
  if (open) ui.rail.querySelector("[aria-current]")?.focus();
}

/** The name of the main part for a screen reader: `name`, else its heading. The heading of a round is the round. */
export function nameMain(name) {
  ui.main.setAttribute(name ? "aria-label" : "aria-labelledby", name ?? "main-heading");
  ui.main.removeAttribute(name ? "aria-labelledby" : "aria-label");
}

/** Show the detail pane; at narrower widths it replaces the list until Back. */
export function showDetail(title, move = true) {
  ui.detailHeading.textContent = title;
  ui.back.textContent = ui.shell.dataset.surface === "media" ? "Close" : "Back";
  ui.shell.dataset.view = "detail";
  if (move) ui.detailHeading.focus({preventScroll: isWide()});
}

/** Return to the list and restore focus to the row that opened the detail. */
export function showList(triggerKey) {
  ui.shell.dataset.view = "list";
  const row = triggerKey ? ui.list.querySelector(`[data-key="${CSS.escape(triggerKey)}"]`) : null;
  (row ?? ui.mainHeading).focus();
}

export function focusMain() {
  if (isNarrow()) setNav(false);
  ui.mainHeading.focus();
}

/** A place of the rail. In the compact layout only its sign shows, and its name is the tooltip. */
function navButton(label, current, onClick, key, icon = null) {
  return el("li", {}, el("button", {
    className: "nav-item",
    attrs: {type: "button", "aria-current": current ? "page" : null, title: label},
    data: icon ? {key} : {key, initial: [...label.trim()][0]?.toUpperCase() ?? "?"},
    on: {click: onClick},
  }, icon, el("span", {className: "nav-name", text: label})));
}

// Desktop Info has no rail or Media tab. The main pane still needs its own verified heading icon.
export function hostedInfo(state) {
  if (state.tab !== "info" || document.documentElement.dataset.chrome !== "host") return false;
  const {kind, capabilities} = host();
  const start = capabilities?.start;
  return kind === "desktop" && capabilities?.chrome === "host" &&
    start?.tab === "info" && start.project === state.project;
}

/** Learn a project's exact icon metadata once; failures leave the text-only header. */
export async function loadHeadingIcon(app, projectId) {
  const {icons} = app.state;
  if (icons.has(projectId)) return;
  try {
    const result = await app.run(app.iconLane, signal =>
      app.reader.json(paths.project(projectId), "decodeProjectDetail", {project_id: projectId}, signal));
    icons.set(projectId, result.data.item.icon ?? null);
  } catch (error) {
    if (interrupted(error)) return;
    icons.set(projectId, null);
  }
  if (app.state.icons !== icons) return;
  app.paintRail();
  if (app.state.project === projectId) setHeadingIcon(app.icon("heading", projectId));
}

/** Show a project icon beside the main heading, or nothing. */
export function setHeadingIcon(node) {
  ui.headingIcon.replaceChildren(...(node ? [node] : []));
  ui.headingIcon.hidden = !node;
}

/** Workspace destinations and the granted project list; `icon(id)` gives a known project icon or null. */
export function renderRail(state, go, icon = () => null) {
  if (hostedInfo(state)) return;
  if (state.surface === "overview" && document.documentElement.dataset.chrome === "host" && desktopOverview(host())) return;
  const surfaces = [
    ["overview", "Overview", "overview"],
    ["all", "All Tickets", "list"],
    ["inbox", "Needs You", "bell"],
    ["agents", "Agents", "people"],
    ["activity", "Activity", "activity"],
    ...(state.hasIntegrations && state.integrationsSupported !== false ? [["integrations", "Integrations", "link"]] : []),
  ];
  ui.workspaceNav.replaceChildren(...surfaces.map(([surface, label, sign]) =>
    navButton(label, state.surface === surface, () => go({surface}), `nav:${surface}`,
      sign === "link" ? integrationGlyph("link") : glyph(sign))));
  if (!state.projects.length) {
    ui.projects.replaceChildren(el("li", {className: "hint", text: "No projects are available."}));
    return;
  }
  ui.projects.replaceChildren(...state.projects.map(project =>
    navButton(project.name, state.surface === "project" && state.project === project.id,
      () => go({surface: "project", project: project.id, tab: "tickets"}), `project:${project.id}`, icon(project.id))));
}

/** Project tabs: Tickets, Epics, Media review in a project with review types, and Info. */
export function renderTabs(state, go) {
  const isProject = state.surface === "project", isMedia = isProject && state.tab === "media", reviews = state.reviews.get(state.project);
  const isInfo = isProject && state.tab === "info";
  ui.shell.dataset.surface = isMedia ? "media" : isInfo ? "info" : state.surface;
  ui.tabs.hidden = !isProject;
  showVersions(state);
  const label = reviews?.count ? `Media review (${reviews.count})` : "Media review";
  const words = text => (text.startsWith("Media review") ? [el("span", {text: "Media"}), el("span", {className: "wide", text: " review"}), el("span", {className: "visually-hidden", text: text.slice(12)})] : [el("span", {text})]);
  const tabs = !isProject ? [] : [["tickets", "Tickets"], ["epics", "Epics"], ...(isMedia || reviews?.isShown ? [["media", label]] : []), ["info", "Info"]];
  replace(ui.tabs, tabs.map(([tab, label]) => el("button", {
    className: "tab",
    attrs: {type: "button", "aria-current": state.tab === tab ? "page" : null},
    data: tab === "media" && reviews?.count ? {key: `tab:${tab}`, count: reviews.count} : {key: `tab:${tab}`},
    on: {click: () => go({surface: "project", project: state.project, tab})},
  }, ...words(label))), {passive: true, announce});
}

/** In the desktop app a page can also be the app's own one. The switch is there only when the app offers it. */
function showVersions(state) {
  if (!ui.versions) return;
  const host = desktop();
  const isTicketsOrEpics = state.surface === "all" || (state.surface === "project" && (state.tab === "tickets" || state.tab === "epics"));
  const canSwitch = canShowVersions(state) || (isTicketsOrEpics && host.can("native_page") && host.can("ticket_selection"));
  ui.versions.hidden = !canSwitch;
}

function pagerSummary(state) {
  if (state.error) return state.error;
  if (state.loading) return state.total ? `Loading more (${state.loaded ?? 0} of ${state.total} loaded)…` : "Loading more…";
  if (state.hasMore) return state.total ? `Showing ${state.loaded ?? 0} of ${state.total}` : "";
  return "";
}

export function setPager(state = {}) {
  const showButton = Boolean(state.error) || (Boolean(state.hasMore) && !state.loading);
  ui.pagerStatus.textContent = pagerSummary(state);
  ui.loadMore.textContent = state.error ? "Retry loading more" : "Load more";
  ui.loadMore.disabled = false;
  ui.loadMore.hidden = !showButton;
}

export function readStoredNav() {
  const fromHash = parseNavHash(globalThis.window?.location?.hash ?? "");
  if (fromHash) return fromHash;
  try {
    const raw = globalThis.window?.localStorage?.getItem(navStorageKey);
    return raw ? JSON.parse(raw) : null;
  } catch {
    return null;
  }
}

export function writeStoredNav(nav) {
  try { globalThis.window?.localStorage?.setItem(navStorageKey, JSON.stringify(nav)); } catch {}
  try {
    const loc = globalThis.window?.location;
    const hash = navToHash(nav);
    if (loc && typeof globalThis.window?.history?.replaceState === "function" && loc.hash !== hash) {
      globalThis.window.history.replaceState(null, "", `${loc.pathname ?? "/"}${loc.search ?? ""}${hash}`);
    }
  } catch {}
}

export function clearStoredNav() {
  try { globalThis.window?.localStorage?.removeItem(navStorageKey); } catch {}
  try {
    const loc = globalThis.window?.location;
    if (loc?.hash && typeof globalThis.window?.history?.replaceState === "function") {
      globalThis.window.history.replaceState(null, "", `${loc.pathname ?? "/"}${loc.search ?? ""}`);
    }
  } catch {}
}

function scrollRoot() {
  return isWide() ? document.getElementById("main") : null;
}

function paneScrolls(box) {
  if (!box) return false;
  const overflow = globalThis.getComputedStyle?.(box)?.overflowY;
  if (overflow && overflow !== "auto" && overflow !== "scroll") return false;
  if ((box.scrollHeight ?? 0) > (box.clientHeight ?? 0)) return true;
  return overflow === "auto" || overflow === "scroll" ? (box.clientHeight ?? 0) > 0 : (box.scrollTop ?? 0) > 0;
}

function paneScrollTop(box) {
  if (typeof ui.list?.getBoundingClientRect === "function" && typeof box.getBoundingClientRect === "function") {
    const listRect = ui.list.getBoundingClientRect(), boxRect = box.getBoundingClientRect();
    if (listRect.height > 0 || listRect.top !== boxRect.top) return Math.max(0, boxRect.top - listRect.top);
  }
  return box.scrollTop || 0;
}

function windowScrollTop() {
  if (typeof ui.list?.getBoundingClientRect === "function") {
    const rect = ui.list.getBoundingClientRect();
    if (rect.height > 0 || rect.top !== 0) return Math.max(0, -rect.top);
  }
  return globalThis.window?.scrollY || globalThis.document?.documentElement?.scrollTop
    || globalThis.document?.scrollingElement?.scrollTop || 0;
}

/** Active scroll container geometry (wide #main pane vs narrow window scroll). */
export function scrollViewport() {
  const box = document.getElementById?.("main");
  const usePane = paneScrolls(box);
  const height = usePane
    ? (box.clientHeight || 0)
    : (globalThis.window?.innerHeight || globalThis.document?.documentElement?.clientHeight || 0);
  const triagesEl = ui.list?.querySelector?.(".triages-section");
  return {
    scrollTop: usePane ? paneScrollTop(box) : windowScrollTop(),
    height,
    triagesHeight: triagesEl?.offsetHeight > 0 ? triagesEl.offsetHeight : 0,
  };
}

export function pagerNearBottom(marginPx) {
  if (typeof ui.pager?.getBoundingClientRect !== "function") return false;
  const rect = ui.pager.getBoundingClientRect();
  if (!rect.width && !rect.height && !rect.top) return false;
  const limit = scrollRoot()?.getBoundingClientRect?.()?.bottom ?? (window.innerHeight || 0);
  return limit > 0 && rect.top <= limit + marginPx;
}

/** Attach IntersectionObserver and scroll listeners on the active list container for live pagination. */
export function observePager(marginPx, onIntersect, onScroll) {
  if (typeof window === "undefined") return;
  window.addEventListener?.("scroll", onScroll, {passive: true});
  document.getElementById?.("main")?.addEventListener?.("scroll", onScroll, {passive: true});
  if (typeof IntersectionObserver !== "function" || !ui.pager) return;
  let observer = null;
  const attach = () => {
    observer?.disconnect();
    observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) onIntersect();
    }, {root: scrollRoot(), rootMargin: `0px 0px ${marginPx}px 0px`});
    observer.observe(ui.pager);
  };
  attach();
  let wasWide = isWide();
  window.addEventListener?.("resize", () => { if (wasWide !== isWide()) { wasWide = !wasWide; attach(); } });
}
