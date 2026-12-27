import {button, el, note} from "./dom.js";
import {glyph, ticketStates} from "./glyphs.js";
import {activeSourceLabel, matchesSourceFilters, sourceFilterControls} from "./integrations-filter.js";
import {PastTriagesController} from "./past-triages.js";
import {RailController, renderArchivedBanner} from "./rail.js";
import {clampText, defaultFilters, scopedKey, scopedParts} from "./routes.js";
import {HeldListController, RowHeightStore} from "./row-heights.js";
import {FilterPopoverController, WorkerCatalog, activeFilterCount, renderActiveChips, selectedTagIds} from "./ticket-filter.js";
import {aliases, categoryLabels, categoryOrder} from "./ticket-groups.js";
import {TicketHost} from "./ticket-intents.js";
import {TicketSelection, paneApplyFilter, paneFlushHeld, paneOpenNewTicket, paneToggleSelectMode, renderSelectionBar} from "./ticket-select.js";
import {SavedViewsStore, ViewPopoverController, buildViewPopoverArgs, loadListPrefs, restoreTicketsPlace, saveTicketsPlace} from "./ticket-views.js";

export const categoryAliases = {cancelled: "canceled", completed: "done", in_progress: "active", working: "active", in_review: "review"};
const closedCategories = new Set(["done", "canceled"]);
const closedPills = ["done", "canceled", "archived"];

function select(name, label, options, current, onChange) {
  const values = new Set(options.map(([value]) => value));
  if (current && !values.has(current)) options = [...options, [current, "Selected item"]];
  const control = el("select", {
    attrs: {name, id: `filter-${name}`}, data: {key: `filter:${name}`},
    on: {change: event => onChange(name, event.currentTarget.value)},
  }, ...options.map(([value, text]) => el("option", {text, attrs: {value, selected: value === (current ?? "")}})));
  return el("label", {className: "field"}, el("span", {text: label}), control);
}

function textField(name, label, value, type = "search") {
  return el("label", {className: "field grow"}, el("span", {text: label}), el("input", {
    attrs: {name, type, value: value ?? "", autocomplete: "off", spellcheck: "false"}, data: {key: `filter:${name}`},
  }));
}

function searchForm(fields, onSubmit, label) {
  const form = el("form", {className: "toolbar", attrs: {role: "search", "aria-label": label}},
    ...fields, el("button", {text: "Apply", attrs: {type: "submit"}, data: {key: "filter:apply"}}));
  form.addEventListener("submit", event => {
    event.preventDefault();
    const values = {};
    for (const input of form.querySelectorAll("input[type=search], input[type=text]")) values[input.name] = clampText(input.value);
    onSubmit(values);
  });
  return form;
}

const statusOptions = [["all", "All statuses"], ...Object.entries(categoryLabels).filter(([key]) => key !== "unknown")];
const scopedOptions = (items, projectName) => items.map(item => [scopedKey(item.project_id, item.id), projectName ? `${item.name} · ${projectName(item.project_id)}` : item.name]);

/** Live debounced search box (300 ms) with clear ✕ button (rows 27, 45). */
export function renderSearchBox(filters, {onSearch, onClear, debounceState}) {
  const input = el("input", {
    className: "ticket-search-input",
    attrs: {type: "search", name: "text", placeholder: "Search tickets…", "aria-label": "Search tickets", value: filters.text ?? "", autocomplete: "off", spellcheck: "false"},
    data: {key: "filter:text"},
    on: {
      input: event => {
        const val = clampText(event.currentTarget.value);
        clearTimeout(debounceState.timer);
        debounceState.timer = setTimeout(() => onSearch(val), 300);
      },
      keydown: event => {
        if (event.key !== "Escape" || !event.currentTarget.value) return;
        event.stopPropagation();
        clearTimeout(debounceState.timer);
        event.currentTarget.value = "";
        onClear();
      },
    },
  });
  const clearBtn = filters.text ? button("✕", () => {
    clearTimeout(debounceState.timer);
    input.value = "";
    onClear();
    input.focus();
  }, {className: "icon search-clear", attrs: {"aria-label": "Clear search"}, data: {key: "filter:clear-search"}}) : null;
  const form = el("form", {className: "ticket-search", attrs: {role: "search", "aria-label": "Search tickets"}}, input, clearBtn);
  form.addEventListener("submit", event => { event.preventDefault(); clearTimeout(debounceState.timer); onSearch(clampText(input.value)); });
  return form;
}

