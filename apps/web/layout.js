import {rememberRoute, supported} from "./desktop-workspace.js";
import {el, replace} from "./dom.js";
import {glyph} from "./glyphs.js";
import {integrationGlyph} from "./integrations-model.js";
import {host} from "./host.js";
import {interrupted} from "./loader.js";
import {desktopOverview} from "./read.js";
import {navToHash, parseNavHash, paths} from "./routes.js";
import {invalidateLayoutCache, mainOverflowY, onListScroll, rootFontPx} from "./web-helpers.js";

const navStorageKey = "checklist.nav.v1";
const byId = id => document.getElementById(id);

export const ui = {
  shell: byId("shell"), main: byId("main"), rail: byId("rail"), workspaceNav: byId("workspace-nav"),
  projects: byId("projects"), mainHeading: byId("main-heading"), headingIcon: byId("heading-icon"),
  tabs: byId("tabs"), toolbar: byId("toolbar"), list: byId("list"), status: byId("status"),
  pager: byId("pager"), pagerStatus: byId("pager-status"), loadMore: byId("load-more"),
  detailHeading: byId("detail-heading"), detailBody: byId("detail-body"), back: byId("back"),
  navToggle: byId("nav-toggle"), announcer: byId("announcer"), refresh: byId("refresh"), mode: byId("mode"),
};

/** The layouts of style.css. Their limits grow with the text, as its container queries do: 1,100 and 720 px at the usual size. */
const isWide = () => window.innerWidth >= 73.3 * rootFontPx();
const isNarrow = () => window.innerWidth < 48 * rootFontPx();

let announceRaf = null;
export function announce(text) {
  if (announceRaf !== null) globalThis.cancelAnimationFrame?.(announceRaf);
  ui.announcer.textContent = "";
  announceRaf = window.requestAnimationFrame(() => { announceRaf = null; ui.announcer.textContent = text; });
}

/** The header badge: owner writes are available only where a project grants them. */
export function setMode(writable) {
  ui.mode.textContent = writable ? "Owner actions" : "Read-only";
  ui.mode.classList.toggle("visually-hidden", Boolean(writable));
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

/** The name of the main part for a screen reader: `name`, else its heading. */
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
  (row ?? ui.mainHeading).focus({preventScroll: ui.shell.dataset.surface === "media" && document.documentElement.dataset.chrome === "host"});
}

export function focusMain() { if (isNarrow()) setNav(false); ui.mainHeading.focus(); }

function iconAlive(node) {
  if (!node || node.dataset?.released === "true" || node.isConnected === false) return false;
  const img = node.tagName === "IMG" ? node : node.querySelector?.("img");
  return !img || (img.dataset?.released !== "true" && img.isConnected !== false);
}

function syncNavIcon(btn, label, iconKey, makeIcon) {
  if (iconKey !== null && btn._iconNode && btn._iconKey === iconKey && iconAlive(btn._iconNode)) return;
  const next = makeIcon();
  if (!next) {
    const initial = [...label.trim()][0]?.toUpperCase() ?? "?";
    if (btn.dataset.initial !== initial) btn.dataset.initial = initial;
    if (btn._iconNode) { btn._iconNode.remove(); btn._iconNode = btn._iconKey = null; }
    return;
  }
  if (next === btn._iconNode && iconAlive(next)) { btn._iconKey = iconKey; return; }
  delete btn.dataset.initial;
  btn._iconNode?.remove();
  btn.insertBefore(next, btn._nameEl);
  btn._iconNode = next; btn._iconKey = iconKey;
}

function setNavState(li, {label, current, onClick, iconKey, makeIcon}) {
  const btn = li.firstChild;
  li._go = onClick;
  if (current) btn.setAttribute("aria-current", "page");
  else btn.removeAttribute("aria-current");
  if (btn.getAttribute("title") !== label) btn.setAttribute("title", label);
  if (btn._nameEl && btn._nameEl.textContent !== label) btn._nameEl.textContent = label;
  syncNavIcon(btn, label, iconKey, makeIcon);
}

