/* Shared Epics tab list with whole-catalog progress matching native, search generation guard and archived toggle (CL-864 T6: rows 111-113). */
import {badge, button, el, note} from "./dom.js";
import {projectInfoButton} from "./rail.js";
import {scopedKey} from "./routes.js";
import {ticketReads} from "./ticket-routes.js";

const bidiPattern = /[\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069\0]/g;

/** Strip bidirectional control marks and NUL bytes from untrusted display text. */
export function cleanText(value) {
  return value === null || value === undefined ? "" : String(value).replace(bidiPattern, "");
}

/** Parse a non-negative decimal string or integer count; returns null when absent or invalid. */
export function parseCount(value) {
  if (value === null || value === undefined || value === "") return null;
  const num = Number(value);
  return Number.isInteger(num) && num >= 0 ? num : null;
}

/** Format an RFC 3339 timestamp concisely for display without leaking raw punctuation errors. */
export function formatDate(iso) {
  if (!iso || typeof iso !== "string") return null;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return cleanText(iso);
  return new Intl.DateTimeFormat("en-US", {month: "short", day: "numeric", year: "numeric", timeZone: "UTC"}).format(date);
}

/**
 * Compute whole-catalog Epic progress strictly from server counts (`completed_count` / `ticket_count`),
 * never from currently loaded rows and never guessing `completed_count` on older servers.
 */
export function epicProgress(epic) {
  const total = parseCount(epic?.ticket_count) ?? 0;
  const rawDone = parseCount(epic?.completed_count);
  if (rawDone === null) {
    const noun = total === 1 ? "ticket" : "tickets";
    return {done: null, total, ratio: null, text: `${total} ${noun}`, label: `${total} ${noun}`};
  }
  const done = Math.min(rawDone, total);
  const ratio = total > 0 ? done / total : 0;
  return {done, total, ratio, text: `${done} of ${total} done`, label: `${done} of ${total} tickets done`};
}

/** Render the thin accessible progress bar and whole-catalog count for an Epic. */
export function renderEpicProgress(epic) {
  const info = epicProgress(epic);
  if (info.done === null) return el("span", {className: "epic-progress-text micro quiet", text: info.text});
  const fill = el("span", {className: "epic-progress-fill"});
  fill.style.setProperty("--progress", `${Math.round(info.ratio * 100)}%`);
  const bar = el("span", {
    className: "epic-progress-track",
    attrs: {
      role: "progressbar",
      "aria-valuemin": "0",
      "aria-valuemax": String(info.total),
      "aria-valuenow": String(info.done),
      "aria-label": info.label,
    },
  }, fill);
  return el("span", {className: "epic-progress"}, bar, el("span", {className: "epic-progress-text micro quiet", text: info.text}));
}

/**
 * Generation-guarded Epics catalog controller (row 112 & 05bc802b).
 * Every change of project, search text or archived toggle advances the generation and aborts stale requests
 * so late replies from an older search are dropped cleanly.
 */
export class EpicCatalogController {
  #generation = 0;
  #abort = null;
  #timer = null;
  #fetch;
  #onChange;
  #debounceMs;

  project = null;
  text = "";
  archived = false;
  rows = [];
  nextCursor = null;
  loading = false;
  loadingMore = false;
  error = null;

  constructor({fetchPage, onChange = () => {}, debounceMs = 300}) {
    this.#fetch = fetchPage;
    this.#onChange = onChange;
    this.#debounceMs = debounceMs;
  }