/** Open | Closed | Trash segmented surface switch (rows 53, 54). */
export function renderSurfaceSegments(filters, onFilter, debounceState = null) {
  const mode = filters.surface === "trash" ? "trash" : filters.archived ? "closed" : "open";
  const pick = next => {
    if (debounceState) clearTimeout(debounceState.timer);
    const base = {...filters, status: "all"};
    if (next === "trash") onFilter({...base, surface: "trash", archived: false});
    else if (next === "closed") onFilter({...base, surface: "archived", archived: true});
    else onFilter({...base, surface: "tickets", archived: false});
  };
  return el("div", {className: "segments surface-switch", attrs: {role: "group", "aria-label": "Ticket scope"}},
    ...[["open", "Open"], ["closed", "Closed"], ["trash", "Trash"]].map(([id, label]) => button(label, () => pick(id), {
      attrs: {"aria-pressed": mode === id ? "true" : "false"}, data: {key: `surface:${id}`},
    })));
}

function categoryCounts(counts) {
  const byCat = new Map();
  for (const item of counts?.categories ?? []) {
    const cat = aliases[item.category] ?? item.category;
    byCat.set(cat, (byCat.get(cat) ?? 0) + Number(item.count ?? 0));
  }
  return byCat;
}

function statePill(cat, count, active, filters, onFilter) {
  const spec = ticketStates[cat], isOn = active === cat;
  const label = cat === "archived" ? "Archived" : (categoryLabels[cat] ?? cat);
  return el("button", {
    className: "pill", attrs: {type: "button", "aria-pressed": isOn ? "true" : "false"},
    data: {key: `pill:${cat}`, tone: cat}, on: {click: () => onFilter({...filters, status: isOn ? "all" : cat})},
  }, spec ? el("span", {className: spec.tone}, glyph(spec.sign)) : null, el("span", {text: label}), count > 0 ? el("b", {text: String(count)}) : null);
}

/** One-press state pills with icons and counts (Open states, Closed Done/Canceled/Archived, none for Trash). */
export function renderStatePills(counts, filters, onFilter) {
  if (filters.surface === "trash") return null;
  const active = filters.status || "all", byCat = categoryCounts(counts);
  const total = counts?.scoped ?? counts?.matched ?? null;
  const allPill = el("button", {
    className: "pill", attrs: {type: "button", "aria-pressed": active === "all" ? "true" : "false"},
    data: {key: "pill:all"}, on: {click: () => onFilter({...filters, status: "all"})},
  }, el("span", {text: "All"}), total !== null ? el("b", {text: String(total)}) : null);
  const cats = filters.archived ? closedPills : [...byCat.keys()].filter(c => byCat.get(c) > 0).sort((a, b) => categoryOrder(a) - categoryOrder(b));
  return el("div", {className: "state-pills", attrs: {role: "group", "aria-label": "Status filter"}},
    allPill, ...cats.map(cat => statePill(cat, byCat.get(cat) ?? 0, active, filters, onFilter)));
}

function sharedTicketToolbar(filters, facets, onFilter, projectName, options) {
  const count = activeFilterCount(filters);
  const filterBtn = button(count ? `Filter · ${count}` : "Filter", () => options.onPrimeWorkers?.(), {
    className: "quiet-button", data: {key: "toolbar:filter", active: count ? "true" : "false"},
  });
  options.filterPop?.bind(filterBtn, {
    filters, facets, projectName, workers: options.workers, announce: options.announce,
    onFilter, onLoadMoreWorkers: options.onLoadMoreWorkers,
  });
  const viewBtn = button("View ▾", () => options.onPrimeViews?.(), {className: "quiet-button", data: {key: "toolbar:view"}});
  options.viewPop?.bind(viewBtn, options.viewArgs);
  const selectBtn = options.canSelect ? button("Select", () => options.onToggleSelect?.(), {
    className: "quiet-button", attrs: {"aria-pressed": options.selection?.active ? "true" : "false"}, data: {key: "toolbar:select"},
  }) : null;
  const newBtn = options.host?.can("new_ticket") && options.projectId ? button("New ticket…", () => options.onNewTicket?.(), {
    className: "primary", data: {key: "toolbar:new-ticket"},
  }) : null;
  const debounceState = options.debounceState ?? {timer: null};
  const liveFilters = () => options.getFilters?.() ?? filters;
  const topRow = el("div", {className: "ticket-bar-top"},
    renderSearchBox(filters, {onSearch: text => onFilter({...liveFilters(), text}), onClear: () => onFilter({...liveFilters(), text: ""}), debounceState}),
    el("div", {className: "ticket-bar-actions"}, filterBtn, viewBtn, selectBtn, newBtn));
  const secondRow = options.selection?.active
    ? renderSelectionBar(options.selection, options.ordered ?? [], {projectId: options.projectId, host: options.host, onChange: options.onSelectionChange})
    : el("div", {className: "ticket-bar-second"}, renderStatePills(options.counts, filters, onFilter), renderSurfaceSegments(filters, onFilter, debounceState));
  const clearAll = options.onClearAll ?? (() => onFilter({...defaultFilters(), epic_id: "", triage_id: "", group: filters.group, order: filters.order}));
  const chips = renderActiveChips(filters, facets, {workers: options.workers, onFilter, onClearAll: clearAll});
  return el("div", {className: "ticket-toolbar"},
    renderArchivedBanner(options.project, options.host),
    topRow, secondRow, chips,
    options.budgetError ? note(options.budgetError, "warning budget-warning") : null);
}

