/* Project rail enhancements: search from 12 projects on, folded archived projects group,
 * sidebar hide/show and draggable/keyboard separators, plus archived project banner (CL-864 T2: rows 15-17, 119). */
import {button, el, note} from "./dom.js";
import {glyph} from "./glyphs.js";
import {Lane, failureText, interrupted} from "./loader.js";
import {ReadRefused} from "./read.js";
import {ticketReads} from "./ticket-routes.js";
import {stripBidi} from "./web-helpers.js";

const railWidthKey = "checklist.rail.width.v1", railHiddenKey = "checklist.rail.hidden.v1";
const minRailPx = 160, maxRailPx = 360, defaultRailPx = 208, minDetailPx = 390, maxDetailPx = 660, defaultDetailPx = 480;
/** The desktop tab bar leaves Project Info to the hosted Tickets and Epics toolbars. */
export function projectInfoButton(host, projectId) {
  if (!projectId || !host?.can?.("open_project")) return null;
  return button("Project Info", () => void host.ask("open_project", {project_id: projectId}).catch(() => {}), {
    className: "quiet-button", data: {key: "toolbar:project-info"},
  });
}

export const projectSearchThreshold = 12;
const byId = id => document.getElementById(id);

function clamp(val, lo, hi) { return Math.max(lo, Math.min(hi, Math.round(val))); }

function readInt(key, fallback, lo, hi) {
  try {
    const raw = Number(globalThis.window?.localStorage?.getItem(key));
    return Number.isFinite(raw) && raw >= lo && raw <= hi ? Math.round(raw) : fallback;
  } catch { return fallback; }
}

function writeVal(key, val) {
  try { globalThis.window?.localStorage?.setItem(key, String(val)); } catch {}
}

