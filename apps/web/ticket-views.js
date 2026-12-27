/* View popover, saved views (localStorage in browser without search text, host intents on desktop),
 * project default view (?more=1), row display fields, single-key shortcuts and place-note helpers (CL-864 T2: rows 59, 60). */
import {button, el, note} from "./dom.js";
import {Popover, menuHead, menuRow} from "./popover.js";
import {interrupted} from "./loader.js";
import {defaultFilters, scopedKey, scopedParts} from "./routes.js";
import {selectedTagIds} from "./ticket-filter.js";
import {writeTicketsPlace} from "./ticket-intents.js";
import {stripBidi} from "./ticket-row.js";
import {ticketReads} from "./ticket-routes.js";

export const maxSavedViews = 10;
export const maxViewNameLength = 80;
export const viewsStoragePrefix = "checklist.views.v1:";
const prefsStorageKey = "checklist.listprefs.v1";

const groupOptions = [["status", "Status"], ["epic", "Epic"], ["none", "None"]];
const orderOptions = [["manual", "Manual"], ["priority", "Priority"], ["updated_desc", "Recently updated"]];
const fieldOptions = [["tags", "Tags"], ["epic", "Epic"], ["project", "Project"], ["source", "External source"]];

export const defaultRowFields = (isAllTickets = false) => ({tags: false, epic: false, project: Boolean(isAllTickets), source: true});

const stringFilterKeys = [
  ["status", "all"], ["tag", ""], ["tag_mode", "any"], ["planned_assignee", ""],
  ["actual_assignee", ""], ["epic", ""], ["triage", ""], ["source_provider", ""],
  ["external_state", ""], ["group", "status"], ["order", "manual"],
];

/** Strip search text so saved views in a browser never persist search queries. */
export function sanitizeSavedFilters(filters = {}) {
  const surface = filters.surface === "trash" ? "trash" : filters.archived ? "archived" : "tickets";
  const out = {surface, archived: Boolean(filters.archived), tag_ids: Array.isArray(filters.tag_ids) ? [...filters.tag_ids] : []};
  for (const [key, fallback] of stringFilterKeys) out[key] = filters[key] || fallback;
  return out;
}

function readStorage(key) { try { const raw = globalThis.window?.localStorage?.getItem(key); return raw ? JSON.parse(raw) : null; } catch { return null; } }
function writeStorage(key, value) { try { globalThis.window?.localStorage?.setItem(key, JSON.stringify(value)); return true; } catch { return false; } }

/** Load persisted non-sensitive display prefs (row fields and single-key shortcuts toggle). */
export function loadListPrefs() {
  const saved = readStorage(prefsStorageKey);
  return {rowFields: saved?.rowFields && typeof saved.rowFields === "object" ? saved.rowFields : null, singleKeyShortcuts: saved?.singleKeyShortcuts !== false};
}

export const saveListPrefs = prefs => writeStorage(prefsStorageKey, {rowFields: prefs.rowFields ?? null, singleKeyShortcuts: Boolean(prefs.singleKeyShortcuts)});

/** Fetch a project's `default_view` (`?more=1`). Older servers that answer 400/404 return null cleanly. */
export async function loadProjectDefaultView(reader, projectId, signal) {
  if (!projectId) return null;
  try {
    const res = await reader.json(ticketReads.projectMore(projectId), "decodeProjectDetail", {project_id: projectId}, signal);
    const dv = res?.data?.item?.default_view ?? null;
    return dv && dv.group_by && dv.order_by ? {group_by: dv.group_by, order_by: dv.order_by} : null;
  } catch (error) {
    if (interrupted(error)) throw error;
    return null;
  }
}

const viewScope = projectId => (projectId ? {project_id: projectId} : {});
const viewCacheKey = projectId => projectId || "__all__";

function parseHostViews(raw) {
  let list = raw;
  if (typeof raw === "string") { try { list = JSON.parse(raw); } catch { return null; } }
  return Array.isArray(list) ? list.slice(0, maxSavedViews) : null;
}

/** Per-project saved view store: desktop delegates to `saved_view` host intents; browser uses localStorage without search text. */
export class SavedViewsStore {
  #host;
  #remoteViews = new Map();