/** Initialize all T2 shared ticket controllers on `MainPane`. */
export function initTicketControllers(pane) {
  const prefs = loadListPrefs();
  Object.assign(pane, {
    host: new TicketHost(), heights: new RowHeightStore(), held: new HeldListController(),
    filterPop: new FilterPopoverController(), viewPop: new ViewPopoverController(), selection: new TicketSelection(),
    pastTriages: new PastTriagesController(), workers: new WorkerCatalog(),
    rowFieldsOverride: prefs.rowFields, singleKeyShortcuts: prefs.singleKeyShortcuts, budgetError: null, orderedTickets: [],
    activeRowKey: null, lastFocusedTicketKey: null, pendingPlaceRestore: null, placeRestored: false, _mediaPage: null,
    _focusedRow: null, _preservingFocus: false, _restoringPlace: false, _restoringAnchor: false, _lastAnchor: null, _lastScrollBox: null,
  });
  pane.viewsStore = new SavedViewsStore(pane.host);
  pane.rail = new RailController({onDetailResize: () => saveTicketsPlace(pane)});
  pane.held.onFlush(nextPage => paneFlushHeld(pane, nextPage));
  restoreTicketsPlace(pane);
}

/** Build the toolbar options and rendered node for `MainPane`'s shared Tickets surface. */
export function buildSharedToolbar(pane, data, ordered, announce) {
  const {state} = pane.app, projectId = state.surface === "project" ? state.project : null;
  const project = projectId ? state.projects.find(p => p.id === projectId) ?? null : null;
  const workers = projectId ? pane.workers.stateFor(projectId) : null;
  return ticketToolbar(state.filters, data.tickets_page.facets, f => paneApplyFilter(pane, f),
    state.surface === "all" ? id => pane.app.projectName(id) : null, {
      shared: true, projectId, project, host: pane.host, announce, counts: data.tickets_page.counts,
      filterPop: pane.filterPop, viewPop: pane.viewPop, viewArgs: buildViewPopoverArgs(pane, projectId, announce),
      selection: pane.selection, canSelect: pane.host.can("bulk_form"), ordered, workers,
      budgetError: pane.budgetError, debounceState: pane.filterPop.debounce, getFilters: () => pane.app.state.filters,
      onPrimeWorkers: () => { if (projectId) void pane.workers.load(pane.app, projectId, null, () => pane.filterPop.refresh(pane.workers.stateFor(projectId))); },
      onPrimeViews: () => { if (pane.viewsStore.usesHost) void pane.viewsStore.syncHost(projectId).then(() => pane.viewPop.refresh()); },
      onLoadMoreWorkers: () => { const cur = projectId ? pane.workers.stateFor(projectId) : null; if (cur?.next) void pane.workers.load(pane.app, projectId, cur.next, () => pane.filterPop.refresh(pane.workers.stateFor(projectId))); },
      onToggleSelect: () => paneToggleSelectMode(pane),
      onSelectionChange: () => { pane.held.setReason("select", pane.selection.active); pane.render("toolbar"); },
      onNewTicket: () => paneOpenNewTicket(pane),
      onClearAll: () => paneApplyFilter(pane, {...defaultFilters(), epic_id: "", triage_id: "", group: state.filters.group, order: state.filters.order}),
    });
}

function legacyTicketToolbar(filters, facets, onFilter, projectName) {
  const change = (name, value) => onFilter({...filters, [name]: value});
  const archived = el("label", {className: "field check"}, el("input", {
    attrs: {type: "checkbox", name: "archived", checked: Boolean(filters.archived)}, data: {key: "filter:archived"},
    on: {change: event => change("archived", event.currentTarget.checked)},
  }), el("span", {text: "Show archived"}));
  const facetsRow = el("div", {className: "toolbar facets"},
    select("status", "Status", [...statusOptions, ...scopedOptions(facets?.statuses ?? [], projectName)], filters.status || "all", change),
    select("tag", "Tag", [["", "Any tag"], ...scopedOptions(facets?.tags ?? [], projectName)], filters.tag, change),
    select("epic", "Epic", [["", "Any Epic"], ...scopedOptions(facets?.epics ?? [], projectName)], filters.epic, change),
    select("triage", "Triage", [["", "Any Triage"], ...scopedOptions(facets?.triages ?? [], projectName)], filters.triage, change),
    ...sourceFilterControls(filters, facets, onFilter),
    select("group", "Group", [["status", "Status"], ["epic", "Epic"], ["none", "None"]], filters.group || "status", change),
    select("order", "Order", [["manual", "Manual"], ["priority", "Priority"], ["updated_desc", "Recently updated"]], filters.order || "manual", change),
    archived);
  const search = searchForm([textField("text", "Search", filters.text), textField("assignee", "Assignee", filters.assignee, "text")],
    values => onFilter({...filters, ...values}), "Search tickets");
  const summary = activeSourceLabel(filters, facets);
  return el("div", {className: "filters"}, search, facetsRow, summary ? el("p", {className: "ext-active-filter small quiet", text: summary}) : null);
}