/** Build a draggable and keyboard-adjustable `role="separator"` handle. */
export function createSeparator({label, min, max, value, reverse = false, onChange}) {
  let current = clamp(value, min, max);
  const sep = el("div", {
    className: "pane-separator",
    attrs: {
      role: "separator", "aria-orientation": "vertical", "aria-label": label,
      "aria-valuemin": String(min), "aria-valuemax": String(max), "aria-valuenow": String(current), tabindex: "0",
    },
    data: {separator: label},
  });
  const setWidth = next => {
    current = clamp(next, min, max);
    sep.setAttribute("aria-valuenow", String(current));
    onChange(current);
  };
  sep.addEventListener("keydown", event => {
    const step = event.shiftKey ? 32 : 16;
    const dir = reverse ? -1 : 1;
    if (event.key === "ArrowRight") { event.preventDefault(); setWidth(current + step * dir); }
    else if (event.key === "ArrowLeft") { event.preventDefault(); setWidth(current - step * dir); }
    else if (event.key === "Home") { event.preventDefault(); setWidth(min); }
    else if (event.key === "End") { event.preventDefault(); setWidth(max); }
  });
  sep.addEventListener("pointerdown", event => {
    event.preventDefault();
    const startX = event.clientX, startW = current;
    let raf = null, latestX = startX;
    const apply = () => { raf = null; setWidth(startW + (latestX - startX) * (reverse ? -1 : 1)); };
    const move = ev => {
      latestX = ev.clientX;
      if (raf !== null) return;
      if (typeof window.requestAnimationFrame === "function") raf = window.requestAnimationFrame(apply);
      else apply();
    };
    const end = () => {
      if (raf !== null) { globalThis.cancelAnimationFrame?.(raf); raf = null; }
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", end);
      window.removeEventListener("pointercancel", end);
      window.removeEventListener("blur", end);
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", end);
    window.addEventListener("pointercancel", end);
    window.addEventListener("blur", end);
  });
  return {node: sep, setWidth, getWidth: () => current};
}

/** Banner rendered above the list when viewing an archived project (row 119). */
export function renderArchivedBanner(project, host) {
  if (!project?.archived) return null;
  const restore = host?.owner?.canRestore
    ? button("Restore project…", () => host.owner.restore(project))
    : host?.can("native_sheet")
    ? button("Restore project…", () => { void host.ask("native_sheet", {project_id: project.id, sheet: "project_settings"}).catch(() => {}); }, {
      className: "quiet-button", data: {key: "archived:restore"},
    })
    : null;
  return el("div", {className: "archived-banner notice", attrs: {role: "status"}},
    el("span", {text: "This project is archived. You can read everything."}), restore);
}

/** Enhances `#rail` with project search (>= 12), folded archived projects, hide/show and resizable separators. */
export class RailController {
  #lane = new Lane(); #searchText = ""; #archivedOpen = false; #archivedRows = []; #archivedNext = null;
  #archivedStatus = "idle"; #archivedError = null; #railWidth = readInt(railWidthKey, defaultRailPx, minRailPx, maxRailPx);
  #detailWidth = defaultDetailPx; #railHidden = false; #mounted = false;
  #searchHost = null; #archivedHost = null; #railSep = null; #detailSep = null; #hideBtn = null;
  #onDetailResize = null; #app = null; #projectsObserver = null;

  constructor({onDetailResize = null} = {}) {
    this.#onDetailResize = onDetailResize;
    try { this.#railHidden = globalThis.window?.localStorage?.getItem(railHiddenKey) === "1"; } catch {}
  }

  get railWidth() { return this.#railWidth; }
  get detailWidth() { return this.#detailWidth; }
  get railHidden() { return this.#railHidden; }
  get archivedProjects() { return this.#archivedRows; }

  setDetailWidth(px) {
    this.#detailWidth = clamp(px || defaultDetailPx, minDetailPx, maxDetailPx);
    globalThis.document?.documentElement?.style?.setProperty("--detail-width", `${this.#detailWidth}px`);
    this.#detailSep?.setWidth(this.#detailWidth);
  }

  setRailHidden(hidden, shell = document.getElementById("shell")) {
    this.#railHidden = Boolean(hidden);
    if (shell) shell.dataset.railHidden = this.#railHidden ? "true" : "false";
    writeVal(railHiddenKey, this.#railHidden ? "1" : "0");
    if (this.#hideBtn) {
      this.#hideBtn.setAttribute("aria-expanded", this.#railHidden ? "false" : "true");
      this.#hideBtn.setAttribute("aria-label", this.#railHidden ? "Show project sidebar" : "Hide project sidebar");
    }
  }

  mount(app) {
    const rail = document.getElementById("rail"), shell = document.getElementById("shell"), detail = document.getElementById("detail");
    if (!rail || !shell) return;
    document.documentElement.style.setProperty("--rail-width", `${this.#railWidth}px`);
    document.documentElement.style.setProperty("--detail-width", `${this.#detailWidth}px`);
    if (!this.#mounted) {
      this.#mounted = true;
      this.#mountControls(rail, shell, detail);
    }
    this.setRailHidden(this.#railHidden, shell);
    this.sync(app);
  }

  #mountControls(rail, shell, detail) {
    this.#searchHost = el("div", {className: "rail-search-host", attrs: {hidden: true}});
    const projectsList = document.getElementById("projects");
    if (projectsList && projectsList.parentNode === rail && typeof rail.insertBefore === "function") rail.insertBefore(this.#searchHost, projectsList);
    else rail.append(this.#searchHost);
    if (projectsList && typeof MutationObserver === "function") {
      this.#projectsObserver = new MutationObserver(() => this.#filterProjects());
      this.#projectsObserver.observe(projectsList, {childList: true});
    }
    this.#archivedHost = el("div", {className: "rail-archived-host"});
    if (projectsList?.after) projectsList.after(this.#archivedHost);
    else rail.append(this.#archivedHost);
    this.#railSep = createSeparator({
      label: "Resize project sidebar", min: minRailPx, max: maxRailPx, value: this.#railWidth,
      onChange: px => {
        this.#railWidth = px;
        document.documentElement.style.setProperty("--rail-width", `${px}px`);
        writeVal(railWidthKey, px);
      },
    });
    this.#railSep.node.classList.toggle("rail-separator", true);
    rail.append(this.#railSep.node);
    const topbar = typeof shell.querySelector === "function" ? shell.querySelector("header") : null;
    this.#hideBtn = button("Sidebar", () => this.setRailHidden(!this.#railHidden, shell), {
      className: "icon rail-hide-btn",
      attrs: {"aria-label": "Hide project sidebar", "aria-expanded": "true", "aria-controls": "rail"},
      data: {key: "rail:toggle"},
    });
    this.#hideBtn.replaceChildren(glyph("menu"));
    if (topbar && typeof topbar.insertBefore === "function") topbar.insertBefore(this.#hideBtn, topbar.firstChild);
    if (detail) {
      this.#detailSep = createSeparator({
        label: "Resize details pane", min: minDetailPx, max: maxDetailPx, value: this.#detailWidth, reverse: true,
        onChange: px => {
          this.#detailWidth = px;
          document.documentElement.style.setProperty("--detail-width", `${px}px`);
          this.#onDetailResize?.(px);
        },
      });
      this.#detailSep.node.classList.toggle("detail-separator", true);
      if (typeof detail.prepend === "function") detail.prepend(this.#detailSep.node);
      else detail.append(this.#detailSep.node);
    }
  }

  /** Sync project search visibility (>= 12 projects), filter active & archived lists, and keep archived projects out of active list. */
  sync(app) {
    if (!this.#mounted) return;
    this.#app = app;
    const activeCount = (app.state.projects ?? []).filter(p => !p.archived).length;
    const showSearch = activeCount + this.#archivedRows.length >= projectSearchThreshold;
    this.#searchHost.hidden = !showSearch;
    if (showSearch && !this.#searchHost.querySelector("input")) {
      const input = el("input", {
        className: "rail-search",
        attrs: {type: "search", placeholder: "Search projects…", "aria-label": "Search projects", value: this.#searchText},
        data: {key: "rail:search"},
        on: {input: e => { this.#searchText = e.currentTarget.value; this.#filterProjects(); }},
      });
      this.#searchHost.replaceChildren(input);
    }
    this.#filterProjects();
    this.#renderArchived(app);
  }

  #archivedIdSet() {
    const ids = new Set(this.#archivedRows.map(p => p.id));
    for (const p of this.#app?.state?.projects ?? []) if (p.archived) ids.add(p.id);
    return ids;
  }

  #filterProjects() {
    const needle = this.#searchText.trim().toLowerCase(), archivedIds = this.#archivedIdSet();
    const hideBy = li => { li.hidden = Boolean(needle && !li.textContent.toLowerCase().includes(needle)); };
    for (const li of [...(byId("projects")?.querySelectorAll("li") ?? [])]) {
      const key = li.querySelector?.("button")?.dataset?.key ?? "";
      if (key.startsWith("project:") && archivedIds.has(key.slice(8))) li.remove();
      else hideBy(li);
    }
    for (const li of this.#archivedHost?.querySelectorAll("li") ?? []) hideBy(li);
  }

  async loadArchived(app, cursor = null) {
    this.#archivedStatus = "loading";
    this.#archivedError = null;
    this.#renderArchived(app);
    try {
      const res = await app.run(this.#lane, signal => app.reader.json(
        ticketReads.projects({archived: true, cursor}), "decodeProjects", {}, signal,
      ));
      const rows = (res.data?.projects ?? res.data?.rows ?? []).map(p => ({...p, archived: true}));
      this.#archivedRows = cursor ? [...this.#archivedRows, ...rows.filter(r => !this.#archivedRows.some(e => e.id === r.id))] : rows;
      this.#archivedNext = res.data?.has_more ? res.data.next_cursor : null;
      this.#archivedStatus = "ready";
    } catch (error) {
      if (interrupted(error)) return;
      if (error instanceof ReadRefused && (error.status === 400 || error.status === 404)) {
        this.#archivedStatus = "unsupported";
        this.#archivedError = app.owner?.canWrite ? "Archived projects are unavailable on this server."
          : "Archived projects are available on the desktop.";
      } else {
        this.#archivedStatus = "error";
        this.#archivedError = failureText(error);
      }
    }
    this.#renderArchived(app);
  }

  #openArchived(app, project) {
    if (!app.state.projects.some(p => p.id === project.id)) app.state.projects = [...app.state.projects, {...project, archived: true, tickets_readable: true}];
    void app.go({surface: "project", project: project.id, tab: "tickets"});
  }

  #renderArchived(app) {
    if (!this.#archivedHost) return;
    const toggle = el("button", {
      className: "nav-item rail-archived-toggle",
      attrs: {type: "button", "aria-expanded": this.#archivedOpen ? "true" : "false", "aria-controls": "rail-archived-list"},
      data: {key: "rail:archived-toggle"},
      on: {click: () => {
        this.#archivedOpen = !this.#archivedOpen;
        if (this.#archivedOpen && this.#archivedStatus === "idle") void this.loadArchived(app, null);
        else this.#renderArchived(app);
      }},
    }, glyph("down"), el("span", {className: "nav-name", text: "Archived projects"}));
    const body = [];
    if (this.#archivedOpen) {
      if (this.#archivedStatus === "loading" && !this.#archivedRows.length) body.push(note("Loading archived projects…", "hint"));
      else if (this.#archivedStatus === "unsupported") body.push(note(this.#archivedError, "hint"));
      else if (this.#archivedStatus === "error") body.push(note(this.#archivedError, "warning"), button("Try again", () => { void this.loadArchived(app, null); }, {className: "link"}));
      else if (!this.#archivedRows.length) body.push(note("No archived projects.", "hint"));
      else {
        const needle = this.#searchText.trim().toLowerCase();
        body.push(el("ul", {className: "nav-list"}, ...this.#archivedRows.map(p => el("li", {
          attrs: {hidden: Boolean(needle && !p.name.toLowerCase().includes(needle))},
        }, el("button", {
          className: "nav-item",
          attrs: {type: "button", "aria-current": app.state.surface === "project" && app.state.project === p.id ? "page" : null},
          data: {key: `archived-project:${p.id}`, initial: [...p.name.trim()][0]?.toUpperCase() ?? "?"},
          on: {click: () => { this.#archivedHost.closest("dialog")?.close(); this.#openArchived(app, p); }},
        }, el("span", {className: "nav-name", text: stripBidi(p.name)}))))));
        if (this.#archivedNext) body.push(button("Load more", () => { void this.loadArchived(app, this.#archivedNext); }, {className: "link"}));
      }
    }
    this.#archivedHost.replaceChildren(toggle, el("div", {className: "rail-archived-body", attrs: {id: "rail-archived-list", hidden: !this.#archivedOpen}}, ...body));
  }

  clear() {
    this.#lane.abort();
    this.#archivedRows = []; this.#archivedNext = null; this.#archivedStatus = "idle";
    this.#archivedOpen = false; this.#searchText = "";
    this.#archivedHost?.replaceChildren();
    if (this.#searchHost) { this.#searchHost.replaceChildren(); this.#searchHost.hidden = true; }
  }
}
