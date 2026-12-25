import {TakeStage, el, replace} from "./dom.js";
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

/** Project tabs: Tickets, Epics, Media review in a project with review types, and Info. */
export function renderTabs(state, go) {
  const isProject = state.surface === "project", isMedia = isProject && state.tab === "media", reviews = state.reviews.get(state.project);
  ui.shell.dataset.surface = isMedia ? "media" : state.surface;
  ui.tabs.hidden = !isProject;
  const label = reviews?.count ? `Media review (${reviews.count})` : "Media review";
  const tabs = !isProject ? [] : [["tickets", "Tickets"], ["epics", "Epics"], ...(isMedia || reviews?.isShown ? [["media", label]] : []), ["info", "Info"]];
  replace(ui.tabs, tabs.map(([tab, label]) => el("button", {
    className: "tab",
    text: label,
    attrs: {type: "button", "aria-current": state.tab === tab ? "page" : null},
    data: {key: `tab:${tab}`},
    on: {click: () => go({surface: "project", project: state.project, tab})},
  })), {passive: true, announce});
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
export function scrollViewport(measureTriages = false) {
  const box = document.getElementById?.("main");
  const usePane = paneScrolls(box);
  const height = usePane
    ? (box.clientHeight || 0)
    : (globalThis.window?.innerHeight || globalThis.document?.documentElement?.clientHeight || 0);
  const triagesEl = measureTriages ? ui.list?.querySelector?.(".triages-section") : null;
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
  wide.addEventListener?.("change", attach);
}

/** A card is in view with a fifth of its height, or when it covers two fifths of the window: a fifth of a very high card can be higher than the window.
 * Of the first card any part is enough, so that a low window does not wait for a scroll. */
const seenPart = 0.2, seenWindow = 0.4;
const idleStages = 12;

/** The pictures of the Media review page. Those in view play, one file loads at a time, and a new rendering of the list keeps them. */
export class TakeDeck {
  paused = Boolean(globalThis.window?.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches);
  #stages = new Map();
  #slots = new Map();
  #waiting = [];
  #active = null;
  #pause = null;
  #watch = null;

  /** `onError()` runs after any refused or failed load, so the page can recheck its session. */
  constructor(onError = () => {}) {
    this.onError = onError;
    if (typeof IntersectionObserver === "function") this.#watch = new IntersectionObserver(seen => this.#look(seen), {threshold: Array.from({length: 11}, (_, step) => step * seenPart / 10)});
  }

  /** The place of a card's pictures in the next rendering. `about` has the stated rate and the name of the take. It has their height until `place()` moves them there. */
  slot(key, pieces, about) {
    const slot = el("div", {className: "take-slot"}), known = this.#stages.get(key);
    if (known) slot.style.minHeight = `${known.element.offsetHeight}px`;
    else {
      const stage = new TakeStage(this, key, pieces, about);
      this.#stages.set(key, stage);
      this.#watch?.observe(stage.element);
    }
    this.#slots.set(key, slot);
    return slot;
  }

  /** Moves every picture into its place and lets go of those that are not on the page any more. */
  place() {
    for (const [key, stage] of this.#stages) {
      const slot = this.#slots.get(key);
      if (!slot) this.#drop(key, stage);
      else if (stage.element.parentNode !== slot) {
        slot.append(stage.element);
        slot.style.minHeight = "";
      }
    }
    this.#slots.clear();
  }

  pause(on) {
    this.paused = on;
    for (const stage of this.#stages.values()) stage.follow();
  }

  /** A hidden tab plays and loads nothing. */
  wake() { for (const stage of this.#stages.values()) stage.resume(); }

  #look(entries) {
    for (const {target, isIntersecting, intersectionRatio, intersectionRect} of entries) {
      const found = [...this.#stages].find(([, stage]) => stage.element === target);
      if (!found) continue;
      const [key, stage] = found;
      if (!target.isConnected) this.#drop(key, stage);
      else this.#see(key, stage, isIntersecting && (intersectionRatio >= seenPart || intersectionRect.height >= window.innerHeight * seenWindow || (intersectionRatio > 0 && target === document.querySelector(".take-stage"))));
    }
  }

  #see(key, stage, visible) {
    if (visible === stage.visible) return;
    stage.visible = visible;
    if (visible) {
      this.#stages.delete(key);
      this.#stages.set(key, stage);
      this.load(stage);
    } else if (this.#active?.stage === stage) stage.unload([this.#active.piece]);
    stage.resume();
    const idle = [...this.#stages.values()].filter(other => !other.visible && other.pieces.some(piece => piece.state === "ready"));
    idle.slice(0, Math.max(idle.length - idleStages, 0)).forEach(other => other.unload());
  }

  load(stage) {
    for (const piece of stage.pieces) if (piece.state === "new" && !this.#waiting.some(item => item.piece === piece)) this.#waiting.push({stage, piece});
    this.turn();
  }

  /** Asks for a file again after a pause, behind the others that wait. Nothing else ends the pause but Retry. */
  later(stage, piece, pause) {
    this.done(piece);
    setTimeout(() => {
      if (piece.state === "resting") piece.state = "new";
      this.load(stage);
    }, pause);
  }

  turn() { queueMicrotask(() => this.#next()); }

  /** The gateway answers two media requests of a reader at a time. The thumbnails use one, and an open inspector both. */
  #next() {
    if (document.hidden) return;
    this.#waiting = this.#waiting.filter(({stage, piece}) => stage.visible && piece.state === "new");
    if (this.#active || !this.#waiting.length) return;
    clearTimeout(this.#pause);
    if (document.querySelector?.("dialog[open]")) return void (this.#pause = setTimeout(() => this.#next(), 500));
    // Two long clips that still load while they play need both answers.
    const open = [...this.#stages.values()].reduce((sum, stage) => sum + stage.open, 0);
    if (open > 1) return this.#waiting.forEach(({stage, piece}) => stage.say(piece, "Waits for longer takes that still load. Pause one to go on."));
    this.#active = this.#waiting.shift();
    this.#active.stage.start(this.#active.piece);
  }

  done(piece) {
    if (this.#active?.piece === piece) this.#active = null;
    this.turn();
  }

  #drop(key, stage) {
    this.#watch?.unobserve(stage.element);
    this.#stages.delete(key);
    stage.end();
    stage.pieces.forEach(piece => this.done(piece));
  }

  clear() {
    this.#waiting = [];
    this.#slots.clear();
    for (const [key, stage] of this.#stages) this.#drop(key, stage);
  }
}
