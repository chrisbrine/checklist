import {el} from "./dom.js";
import {activeSourceLabel, matchesSourceFilters, sourceFilterControls} from "./integrations-filter.js";
import {clampText, scopedKey, scopedParts} from "./routes.js";
import {categoryLabels} from "./tickets-view.js";

export const categoryAliases = {cancelled: "canceled", completed: "done", in_progress: "active", working: "active", in_review: "review"};
const closedCategories = new Set(["done", "canceled"]);

function select(name, label, options, current, onChange) {
  const values = new Set(options.map(([value]) => value));
  if (current && !values.has(current)) options = [...options, [current, "Selected item"]];
  const control = el("select", {
    attrs: {name, id: `filter-${name}`},
    data: {key: `filter:${name}`},
    on: {change: event => onChange(name, event.currentTarget.value)},
  }, ...options.map(([value, text]) => el("option", {text, attrs: {value, selected: value === (current ?? "")}})));
  return el("label", {className: "field"}, el("span", {text: label}), control);
}

function textField(name, label, value, type = "search") {
  return el("label", {className: "field grow"}, el("span", {text: label}), el("input", {
    attrs: {name, type, value: value ?? "", autocomplete: "off", spellcheck: "false"},
    data: {key: `filter:${name}`},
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

let facetsOpen = null;

function facetDisclosure(row, active) {
  const details = el("details", {className: "facet-details", attrs: {open: facetsOpen ?? (active || window.matchMedia("(min-width: 720px)").matches)}},
    el("summary", {text: active ? "Filters (active)" : "Filters", data: {key: "filter:details"}}), row);
  details.addEventListener("toggle", () => { facetsOpen = details.open; });
  return details;
}

const statusOptions = [["all", "All statuses"], ...Object.entries(categoryLabels).filter(([key]) => key !== "unknown")];

/** Epic and Triage options keyed by (project, ID); `projectName` labels them in All Tickets. */
function scopedOptions(items, projectName) {
  return items.map(item => [scopedKey(item.project_id, item.id),
    projectName ? `${item.name} · ${projectName(item.project_id)}` : item.name]);
}

function activeSourceNote(filters, facets) {
  const summary = activeSourceLabel(filters, facets);
  return summary ? el("p", {className: "ext-active-filter small quiet", text: summary}) : null;
}

/** Facet and search controls for a Tickets view. `projectName` is set only across projects. */
export function ticketToolbar(filters, facets, onFilter, projectName = null) {
  const change = (name, value) => onFilter({...filters, [name]: value});
  const archived = el("label", {className: "field check"}, el("input", {
    attrs: {type: "checkbox", name: "archived", checked: Boolean(filters.archived)},
    data: {key: "filter:archived"},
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
  const search = searchForm([
    textField("text", "Search", filters.text),
    textField("assignee", "Assignee", filters.assignee, "text"),
  ], values => onFilter({...filters, ...values}), "Search tickets");
  const active = ["tag", "epic", "triage", "assignee", "source_provider", "external_state"].some(key => filters[key])
    || (filters.status && filters.status !== "all") || filters.archived;
  return el("div", {className: "filters"}, search, facetDisclosure(facetsRow, Boolean(active)), activeSourceNote(filters, facets));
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
const matchesAssigneeFilter = (ticket, assignee) => !assignee || assignee === "all" ? true : assignee === "unassigned" ? !ticket.actual_assignee : assignee === "agent" && Boolean(ticket.actual_assignee);

function matchesFacetFilters(ticket, filters) {
  const tag = scopedId(filters?.tag);
  if (tag && tag !== "all" && !(ticket.tags ?? []).some(item => item.id === tag)) return false;
  return matchesGroupFilter(filters?.epic, ticket.epic_id)
    && matchesGroupFilter(filters?.triage, ticket.triage_id)
    && matchesAssigneeFilter(ticket, filters?.assignee)
    && matchesSourceFilters(ticket, filters);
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

/** True when `ticket` satisfies the active non-text ticket view filters. */
export function ticketMatchesFilters(ticket, filters) {
  const raw = categoryAliases[ticket.status_category] ?? ticket.status_category;
  const closed = Boolean(ticket.archived) || closedCategories.has(raw);
  return closed === Boolean(filters?.archived) && matchesStatusFilter(ticket, scopedId(filters?.status) || "all", closed) && matchesFacetFilters(ticket, filters);
}
