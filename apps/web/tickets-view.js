import {badge, button, disclosure, el, heading, note} from "./dom.js";
import {scopedKey} from "./routes.js";

const rank = ["active", "review", "ready", "queued", "blocked", "parked", "draft", "done", "canceled"];
const aliases = {cancelled: "canceled", completed: "done", in_progress: "active", working: "active", in_review: "review"};
export const categoryLabels = {
  active: "Active", review: "Review", ready: "Ready", queued: "Queued", blocked: "Blocked",
  parked: "Parked", draft: "Draft", done: "Done", canceled: "Canceled", unknown: "Other",
};

export function displayCategory(ticket) {
  const category = aliases[ticket.status_category] ?? ticket.status_category;
  return ticket.readiness === "draft" && category === "queued" ? "draft" : category;
}

/** The facet with this project and ID; IDs alone repeat across projects in All Tickets. */
export function facetOf(items, projectId, id) {
  return id ? items.find(item => item.project_id === projectId && item.id === id) ?? null : null;
}

function sectionOf(ticket, group, facets) {
  if (group === "epic") {
    if (!ticket.epic_id) return {key: "epic:none", label: "No Epic", order: 1};
    const epic = facetOf(facets.epics, ticket.project_id, ticket.epic_id);
    return {key: `epic:${scopedKey(ticket.project_id, ticket.epic_id)}`, label: epic?.name ?? "Epic", order: 0};
  }
  if (group === "none") return {key: "all", label: "Tickets", order: 0};
  const category = displayCategory(ticket);
  const order = rank.indexOf(category);
  return {key: category, label: categoryLabels[category] ?? category, order: order < 0 ? 99 : order};
}

function triageEntry(section, ticket, triages, facets) {
  const key = scopedKey(ticket.project_id, ticket.triage_id);
  let entry = section.groups.get(key);
  if (!entry) {
    const name = facetOf(facets.triages, ticket.project_id, ticket.triage_id)?.name ?? "Triage";
    const triage = triages.get(key) ?? {id: ticket.triage_id, project_id: ticket.project_id, name, partial: true};
    entry = {triage, members: []};
    section.groups.set(key, entry);
    section.entries.push(entry);
  }
  return entry;
}

/**
 * Arrange page units into sections; Triage members group inline within their own section. Triages are
 * keyed by (project, ID), so equal IDs from two projects never share a header.
 */
export function arrange(window, group) {
  const triages = new Map(window.units.filter(unit => unit.kind === "triage")
    .map(unit => [scopedKey(unit.triage.project_id, unit.triage.id), unit.triage]));
  const sections = new Map();
  for (const unit of window.units) {
    if (unit.kind !== "ticket") continue;
    const {ticket} = unit;
    const meta = sectionOf(ticket, group, window.facets);
    const section = sections.get(meta.key) ?? {...meta, entries: [], groups: new Map()};
    sections.set(meta.key, section);
    if (ticket.triage_id) triageEntry(section, ticket, triages, window.facets).members.push(ticket);
    else section.entries.push({ticket});
  }
  const grouped = new Set([...sections.values()].flatMap(section => [...section.groups.keys()]));
  const empty = [...triages].filter(([key]) => !grouped.has(key)).map(([, triage]) => triage);
  return {sections: [...sections.values()].sort((a, b) => a.order - b.order), empty};
}

function sectionCount(window, section, group) {
  if (group !== "status") return String(section.entries.reduce((n, entry) => n + (entry.members?.length ?? 1), 0));
  return window.counts.categories.find(item => (aliases[item.category] ?? item.category) === section.key)?.count ?? "0";
}

function ticketKey(ticket) {
  return `ticket:${scopedKey(ticket.project_id, ticket.id)}`;
}

