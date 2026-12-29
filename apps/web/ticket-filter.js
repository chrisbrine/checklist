/* Filter popover (status, tags any/all/none, paged workers, Epic, Triage, CL-757 source),
 * address-budget validation and removable active filter chips (CL-864 T2: rows 55-58). */
import {button, el, note} from "./dom.js";
import {activeSourceLabel, hasSourcesFacet, sourceFilterControls} from "./integrations-filter.js";
import {Lane, interrupted} from "./loader.js";
import {Popover, menuHead, menuRow} from "./popover.js";
import {projectSelector, query, scopedKey, scopedParts} from "./routes.js";
import {categoryLabels} from "./ticket-groups.js";
import {stripBidi} from "./ticket-row.js";
import {TooManyFilters, ticketReads} from "./ticket-routes.js";

const openStates = ["active", "review", "ready", "blocked", "queued", "parked", "draft"];
const closedStates = ["done", "canceled", "archived"];
const tagModes = [["any", "Any"], ["all", "All"], ["none", "None"]];

/** Validate that `nextFilters` fits inside the 16,384-byte address limit before applying. */
export function checkFilterBudget(projectId, nextFilters) {
  try {
    if (projectId) ticketReads.tickets(projectId, nextFilters, null);
    else ticketReads.allTickets(nextFilters, null);
    return {ok: true, message: null};
  } catch (error) {
    return {ok: false, message: error instanceof TooManyFilters ? error.message : "Too many filters for this list. Remove one first."};
  }
}

/** Normalized active tag IDs from either `tag_ids` array or legacy single `tag`. */
export function selectedTagIds(filters) {
  if (Array.isArray(filters?.tag_ids) && filters.tag_ids.length) return [...filters.tag_ids];
  return filters?.tag ? [filters.tag] : [];
}

function mergeWorkers(existing, incoming) {
  const seen = new Set(existing.map(w => w.id));
  return [...existing, ...incoming.filter(w => !seen.has(w.id))];
}

export const maxWorkerProjects = 16;

/** Paged worker catalog for the Planned assignee and Current handler pickers (50 at a time from `/v1/agents`). */
export class WorkerCatalog {
  #lane = new Lane();
  #byProject = new Map();