function makeNavItem(spec) {
  const icon = spec.makeIcon(), nameEl = el("span", {className: "nav-name", text: spec.label});
  const btn = el("button", {
    className: "nav-item",
    attrs: {type: "button", "aria-current": spec.current ? "page" : null, title: spec.label},
    data: icon ? {key: spec.key} : {key: spec.key, initial: [...spec.label.trim()][0]?.toUpperCase() ?? "?"},
    on: {click: () => li._go?.()},
  }, icon, nameEl);
  Object.assign(btn, {_nameEl: nameEl, _iconNode: icon ?? null, _iconKey: spec.iconKey ?? null});
  const li = el("li", {}, btn);
  li._navKey = spec.key; li._go = spec.onClick;
  return li;
}

/** Patch a rail `<ul>` in place so clicking a project or switching tabs reuses all existing `<li>` nodes. */
function patchNavList(container, specs) {
  const existing = new Map();
  for (const child of [...container.childNodes]) {
    if (child._navKey) existing.set(child._navKey, child);
    else child.remove();
  }
  const desired = new Set(specs.map(s => s.key));
  for (const [key, li] of existing) if (!desired.has(key)) li.remove();
  let cursor = container.firstChild;
  for (const spec of specs) {
    const li = existing.get(spec.key);
    const node = li ? (setNavState(li, spec), li) : makeNavItem(spec);
    if (node === cursor) cursor = cursor.nextSibling;
    else container.insertBefore(node, cursor);
  }
}