function ticketRow(ticket, ctx) {
  const key = ticketKey(ticket);
  const assignee = ticket.actual_assignee
    ? `Assigned: ${ticket.actual_assignee}`
    : ticket.planned_assignee ? `Planned: ${ticket.planned_assignee}` : "";
  const project = ctx.showProject ? ctx.projectName(ticket.project_id) : "";
  const tags = ticket.tags.map(tag => tag.name).join(", ");
  const epic = facetOf(ctx.facets?.epics ?? [], ticket.project_id, ticket.epic_id);
  return el("li", {},
    el("button", {
      className: "row ticket",
      attrs: {type: "button", "aria-current": ctx.selected === key ? "true" : null},
      data: {key},
      on: {click: event => ctx.onSelect(ticket, event.currentTarget)},
    },
    el("span", {className: "key", text: ticket.key}),
    el("span", {className: "title", text: ticket.title}),
    badge(ticket.status_name, displayCategory(ticket)),
    epic ? badge(`Epic: ${epic.name}`, "neutral") : null,
    el("span", {className: "meta", text: [project, assignee, tags && `Tags: ${tags}`].filter(Boolean).join(" · ")})));
}

function orchestratorBadge(triage) {
  if (triage.partial) return null;
  const actual = triage.orchestrator;
  if (!actual) return badge("Plan · no orchestrator", "neutral");
  const state = actual.current ? "" : " (ended)";
  return badge(`Orchestrator: ${actual.label} · ${actual.provider}${state}`, "orchestrator");
}

function triageState(triage) {
  if (triage.partial) return "";
  if (triage.status_state === "uniform") return triage.status_name;
  return triage.status_state === "mixed" ? "Mixed statuses" : "Empty";
}

function triageBlock(entry, sectionKey, ctx) {
  const {triage, members} = entry;
  const key = `triage:${scopedKey(triage.project_id, triage.id)}:${sectionKey}`;
  const project = ctx.showProject ? ctx.projectName(triage.project_id) : null;
  const label = [triage.key, triage.name, project].filter(Boolean).join(" · ");
  const counts = triage.partial ? `${members.length} here` : `${members.length} here of ${triage.member_count}`;
  return el("li", {className: "triage"}, disclosure({
    label: `Triage ${label}`, key, expanded: ctx.expanded.has(key), onToggle: ctx.onToggle,
    extra: el("span", {className: "triage-meta"}, badge(counts, "neutral"), triageState(triage) && badge(triageState(triage), "neutral"), orchestratorBadge(triage)),
    content: () => [
      triage.purpose ? note(triage.purpose) : null,
      el("ul", {className: "rows members", attrs: {"aria-label": `Members of ${label}`}}, ...members.map(ticket => ticketRow(ticket, ctx))),
      ctx.onTriage ? button("Show only this Triage", () => ctx.onTriage(triage), {className: "link"}) : null,
    ],
  }));
}

/** Render a rich ticket page as status sections with inline Triage disclosures. */
export function ticketSections(page, ctx) {
  const window = page.tickets_page;
  ctx = {...ctx, facets: window.facets};
  const {sections, empty} = arrange(window, ctx.group);
  const blocks = sections.map(section => el("section", {className: "status-section", data: {section: section.key}},
    heading(3, `${section.label} · ${sectionCount(window, section, ctx.group)}`, `section:${section.key}`),
    el("ul", {className: "rows"}, ...section.entries.map(entry =>
      entry.ticket ? ticketRow(entry.ticket, ctx) : triageBlock(entry, section.key, ctx)))));
  if (empty.length) {
    blocks.unshift(el("section", {className: "status-section"}, heading(3, "Triages", "section:triages"),
      el("ul", {className: "rows"}, ...empty.map(triage => triageBlock({triage, members: []}, "none", ctx)))));
  }
  if (!blocks.length) blocks.push(note("No tickets match this view."));
  const summary = `${window.counts.matched} of ${window.counts.scoped} tickets match`;
  return [note(summary, "summary"), ...blocks];
}

/** Epic rows for the Epics tab. Selecting one filters Tickets by its exact ID. */
export function epicRows(page, ctx) {
  if (!page.rows.length) return [note("This project has no Epics.")];
  return [el("ul", {className: "rows"}, ...page.rows.map(epic => el("li", {},
    el("button", {
      className: "row epic",
      attrs: {type: "button"},
      data: {key: `epic:${scopedKey(epic.project_id, epic.id)}`},
      on: {click: () => ctx.onEpic(epic)},
    },
    el("span", {className: "key", text: epic.key}),
    el("span", {className: "title", text: epic.title}),
    badge(epic.archived ? `Archived · ${epic.status}` : epic.status, "neutral"),
    el("span", {className: "meta", text: [`${epic.ticket_count} tickets`, epic.summary].filter(Boolean).join(" · ")})))))];
}