  constructor(host = null) { this.#host = host; }

  get usesHost() { return Boolean(this.#host?.can("saved_view")); }

  storageKey(projectId) { return `${viewsStoragePrefix}${projectId || "__all__"}`; }

  list(projectId) {
    if (this.usesHost) return this.#remoteViews.get(viewCacheKey(projectId)) ?? [];
    const parsed = readStorage(this.storageKey(projectId));
    if (!Array.isArray(parsed)) return [];
    return parsed.slice(0, maxSavedViews).map(item => ({
      id: String(item.id ?? ""),
      name: stripBidi(String(item.name ?? "")).slice(0, maxViewNameLength),
      filters: sanitizeSavedFilters(item.filters),
      rowFields: item.rowFields ?? null,
    })).filter(item => item.id && item.name);
  }

  async syncHost(projectId) {
    if (!this.usesHost) return this.list(projectId);
    try {
      const reply = await this.#host.ask("saved_view", {...viewScope(projectId), form: "list"});
      const views = parseHostViews(reply?.views);
      if (views) this.#remoteViews.set(viewCacheKey(projectId), views);
    } catch {}
    return this.list(projectId);
  }

  async save(projectId, rawName, filters, rowFields = null) {
    const name = stripBidi(String(rawName ?? "")).trim().slice(0, maxViewNameLength);
    if (!name) return {ok: false, error: "Give this view a name."};
    if (this.usesHost) {
      await this.#host.ask("saved_view", {...viewScope(projectId), form: "save", name});
      await this.syncHost(projectId);
      return {ok: true, notice: null};
    }
    const existing = this.list(projectId);
    if (existing.length >= maxSavedViews) return {ok: false, error: `At most ${maxSavedViews} saved views per project.`};
    const entry = {id: `v-${Date.now()}-${existing.length}`, name, filters: sanitizeSavedFilters(filters), rowFields};
    writeStorage(this.storageKey(projectId), [...existing, entry]);
    return {ok: true, view: entry, notice: filters?.text?.trim() ? "The search text is not saved in this browser." : null};
  }

  async update(projectId, id, filters, rowFields = null) {
    if (this.usesHost) { await this.#host.ask("saved_view", {...viewScope(projectId), form: "update", id}); await this.syncHost(projectId); return {ok: true, notice: null}; }
    const next = this.list(projectId).map(v => (v.id === id ? {...v, filters: sanitizeSavedFilters(filters), rowFields} : v));
    writeStorage(this.storageKey(projectId), next);
    return {ok: true, notice: filters?.text?.trim() ? "The search text is not saved in this browser." : null};
  }

  async remove(projectId, id) {
    if (this.usesHost) { await this.#host.ask("saved_view", {...viewScope(projectId), form: "remove", id}); await this.syncHost(projectId); return true; }
    writeStorage(this.storageKey(projectId), this.list(projectId).filter(v => v.id !== id));
    return true;
  }

  applyHost(projectId, id) { return this.usesHost ? this.#host.ask("saved_view", {...viewScope(projectId), form: "apply", id}) : null; }
  applyDefaultsHost(projectId) { return this.usesHost && projectId ? this.#host.ask("saved_view", {project_id: projectId, form: "defaults"}) : null; }
}

function renderSavedSection(ctx, state, refresh) {
  const {views, activeViewId, notice, onSave, onUpdate, onRemove, onApply} = ctx;
  const nodes = [menuHead("Saved views")];
  if (notice) nodes.push(note(notice, "hint pop-note"));
  for (const view of views) {
    const isOn = view.id === activeViewId;
    nodes.push(menuRow({key: `view:${view.id}`, title: view.name, isOn}, () => onApply(view)));
  }
  if (state.saving) {
    const input = el("input", {
      className: "menu-search",
      attrs: {type: "text", maxlength: String(maxViewNameLength), placeholder: "View name…", "aria-label": "Saved view name", value: state.draftName},
      on: {input: e => { state.draftName = e.currentTarget.value; }},
    });
    nodes.push(el("div", {className: "view-save-row"}, input,
      button("Save", async () => {
        const res = await onSave(state.draftName);
        if (res?.ok) { state.saving = false; state.draftName = ""; }
        refresh();
      }, {className: "primary", data: {key: "view:confirm-save"}}),
      button("Cancel", () => { state.saving = false; refresh(); }, {className: "quiet-button"})));
  } else {
    nodes.push(menuRow({key: "view:save-open", title: "Save this view…"}, () => { state.saving = true; state.confirmRemove = false; refresh(); }));
  }
  if (activeViewId) {
    nodes.push(menuRow({key: "view:update", title: "Update"}, async () => { await onUpdate(activeViewId); refresh(); }));
    if (state.confirmRemove) {
      nodes.push(el("div", {className: "view-confirm-row"},
        note("Remove this saved view?", "hint"),
        button("Remove", async () => { await onRemove(activeViewId); state.confirmRemove = false; refresh(); }, {className: "danger", data: {key: "view:confirm-remove"}}),
        button("Cancel", () => { state.confirmRemove = false; refresh(); }, {className: "quiet-button"})));
    } else {
      nodes.push(menuRow({key: "view:remove", title: "Remove…", isDanger: true}, () => { state.confirmRemove = true; refresh(); }));
    }
  }
  return el("section", {className: "view-section"}, ...nodes);
}

function renderRadioGroup(title, key, options, current, onPick) {
  return el("section", {className: "view-section"},
    menuHead(title),
    ...options.map(([value, label]) => menuRow({key: `view:${key}:${value}`, title: label, isOn: current === value}, () => onPick(value))));
}

function renderFieldsSection(rowFields, onToggleField) {
  return el("section", {className: "view-section"},
    menuHead("Show in rows"),
    ...fieldOptions.map(([field, label]) => el("label", {className: "column"},
      el("input", {attrs: {type: "checkbox", checked: Boolean(rowFields[field])}, data: {key: `view:field:${field}`}, on: {change: () => onToggleField(field)}}),
      el("span", {text: label}))));
}

/** Stateful Popover controller for View ▾ (Saved views, Group, Sort, Show in rows, Shortcuts, Project defaults). */
export class ViewPopoverController {
  #pop = null;
  #state = {saving: false, draftName: "", confirmRemove: false};
  #latest = null;
  notice = null;
  activeViewId = null;

  get isOpen() { return typeof this.#pop?.isOpen === "boolean" && Boolean(document?.body?.matches) ? this.#pop.isOpen : false; }
  open() { this.#pop?.open(); }
  close() { if (this.isOpen) this.#pop?.close(); }
  refresh(views = undefined) {
    if (views !== undefined && this.#latest) this.#latest = {...this.#latest, views};
    if (this.isOpen) this.#pop?.refresh();
  }
  clear() { this.close(); this.#state = {saving: false, draftName: "", confirmRemove: false}; this.notice = null; this.activeViewId = null; }

  bind(btn, args) {
    this.#latest = args;
    if (typeof document?.body?.matches !== "function") return btn;
    this.#pop ??= new Popover({name: "ticket-view-pop", label: "View options", edge: "right", announce: args.announce}, () => this.#build());
    this.#pop.bind(btn);
    if (this.isOpen) this.#pop.refresh();
    return btn;
  }

  #build() {
    const ctx = this.#latest;
    const refresh = () => this.#pop?.refresh();
    const shortcutsBtn = el("button", {
      className: "setting", attrs: {type: "button", role: "switch", "aria-checked": ctx.singleKeyShortcuts ? "true" : "false"},
      data: {key: "view:shortcuts"}, on: {click: () => { ctx.onToggleShortcuts(); refresh(); }},
    }, el("span", {text: "Single-key shortcuts"}), el("span", {className: "switch", attrs: {"aria-hidden": "true"}}));
    return [
      renderSavedSection({...ctx, activeViewId: this.activeViewId, notice: this.notice}, this.#state, refresh),
      el("hr"),
      renderRadioGroup("Group by", "group", groupOptions, ctx.filters.group || "status", v => { ctx.onGroup(v); refresh(); }),
      renderRadioGroup("Sort by", "order", orderOptions, ctx.filters.order || "manual", v => { ctx.onOrder(v); refresh(); }),
      el("hr"),
      renderFieldsSection(ctx.rowFields, f => { ctx.onToggleField(f); refresh(); }),
      el("hr"),
      shortcutsBtn,
      ctx.canUseDefaults ? menuRow({key: "view:defaults", title: "Use project defaults"}, () => { ctx.onUseDefaults(); this.close(); }) : null,
    ].filter(Boolean);
  }
}

/** Restore unified `tickets` place note (`paneWidth`, `openTriages: [{id, project}]`; never search text). */
export function restoreTicketsPlace(pane) {
  const place = pane.host.place;
  if (!place) return;
  if (place.paneWidth) pane.rail.setDetailWidth(place.paneWidth);
  for (const entry of place.openTriages ?? []) {
    const pid = typeof entry === "string" ? pane.app.state.project : entry?.project;
    const id = typeof entry === "string" ? entry : entry?.id;
    if (pid && id) pane.app.state.expanded.add(`triage:${scopedKey(pid, id)}`);
  }
}

/** Persist unified `tickets` place note (`project`, `tab`, `openTriages`, `paneWidth`, `scrollTop`, `open`) via desktop host. */
export function saveTicketsPlace(pane) {
  if (!pane.host.can("place")) return;
  const openTriages = [...pane.app.state.expanded].filter(k => k.startsWith("triage:")).map(k => {
    try { const [project, id] = JSON.parse(k.slice(7)); return project && id ? {project, id} : null; } catch { return null; }
  }).filter(Boolean);
  const {project, tab} = pane.app.state, open = pane.app.detail?.view;
  const place = writeTicketsPlace({
    project: project || "", tab: tab === "epics" ? "epics" : "tickets",
    openTriages, paneWidth: pane.rail.detailWidth, scrollTop: pane.viewport().scrollTop,
    ...(open?.id && open?.project && open?.kind ? {open: {kind: open.kind, project: open.project, id: open.id}} : {}),
  });
  void pane.host.ask("place", {place}).catch(() => {});
}

const rawId = val => scopedParts(val)?.[1] || (val && val !== "all" ? val : "");
const openRecordKinds = new Set(["ticket", "triage", "batch", "epic", "project"]);

function desktopQuery(projectId, filters = {}) {
  const surface = filters.surface === "trash" ? "trash" : filters.archived ? "closed" : "current";
  const query = {surface, status: rawId(filters.status) || "all", grouping: filters.group || "status", order: filters.order || "manual", tag_mode: filters.tag_mode || "any"};
  const tags = selectedTagIds(filters).map(rawId).filter(Boolean).slice(0, 64);
  if (tags.length) query.tag_ids = tags;
  const pairs = [
    ["project", projectId], ["search", filters.text], ["epic", rawId(filters.epic)], ["triage", rawId(filters.triage)],
    ["planned_assignee", filters.planned_assignee], ["actual_assignee", filters.actual_assignee || filters.assignee],
  ];
  for (const [k, v] of pairs) if (v) query[k] = v;
  return query;
}

/** Report current filters and open record to the desktop host (`view.{project_id, query, open}` canonical array). */
export function reportDesktopView(pane, filters = pane.app.state.filters) {
  if (!pane.host?.can("view")) return;
  const projectId = pane.app.state.surface === "project" ? pane.app.state.project : null;
  const v = pane.app.detail?.view;
  const open = v?.project && v?.id && openRecordKinds.has(v.kind) ? [{kind: v.kind, project: v.project, id: v.id}] : null;
  void pane.host.ask("view", {...viewScope(projectId), query: desktopQuery(projectId, filters), ...(open ? {open} : {})}).catch(() => {});
}

/** Build the View ▾ popover callback bundle for `MainPane`. */
export function buildViewPopoverArgs(pane, projectId, announce) {
  const {state} = pane.app, rowFields = pane.currentRowFields();
  return {
    announce, filters: state.filters, rowFields, singleKeyShortcuts: pane.singleKeyShortcuts,
    views: pane.viewsStore.list(projectId), canUseDefaults: Boolean(projectId),
    onApply: async view => {
      pane.viewPop.activeViewId = view.id;
      if (pane.viewsStore.usesHost) { await pane.viewsStore.applyHost(projectId, view.id); pane.viewPop.close(); return; }
      if (view.rowFields) { pane.rowFieldsOverride = view.rowFields; saveListPrefs({rowFields: view.rowFields, singleKeyShortcuts: pane.singleKeyShortcuts}); }
      pane.applyTicketFilter({...defaultFilters(), ...view.filters}); pane.viewPop.close();
    },
    onSave: async name => { const res = await pane.viewsStore.save(projectId, name, state.filters, rowFields); pane.viewPop.notice = res.notice || res.error || null; if (res.view) pane.viewPop.activeViewId = res.view.id; return res; },
    onUpdate: async id => { pane.viewPop.notice = (await pane.viewsStore.update(projectId, id, state.filters, rowFields)).notice || null; },
    onRemove: async id => { await pane.viewsStore.remove(projectId, id); pane.viewPop.activeViewId = null; },
    onGroup: group => pane.applyTicketFilter({...state.filters, group}),
    onOrder: order => pane.applyTicketFilter({...state.filters, order}),
    onToggleField: field => { pane.rowFieldsOverride = {...rowFields, [field]: !rowFields[field]}; saveListPrefs({rowFields: pane.rowFieldsOverride, singleKeyShortcuts: pane.singleKeyShortcuts}); pane.render("passive"); },
    onToggleShortcuts: () => { pane.singleKeyShortcuts = !pane.singleKeyShortcuts; saveListPrefs({rowFields: pane.rowFieldsOverride, singleKeyShortcuts: pane.singleKeyShortcuts}); },
    onUseDefaults: async () => {
      if (pane.viewsStore.usesHost) return pane.viewsStore.applyDefaultsHost(projectId);
      const dv = await loadProjectDefaultView(pane.app.reader, projectId, new AbortController().signal);
      if (dv) pane.applyTicketFilter({...state.filters, group: dv.group_by, order: dv.order_by});
    },
  };
}