  get size() { return this.#byProject.size; }
  clear() { this.#lane.abort(); this.#byProject.clear(); }

  #remember(projectId, entry) {
    this.#byProject.delete(projectId);
    this.#byProject.set(projectId, entry);
    while (this.#byProject.size > maxWorkerProjects) this.#byProject.delete(this.#byProject.keys().next().value);
  }

  stateFor(projectId) {
    const hit = this.#byProject.get(projectId);
    if (!hit) return {rows: [], next: null, loading: false, loaded: false};
    this.#byProject.delete(projectId);
    this.#byProject.set(projectId, hit);
    return hit;
  }

  async load(app, projectId, cursor = null, onUpdate = null) {
    if (!projectId) return;
    const prev = this.stateFor(projectId);
    if (prev.loading || (!cursor && prev.loaded)) return;
    this.#remember(projectId, {...prev, loading: true});
    onUpdate?.();
    await this.#fetchPage(app, projectId, cursor, prev);
    onUpdate?.();
  }

  async #fetchPage(app, projectId, cursor, prev) {
    try {
      const path = `/v1/agents${query({project_id: projectSelector(projectId), limit: "50", cursor})}`;
      const res = await app.run(this.#lane, signal => app.reader.json(path, "decodeAgents", {project_id: projectId}, signal));
      const rows = cursor ? mergeWorkers(prev.rows, res.data?.rows ?? []) : (res.data?.rows ?? []);
      const next = res.data?.has_more ? res.data.next_cursor : null;
      this.#remember(projectId, {rows, next, loading: false, loaded: true});
    } catch (error) {
      if (!interrupted(error)) this.#remember(projectId, {...prev, loading: false, loaded: true});
    }
  }
}

function searchFilterList(items, search, getLabel) {
  const needle = search.trim().toLowerCase();
  return needle ? items.filter(item => getLabel(item).toLowerCase().includes(needle)) : items;
}

function listSearchBox(value, label, key, onInput) {
  return el("input", {
    className: "menu-search",
    attrs: {type: "search", placeholder: label, "aria-label": label, value},
    data: {key: `f:search:${key}`},
    on: {input: event => onInput(event.currentTarget.value)},
  });
}

function buildChoiceSection({title, items, current, searchMap, key, onPick, getLabel, getValue}) {
  const search = searchMap.get(key) ?? "";
  const shown = searchFilterList(items, search, getLabel);
  return el("section", {className: "filter-section", data: {filterSection: key}},
    menuHead(title),
    items.length >= 10 ? listSearchBox(search, `Filter ${title.toLowerCase()}…`, key, val => { searchMap.set(key, val); onPick(null, true); }) : null,
    ...shown.map(item => {
      const value = getValue(item);
      return menuRow({key: `f:${key}:${value || "any"}`, title: getLabel(item), isOn: current === value}, () => onPick(value, false));
    }));
}

function buildTagsSection({filters, tags, projectName, searchMap, onChange, onRefresh}) {
  const chosen = new Set(selectedTagIds(filters));
  const mode = filters.tag_mode || "any";
  const search = searchMap.get("tags") ?? "";
  const labelOf = item => (projectName ? `${stripBidi(item.name)} · ${stripBidi(projectName(item.project_id))}` : stripBidi(item.name));
  const shown = searchFilterList(tags, search, labelOf);
  const toggleTag = val => {
    const next = new Set(chosen);
    if (next.has(val)) next.delete(val); else next.add(val);
    const list = [...next];
    onChange({...filters, tag: list[0] ?? "", tag_ids: list, tag_mode: list.length ? mode : "any"});
  };
  return el("section", {className: "filter-section", data: {filterSection: "tags"}},
    menuHead("Tags"),
    el("div", {className: "segments tag-modes", attrs: {role: "group", "aria-label": "Tag match mode"}},
      ...tagModes.map(([id, text]) => button(text, () => onChange({...filters, tag_mode: id}), {
        attrs: {"aria-pressed": mode === id ? "true" : "false"}, data: {key: `tag-mode:${id}`},
      }))),
    tags.length >= 10 ? listSearchBox(search, "Filter tags…", "tags", val => { searchMap.set("tags", val); onRefresh(); }) : null,
    shown.length ? el("div", {className: "filter-tag-list"}, ...shown.map(item => {
      const val = scopedKey(item.project_id, item.id);
      return el("label", {className: "column"},
        el("input", {attrs: {type: "checkbox", checked: chosen.has(val)}, data: {key: `f:tag:${val}`}, on: {change: () => toggleTag(val)}}),
        el("span", {text: labelOf(item)}));
    })) : note("No tags in this view.", "hint"));
}

function buildWorkerSection({title, field, current, workers, searchMap, onPick, onLoadMore}) {
  const base = [{id: "", label: "Anyone"}, {id: "unassigned", label: "Unassigned"}, {id: "human", label: "You"}, {id: "agent", label: "Any worker"}];
  const entries = [...base, ...(workers?.rows ?? []).map(w => ({id: w.id, label: stripBidi(w.label)}))];
  const sec = buildChoiceSection({
    title, items: entries, current: current || "", searchMap, key: field,
    getLabel: item => item.label, getValue: item => item.id, onPick,
  });
  if (workers?.next) {
    sec.append(button(workers.loading ? "Loading…" : "Load more workers", () => onLoadMore?.(), {
      className: "link", attrs: {disabled: workers.loading}, data: {key: `f:${field}:more`},
    }));
  }
  return sec;
}

/** Build the content of the Filter popover; stays open across multiple choices. */
export function buildFilterPopover({filters, facets, projectName, workers, searchMap, onFilter, onRefresh, onLoadMoreWorkers}) {
  const apply = next => { onFilter(next); onRefresh(); };
  const scopedLabel = item => (projectName ? `${stripBidi(item.name)} · ${stripBidi(projectName(item.project_id))}` : stripBidi(item.name));
  const statusItems = [
    {value: "all", label: "All statuses"},
    ...openStates.map(id => ({value: id, label: categoryLabels[id]})),
    ...closedStates.map(id => ({value: id, label: id === "archived" ? "Archived" : categoryLabels[id]})),
    ...(facets?.statuses ?? []).map(s => ({value: scopedKey(s.project_id, s.id), label: scopedLabel(s)})),
  ];
  const epicItems = [{value: "", label: "Any Epic"}, {value: "none", label: "No Epic"},
    ...(facets?.epics ?? []).map(e => ({value: scopedKey(e.project_id, e.id), label: scopedLabel(e)}))];
  const triageItems = [{value: "", label: "Any Triage"}, {value: "none", label: "No Triage"},
    ...(facets?.triages ?? []).map(t => ({value: scopedKey(t.project_id, t.id), label: scopedLabel(t)}))];
  const sourceNodes = hasSourcesFacet(facets, filters)
    ? [el("section", {className: "filter-section"}, menuHead("Source"), ...sourceFilterControls(filters, facets, apply))] : [];
  return [
    projectName ? note("Choosing an item from one project opens that project.", "hint pop-note") : null,
    buildChoiceSection({title: "Status", items: statusItems, current: filters.status || "all", searchMap, key: "status",
      getLabel: i => i.label, getValue: i => i.value, onPick: (v, onlySearch) => (onlySearch ? onRefresh() : apply({...filters, status: v}))}),
    buildTagsSection({filters, tags: facets?.tags ?? [], projectName, searchMap, onChange: apply, onRefresh}),
    buildWorkerSection({title: "Planned assignee", field: "planned_assignee", current: filters.planned_assignee, workers, searchMap,
      onPick: (v, onlySearch) => (onlySearch ? onRefresh() : apply({...filters, planned_assignee: v})), onLoadMore: onLoadMoreWorkers}),
    buildWorkerSection({title: "Current handler", field: "actual_assignee", current: filters.actual_assignee || filters.assignee, workers, searchMap,
      onPick: (v, onlySearch) => (onlySearch ? onRefresh() : apply({...filters, actual_assignee: v, assignee: ""})), onLoadMore: onLoadMoreWorkers}),
    buildChoiceSection({title: "Epic", items: epicItems, current: filters.epic || "", searchMap, key: "epic",
      getLabel: i => i.label, getValue: i => i.value, onPick: (v, onlySearch) => (onlySearch ? onRefresh() : apply({...filters, epic: v, epic_id: v === "none" ? "none" : ""}))}),
    buildChoiceSection({title: "Triage", items: triageItems, current: filters.triage || "", searchMap, key: "triage",
      getLabel: i => i.label, getValue: i => i.value, onPick: (v, onlySearch) => (onlySearch ? onRefresh() : apply({...filters, triage: v, triage_id: v === "none" ? "none" : ""}))}),
    ...sourceNodes,
  ].filter(Boolean);
}

function facetName(list, value, fallback) {
  if (value === "none") return fallback;
  const parts = scopedParts(value);
  const found = parts ? list?.find(item => item.project_id === parts[0] && item.id === parts[1]) : list?.find(item => item.id === value);
  return found ? stripBidi(found.name) : fallback;
}

function workerLabel(value, workers) {
  const fixed = {unassigned: "Unassigned", human: "You", agent: "Any worker"};
  if (fixed[value]) return fixed[value];
  const found = workers?.rows?.find(w => w.id === value);
  return found ? stripBidi(found.label) : stripBidi(value);
}

function tagChipSpec(filters, facets) {
  const tags = selectedTagIds(filters);
  if (!tags.length) return null;
  const names = tags.map(id => facetName(facets?.tags, id, "Tag"));
  const joiner = {all: " and ", none: ", "}[filters.tag_mode] ?? " or ";
  const prefix = filters.tag_mode === "none" ? "Without tag: " : "Tag: ";
  return ["tags", `${prefix}${names.join(joiner)}`, {tag: "", tag_ids: [], tag_mode: "any"}];
}

function activeChipSpecs(filters, facets, workers) {
  const specs = [];
  if (filters.status && filters.status !== "all") {
    const label = categoryLabels[filters.status] ?? facetName(facets?.statuses, filters.status, filters.status === "archived" ? "Archived" : "Custom status");
    specs.push(["status", `Status: ${label}`, {status: "all"}]);
  }
  const tagSpec = tagChipSpec(filters, facets);
  if (tagSpec) specs.push(tagSpec);
  if (filters.planned_assignee) specs.push(["planned", `Planned: ${workerLabel(filters.planned_assignee, workers)}`, {planned_assignee: ""}]);
  const handler = filters.actual_assignee || filters.assignee;
  if (handler) specs.push(["handler", `Handler: ${workerLabel(handler, workers)}`, {actual_assignee: "", assignee: ""}]);
  if (filters.epic) specs.push(["epic", `Epic: ${facetName(facets?.epics, filters.epic, "No Epic")}`, {epic: "", epic_id: ""}]);
  if (filters.triage) specs.push(["triage", `Triage: ${facetName(facets?.triages, filters.triage, "No Triage")}`, {triage: "", triage_id: ""}]);
  const sourceText = activeSourceLabel(filters, facets);
  if (sourceText) specs.push(["source", sourceText, {source_provider: "", external_state: ""}]);
  return specs;
}

/** Removable active filter chips below search + "Clear all" (1 press each). */
export function renderActiveChips(filters, facets, {workers, onFilter, onClearAll}) {
  const specs = activeChipSpecs(filters, facets, workers);
  if (!specs.length) return null;
  const chips = specs.map(([key, label, patch]) => el("button", {
    className: "filter-chip", attrs: {type: "button", "aria-label": `Remove ${label}`}, data: {key: `chip:rm:${key}`},
    on: {click: () => onFilter({...filters, ...patch})},
  }, el("span", {text: label}), el("span", {className: "chip-x", text: "✕", attrs: {"aria-hidden": "true"}})));
  return el("div", {className: "filter-chips", attrs: {role: "group", "aria-label": "Active filters"}},
    ...chips, button("Clear all", () => onClearAll(), {className: "link clear-all", data: {key: "filter:clear-all"}}));
}

/** Count of active non-search filter facets for the Filter button label. */
export function activeFilterCount(filters) {
  return [
    filters.status && filters.status !== "all", selectedTagIds(filters).length > 0,
    Boolean(filters.planned_assignee), Boolean(filters.actual_assignee || filters.assignee),
    Boolean(filters.epic), Boolean(filters.triage), Boolean(filters.source_provider),
  ].filter(Boolean).length;
}

/** Stateful Popover wrapper for the Filter menu so it stays open across live refreshes and multi-choices. */
export class FilterPopoverController {
  #pop = null;
  #searchMap = new Map();
  #latest = null;
  debounce = {timer: null};

  get isOpen() { return typeof document?.body?.matches === "function" ? Boolean(this.#pop?.isOpen) : false; }
  open() { this.#pop?.open(); }
  close() { if (this.isOpen) this.#pop?.close(); }
  refresh(workers = undefined) {
    if (workers !== undefined && this.#latest) this.#latest = {...this.#latest, workers};
    if (!this.isOpen) return;
    const active = document.activeElement;
    const key = active?.dataset?.key?.startsWith("f:search:") ? active.dataset.key : null;
    const caret = key ? [active.selectionStart, active.selectionEnd] : null;
    this.#pop?.refresh();
    if (key) {
      const next = document.querySelector(`.pop.ticket-filter-pop [data-key="${CSS.escape(key)}"]`);
      next?.focus?.({preventScroll: true});
      if (caret && typeof next?.setSelectionRange === "function") next.setSelectionRange(caret[0], caret[1]);
    }
  }
  clear() { clearTimeout(this.debounce.timer); this.#pop?.clear(); this.#latest = null; this.#searchMap.clear(); }

  /** Current rendered popover options for a section (`status`, `epic`, `triage`, `tags`), usable in tests and accessibility checks. */
  choiceLabels(section) {
    if (!this.#latest) return [];
    const nodes = buildFilterPopover({...this.#latest, searchMap: this.#searchMap, onRefresh: () => {}});
    const hit = nodes.find(node => node.dataset?.filterSection === section);
    return hit ? [...hit.querySelectorAll("button")].map(b => b.textContent) : [];
  }

  bind(btn, args) {
    this.#latest = args;
    if (typeof document?.body?.matches !== "function") return btn;
    this.#pop ??= new Popover({name: "ticket-filter-pop", label: "Filter tickets", edge: "left", announce: args.announce}, () =>
      buildFilterPopover({...this.#latest, searchMap: this.#searchMap, onRefresh: () => this.refresh()}));
    this.#pop.bind(btn);
    if (this.isOpen) this.refresh();
    return btn;
  }
}