  get generation() { return this.#generation; }

  #resetRun() {
    clearTimeout(this.#timer);
    this.#timer = null;
    this.#abort?.abort();
    this.#abort = new AbortController();
    this.#generation += 1;
    return {gen: this.#generation, signal: this.#abort.signal};
  }

  dispose() {
    clearTimeout(this.#timer);
    this.#abort?.abort();
    this.#abort = null;
  }

  setProject(project) {
    if (this.project === project && this.rows.length) return Promise.resolve(false);
    this.project = project;
    this.text = "";
    this.archived = false;
    this.rows = [];
    this.nextCursor = null;
    this.error = null;
    return this.load();
  }

  setArchived(archived) {
    const next = Boolean(archived);
    if (this.archived === next) return Promise.resolve(false);
    this.archived = next;
    return this.load();
  }

  setSearch(text, {immediate = false} = {}) {
    const next = String(text ?? "");
    if (this.text === next && !this.error) return Promise.resolve(false);
    this.text = next;
    clearTimeout(this.#timer);
    if (immediate || this.#debounceMs <= 0) return this.load();
    return new Promise(resolve => {
      this.#timer = setTimeout(() => { void this.load().then(resolve); }, this.#debounceMs);
    });
  }

  async load() {
    if (!this.project) return false;
    const {gen, signal} = this.#resetRun();
    this.loading = true;
    this.loadingMore = false;
    this.error = null;
    this.#onChange(this.snapshot());
    return this.#runFetch(gen, signal, null, false);
  }

  async loadMore() {
    if (!this.project || !this.nextCursor || this.loading || this.loadingMore) return false;
    const gen = this.#generation;
    const signal = this.#abort?.signal ?? new AbortController().signal;
    this.loadingMore = true;
    this.error = null;
    this.#onChange(this.snapshot());
    return this.#runFetch(gen, signal, this.nextCursor, true);
  }

  #isStale(gen, signal) {
    return gen !== this.#generation || signal.aborted;
  }

  #applyReply(reply, append) {
    const incoming = Array.isArray(reply?.rows) ? reply.rows : [];
    this.rows = append && !reply?.reset ? mergeUniqueEpics(this.rows, incoming) : incoming;
    this.nextCursor = reply?.has_more ? reply.next_cursor ?? null : null;
    this.loading = false;
    this.loadingMore = false;
    this.error = null;
    this.#onChange(this.snapshot());
  }

  #applyFailure(error) {
    this.loading = false;
    this.loadingMore = false;
    this.error = cleanText(error?.message || "Could not load Epics.");
    this.#onChange(this.snapshot());
  }

  async #runFetch(gen, signal, cursor, append) {
    const path = ticketReads.epics(this.project, {text: this.text, archived: this.archived}, cursor);
    try {
      const reply = await this.#fetch(path, {project: this.project, cursor, signal, generation: gen});
      if (this.#isStale(gen, signal)) return false;
      this.#applyReply(reply, append);
      return true;
    } catch (error) {
      if (this.#isStale(gen, signal)) return false;
      if (error?.code === "CURSOR_RESET" && append) return this.load();
      this.#applyFailure(error);
      return false;
    }
  }

  snapshot() {
    return {
      project: this.project, text: this.text, archived: this.archived, rows: this.rows,
      hasMore: Boolean(this.nextCursor), loading: this.loading, loadingMore: this.loadingMore,
      error: this.error, generation: this.#generation,
    };
  }
}

function mergeUniqueEpics(existing, incoming) {
  const seen = new Set(existing.map(row => scopedKey(row.project_id, row.id)));
  return [...existing, ...incoming.filter(row => {
    const key = scopedKey(row.project_id, row.id);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  })];
}

/** Ask the desktop host to open the native New Epic sheet (never signs). */
export function openNewEpic(host, projectId) {
  if (!host?.can?.("group_form") || !projectId) return Promise.resolve(false);
  return host.ask("group_form", {project_id: projectId, group: "epic", form: "new"}).then(() => true);
}

function renderToolbar(state, ctx) {
  const input = el("input", {
    className: "group-search-input",
    attrs: {type: "search", placeholder: "Search Epics…", "aria-label": "Search Epics", value: state.text ?? ""},
    data: {key: "epics:search"},
    on: {
      input: event => ctx.onSearch?.(event.currentTarget.value),
      keydown: event => {
        if (event.key === "Escape" && event.currentTarget.value) {
          event.preventDefault();
          event.currentTarget.value = "";
          ctx.onSearch?.("", {immediate: true});
        }
      },
    },
  });
  input.value = state.text ?? "";
  const clearBtn = state.text
    ? button("✕", () => ctx.onSearch?.("", {immediate: true}), {
      className: "icon group-search-clear", attrs: {"aria-label": "Clear Epic search"}, data: {key: "epics:clear"},
    })
    : null;
  const archivedBtn = button("Archived", () => ctx.onToggleArchived?.(!state.archived), {
    className: "group-toggle",
    attrs: {"aria-pressed": state.archived ? "true" : "false"},
    data: {key: "epics:archived"},
  });
  const canCreate = Boolean(ctx.host?.can?.("group_form") && state.project && !ctx.projectArchived);
  const newBtn = canCreate
    ? button("New Epic…", () => void Promise.resolve(ctx.onNewEpic ? ctx.onNewEpic() : openNewEpic(ctx.host, state.project)).catch(() => {}), {
      className: "group-primary", data: {key: "epics:new"},
    })
    : null;
  return el("div", {className: "group-toolbar", attrs: {role: "search", "aria-label": "Filter Epics"}},
    el("div", {className: "group-search-box"}, input, clearBtn),
    archivedBtn, projectInfoButton(ctx.host, state.project), newBtn);
}

function renderEpicRow(epic, ctx) {
  const rowKey = `epic:${scopedKey(epic.project_id, epic.id)}`;
  const selected = ctx.selectedKey === rowKey;
  const previewText = cleanText(epic.summary || epic.brief || "");
  const title = cleanText(epic.title || epic.name || epic.key);
  return el("li", {className: "epic-item"},
    el("button", {
      className: "row epic-row",
      attrs: {type: "button", "aria-current": selected ? "true" : null},
      data: {key: rowKey},
      on: {click: event => ctx.onSelectEpic?.(epic, event.currentTarget)},
    },
    el("span", {className: "epic-main"},
      el("span", {className: "epic-title", text: title}),
      el("span", {className: "key", text: cleanText(epic.key)}),
      epic.archived ? badge("Archived", "neutral") : null),
    renderEpicProgress(epic),
    previewText ? el("span", {className: "epic-brief small quiet", text: previewText}) : null));
}

function renderEmpty(state, ctx) {
  if (state.error) {
    return el("div", {className: "group-empty"},
      note(state.error, "warning"),
      ctx.onRetry ? button("Try now", () => ctx.onRetry(), {data: {key: "epics:retry"}}) : null);
  }
  if (state.loading) return note("Loading Epics…", "hint");
  if (state.text) {
    return el("div", {className: "group-empty"},
      note("No Epic matches."),
      button("Clear search", () => ctx.onSearch?.("", {immediate: true}), {data: {key: "epics:clear-empty"}}));
  }
  const canCreate = Boolean(ctx.host?.can?.("group_form") && state.project && !ctx.projectArchived);
  return el("div", {className: "group-empty"},
    note(state.archived ? "No archived Epics." : "No Epics yet."),
    !state.archived && canCreate
      ? button("New Epic…", () => void Promise.resolve(ctx.onNewEpic ? ctx.onNewEpic() : openNewEpic(ctx.host, state.project)).catch(() => {}), {data: {key: "epics:new-empty"}})
      : null);
}

/** Render the shared Epics tab toolbar, progress rows and Load more footer (rows 111-113). */
export function renderEpicsView(state, ctx = {}) {
  const rows = Array.isArray(state?.rows) ? state.rows : [];
  const body = rows.length
    ? el("ul", {className: "rows epic-rows", attrs: {"aria-label": "Epics"}}, ...rows.map(epic => renderEpicRow(epic, ctx)))
    : renderEmpty(state ?? {}, ctx);
  const more = state?.hasMore
    ? el("div", {className: "pager"},
      button(state.loadingMore ? "Loading…" : "Load more Epics", () => ctx.onLoadMore?.(), {
        attrs: {disabled: Boolean(state.loadingMore)}, data: {key: "epics:more"},
      }))
    : null;
  return el("section", {className: "epics-view", attrs: {"aria-label": "Epics"}}, renderToolbar(state ?? {}, ctx), body, more);
}