/** Facet and search controls for a Tickets view. Shared T2 mode activates when `options?.shared` is set. */
export function ticketToolbar(filters, facets, onFilter, projectName = null, options = null) {
  return options?.shared
    ? sharedTicketToolbar(filters, facets, onFilter, projectName, options)
    : legacyTicketToolbar(filters, facets, onFilter, projectName);
}

/** Status, project and search controls for Needs You. */
export function inboxToolbar(filters, projects, counts, onFilter) {
  const change = (name, value) => onFilter({...filters, [name]: value});
  const statuses = [["open", `Open · ${counts?.open_count ?? "–"}`], ["snoozed", `Snoozed · ${counts?.snoozed_count ?? "–"}`],
    ["answered", `Answered · ${counts?.answered_count ?? "–"}`], ["all", "All"]];
  return el("div", {className: "filters"},
    searchForm([textField("text", "Search requests", filters.text)], values => onFilter({...filters, ...values}), "Search requests"),
    el("div", {className: "toolbar facets"},
      select("status", "Status", statuses, filters.status || "open", change),
      select("project", "Project", [["", "All projects"], ...projects.map(project => [project.id, project.name])], filters.project, change)));
}

const scopedId = value => scopedParts(value)?.[1] || value || "";
const matchesGroupFilter = (filterValue, actual) => { const want = scopedId(filterValue); return !want || want === "all" ? true : want === "none" ? !actual : actual === want; };

function matchesAssignee(actual, filterVal) {
  if (!filterVal || filterVal === "all") return true;
  if (filterVal === "unassigned") return !actual;
  return filterVal === "agent" ? Boolean(actual) : actual === filterVal;
}

function matchesTags(ticket, filters) {
  const wanted = selectedTagIds(filters).map(scopedId).filter(id => id && id !== "all");
  if (!wanted.length) return true;
  const have = new Set((ticket.tags ?? []).map(item => item.id));
  const mode = filters?.tag_mode || "any";
  if (mode === "all") return wanted.every(id => have.has(id));
  return mode === "none" ? wanted.every(id => !have.has(id)) : wanted.some(id => have.has(id));
}

const specialStatusChecks = {
  archived: t => Boolean(t.archived), draft: (t, _r, closed) => t.readiness === "draft" && !closed,
  ready: (t, raw) => t.readiness === "ready" && raw === "queued", queued: (t, raw) => raw === "queued" || (raw === "draft" && t.readiness === "draft"),
};

function matchesStatusFilter(ticket, status, closed) {
  if (status === "all") return true;
  const raw = categoryAliases[ticket.status_category] ?? ticket.status_category;
  if (status !== "active" && ticket.status_id === status) return true;
  return specialStatusChecks[status] ? specialStatusChecks[status](ticket, raw, closed) : raw === status;
}

function matchesNonStatusFacets(ticket, filters) {
  return matchesTags(ticket, filters)
    && matchesGroupFilter(filters?.epic || filters?.epic_id, ticket.epic_id)
    && matchesGroupFilter(filters?.triage || filters?.triage_id, ticket.triage_id)
    && matchesAssignee(ticket.actual_assignee, filters?.actual_assignee || filters?.assignee)
    && matchesAssignee(ticket.planned_assignee, filters?.planned_assignee)
    && matchesSourceFilters(ticket, filters);
}

/** True when `ticket` satisfies the active non-text ticket view filters (including Trash, multi-tag modes and assignees). */
export function ticketMatchesFilters(ticket, filters) {
  const wantTrash = filters?.surface === "trash" || Boolean(filters?.trash);
  if (Boolean(ticket.trashed) !== wantTrash) return false;
  if (wantTrash) return matchesNonStatusFacets(ticket, filters);
  const raw = categoryAliases[ticket.status_category] ?? ticket.status_category;
  const closed = Boolean(ticket.archived) || closedCategories.has(raw);
  return closed === Boolean(filters?.archived)
    && matchesStatusFilter(ticket, scopedId(filters?.status) || "all", closed)
    && matchesNonStatusFacets(ticket, filters);
}