export function hostedInfo(state) {
  if (state.tab !== "info" || document.documentElement.dataset.chrome !== "host") return false;
  const {kind, capabilities} = host(), start = capabilities?.start;
  return kind === "desktop" && capabilities?.chrome === "host" && start?.tab === "info" && start.project === state.project;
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

export function setHeadingIcon(node) {
  ui.headingIcon.replaceChildren(...(node ? [node] : []));
  ui.headingIcon.hidden = !node;
}

const iconSig = (state, id) => {
  const m = state.icons?.get?.(id);
  return m ? `${m.object_id ?? ""}:${m.version ?? ""}:${m.sha256 ?? ""}` : null;
};

/** Workspace destinations and the granted project list; `icon(id)` gives a known project icon or null. */
export function renderRail(state, go, icon = () => null) {
  if (hostedInfo(state)) return;
  if (state.surface === "overview" && document.documentElement.dataset.chrome === "host" && desktopOverview(host())) return;
  const surfaces = [
    ["overview", "Overview", "overview"], ["agents", "Agents", "people"], ["inbox", "Needs You", "bell"],
    ["activity", "Activity", "activity"], ["all", "All Tickets", "list"],
    ...(state.hasIntegrations && state.integrationsSupported !== false ? [["integrations", "Integrations", "link"]] : []),
  ];
  patchNavList(ui.workspaceNav, surfaces.map(([surface, label, sign]) => ({
    key: `nav:${surface}`, label, current: state.surface === surface, onClick: () => go({surface}),
    iconKey: sign, makeIcon: () => (sign === "link" ? integrationGlyph("link") : glyph(sign)),
  })));
  if (!state.projects.length) {
    ui.projects.replaceChildren(el("li", {className: "hint", text: "No projects are available."}));
    return;
  }
  patchNavList(ui.projects, state.projects.map(project => ({
    key: `project:${project.id}`, label: project.name,
    current: state.surface === "project" && state.project === project.id,
    onClick: () => go({surface: "project", project: project.id, tab: "tickets"}),
    iconKey: iconSig(state, project.id), makeIcon: () => icon(project.id),
  })));
}

/** Project tabs: Tickets, Epics, Media review in a project with review types, and Info. */
export function renderTabs(state, go) {
  const isProject = state.surface === "project", isMedia = isProject && state.tab === "media", reviews = state.reviews.get(state.project);
  const isInfo = isProject && state.tab === "info";
  ui.shell.dataset.surface = isMedia ? "media" : isInfo ? "info" : state.surface;
  ui.tabs.hidden = !isProject;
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

function pagerSummary(state) {
  if (state.error) return state.error;
  if (state.loading) return state.total ? `Loading more (${state.loaded ?? 0} of ${state.total} loaded)…` : "Loading more…";
  return state.hasMore && state.total ? `Showing ${state.loaded ?? 0} of ${state.total}` : "";
}

export function setPager(state = {}) {
  const showButton = Boolean(state.error) || (Boolean(state.hasMore) && !state.loading);
  ui.pagerStatus.textContent = pagerSummary(state);
  ui.loadMore.textContent = state.error ? "Retry loading more" : "Load more";
  ui.loadMore.disabled = false;
  ui.loadMore.hidden = !showButton;
}

export function readStoredNav(owner) {
  const fromHash = parseNavHash(globalThis.window?.location?.hash ?? "");
  const home = owner ? {surface: "overview"} : null;
  if (fromHash || supported("workspaces")) return fromHash ?? home;
  try { const raw = globalThis.window?.localStorage?.getItem(navStorageKey); return raw ? JSON.parse(raw) : home; }
  catch { return home; }
}

export function writeStoredNav(nav) {
  rememberRoute(navToHash(nav));
  try { globalThis.window?.localStorage?.setItem(navStorageKey, JSON.stringify(nav)); } catch {}
  try {
    const loc = globalThis.window?.location, hash = navToHash(nav);
    if (loc && typeof globalThis.window?.history?.replaceState === "function" && loc.hash !== hash) {
      globalThis.window.history.replaceState(null, "", `${loc.pathname ?? "/"}${loc.search ?? ""}${hash}`);
    }
  } catch {}
}

export function clearStoredNav() {
  rememberRoute("");
  try { globalThis.window?.localStorage?.removeItem(navStorageKey); } catch {}
  try {
    const loc = globalThis.window?.location;
    if (loc?.hash && typeof globalThis.window?.history?.replaceState === "function") {
      globalThis.window.history.replaceState(null, "", `${loc.pathname ?? "/"}${loc.search ?? ""}`);
    }
  } catch {}
}

const scrollRoot = () => (isWide() ? document.getElementById("main") : null);

function paneScrolls(box) {
  if (!box) return false;
  const overflow = mainOverflowY(box);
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
  const box = document.getElementById?.("main"), usePane = paneScrolls(box);
  const height = usePane ? (box.clientHeight || 0) : (globalThis.window?.innerHeight || globalThis.document?.documentElement?.clientHeight || 0);
  const triagesEl = ui.list?.querySelector?.(".triages-section");
  return {scrollTop: usePane ? paneScrollTop(box) : windowScrollTop(), height, triagesHeight: triagesEl?.offsetHeight > 0 ? triagesEl.offsetHeight : 0};
}

export function pagerNearBottom(marginPx) {
  if (typeof ui.pager?.getBoundingClientRect !== "function") return false;
  const rect = ui.pager.getBoundingClientRect();
  if (!rect.width && !rect.height && !rect.top) return false;
  const limit = scrollRoot()?.getBoundingClientRect?.()?.bottom ?? (window.innerHeight || 0);
  return limit > 0 && rect.top <= limit + marginPx;
}

/** Attach IntersectionObserver and rAF-coalesced scroll listener on the active list container for live pagination. */
export function observePager(marginPx, onIntersect, onScroll) {
  if (typeof window === "undefined") return () => {};
  const unsub = onListScroll(onScroll);
  if (typeof IntersectionObserver !== "function" || !ui.pager) return unsub;
  let observer = null, wasWide = isWide();
  const attach = () => {
    observer?.disconnect();
    observer = new IntersectionObserver(entries => { if (entries.some(entry => entry.isIntersecting)) onIntersect(); },
      {root: scrollRoot(), rootMargin: `0px 0px ${marginPx}px 0px`});
    observer.observe(ui.pager);
  };
  const onResize = () => { invalidateLayoutCache(); if (wasWide !== isWide()) { wasWide = !wasWide; attach(); } };
  attach();
  window.addEventListener?.("resize", onResize);
  return () => { unsub(); observer?.disconnect(); window.removeEventListener?.("resize", onResize); };
}
