import {el} from "./dom.js";
import {navToHash, parseNavHash} from "./routes.js";

const navStorageKey = "checklist.nav.v1";

const byId = id => document.getElementById(id);

export const ui = {
  shell: byId("shell"),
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
  mode: byId("mode"),
};

const wide = window.matchMedia("(min-width: 1100px)");
const narrow = window.matchMedia("(max-width: 719.98px)");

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

/** Show the detail pane; at narrower widths it replaces the list until Back. */
export function showDetail(title, move = true) {
  ui.detailHeading.textContent = title;
  ui.shell.dataset.view = "detail";
  if (move) ui.detailHeading.focus({preventScroll: wide.matches});
}

/** Return to the list and restore focus to the row that opened the detail. */
export function showList(triggerKey) {
  ui.shell.dataset.view = "list";
  const row = triggerKey ? ui.list.querySelector(`[data-key="${CSS.escape(triggerKey)}"]`) : null;
  (row ?? ui.mainHeading).focus();
}

export function focusMain() {
  if (narrow.matches) setNav(false);
  ui.mainHeading.focus();
}

function navButton(label, current, onClick, key, icon = null) {
  return el("li", {}, el("button", {
    className: "nav-item",
    attrs: {type: "button", "aria-current": current ? "page" : null},
    data: {key},
    on: {click: onClick},
  }, icon, el("span", {text: label})));
}

/** Show a project icon beside the main heading, or nothing. */
export function setHeadingIcon(node) {
  ui.headingIcon.replaceChildren(...(node ? [node] : []));
  ui.headingIcon.hidden = !node;
}

/** Workspace destinations and the granted project list; `icon(id)` gives a known project icon or null. */
export function renderRail(state, go, icon = () => null) {
  const surfaces = [["all", "All Tickets"], ["inbox", "Needs You"], ["agents", "Agents"]];
  ui.workspaceNav.replaceChildren(...surfaces.map(([surface, label]) =>
    navButton(label, state.surface === surface, () => go({surface}), `nav:${surface}`)));
  if (!state.projects.length) {
    ui.projects.replaceChildren(el("li", {className: "hint", text: "No projects are available."}));
    return;
  }
  ui.projects.replaceChildren(...state.projects.map(project =>
    navButton(project.name, state.surface === "project" && state.project === project.id,
      () => go({surface: "project", project: project.id, tab: "tickets"}), `project:${project.id}`, icon(project.id))));
}

/** Project tabs: Tickets, Epics and Info. */
export function renderTabs(state, go) {
  ui.tabs.hidden = state.surface !== "project";
  if (ui.tabs.hidden) return;
  const tabs = [["tickets", "Tickets"], ["epics", "Epics"], ["info", "Info"]];
  ui.tabs.replaceChildren(...tabs.map(([tab, label]) => el("button", {
    className: "tab",
    text: label,
    attrs: {type: "button", "aria-current": state.tab === tab ? "page" : null},
    data: {key: `tab:${tab}`},
    on: {click: () => go({surface: "project", project: state.project, tab})},
  })));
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
  return wide.matches ? document.getElementById("main") : null;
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
  wide.addEventListener?.("change", attach);
}
