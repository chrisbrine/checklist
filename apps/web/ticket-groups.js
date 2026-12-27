import {scopedKey} from "./routes.js";

const rank = ["active", "review", "ready", "queued", "blocked", "parked", "draft", "done", "canceled"];
export const aliases = {cancelled: "canceled", completed: "done", in_progress: "active", working: "active", in_review: "review"};
export const categoryLabels = {
  active: "Active", review: "Review", ready: "Ready", queued: "Queued", blocked: "Blocked",
  parked: "Parked", draft: "Draft", done: "Done", canceled: "Canceled", unknown: "Other",
};

export function displayCategory(ticket) {
  const category = aliases[ticket.status_category] ?? ticket.status_category;
  return ticket.readiness === "draft" && category === "queued" ? "draft" : category;
}

export function categoryOrder(category) {
  const order = rank.indexOf(category);
  return order < 0 ? 99 : order;
}

/** The facet with this project and ID; IDs alone repeat across projects in All Tickets. */
export function facetOf(items, projectId, id) {
  return id ? items.find(item => item.project_id === projectId && item.id === id) ?? null : null;
}

/** Authoritative member counts by normalized state from server `status_counts` (never from loaded rows). */
export function triageStateCounts(triage) {
  const raw = triage?.status_counts;
  if (!Array.isArray(raw) || !raw.length) return [];
  const merged = new Map();
  for (const item of raw) {
    const count = Number(item.count ?? 0);
    if (!Number.isFinite(count) || count <= 0) continue;
    const category = aliases[item.category] ?? item.category ?? "queued";
    const prev = merged.get(category);
    if (prev) prev.count += count;
    else merged.set(category, {category, name: item.name || categoryLabels[category] || category, count});
  }
  return [...merged.values()].sort((a, b) => categoryOrder(a.category) - categoryOrder(b.category));
}

/** Authoritative filtered match summary ("3 of 60 match") from server `matched_counts` vs `member_count`. */
export function triageMatchSummary(triage, filtered) {
  if (!filtered || !Array.isArray(triage?.matched_counts)) return null;
  const matched = triage.matched_counts.reduce((sum, item) => sum + (Number(item.count ?? 0) || 0), 0);
  const total = Number(triage.member_count ?? 0);
  if (!Number.isFinite(total) || total <= 0) return null;
  return `${matched} of ${total} match`;
}

function sectionOf(ticket, group, facets) {
  if (group === "epic") {
    if (!ticket.epic_id) return {key: "epic:none", label: "No Epic", order: 1};
    const epic = facetOf(facets.epics, ticket.project_id, ticket.epic_id);
    return {key: `epic:${scopedKey(ticket.project_id, ticket.epic_id)}`, label: epic?.name ?? "Epic", order: 0};
  }
  if (group === "none") return {key: "all", label: "Tickets", order: 0};
  const category = displayCategory(ticket);
  return {key: category, label: categoryLabels[category] ?? category, order: categoryOrder(category)};
}

function groupByStatus(tickets) {
  const groups = new Map();
  for (const ticket of tickets) {
    const category = displayCategory(ticket);
    let group = groups.get(category);
    if (!group) {
      group = {category, label: categoryLabels[category] ?? category, order: categoryOrder(category), tickets: []};
      groups.set(category, group);
    }
    group.tickets.push(ticket);
  }
  return [...groups.values()].sort((a, b) => a.order - b.order);
}

function ensureTriage(triages, ticket, facets) {
  const key = scopedKey(ticket.project_id, ticket.triage_id);
  let entry = triages.get(key);
  if (!entry) {
    const name = facetOf(facets.triages, ticket.project_id, ticket.triage_id)?.name ?? "Triage";
    entry = {triage: {id: ticket.triage_id, project_id: ticket.project_id, name, partial: true}, members: [], seen: new Set()};
    triages.set(key, entry);
  }
  return entry;
}

function indexTriages(units) {
  const triages = new Map();
  for (const unit of units) {
    if (unit.kind !== "triage") continue;
    const key = scopedKey(unit.triage.project_id, unit.triage.id);
    if (!triages.has(key)) triages.set(key, {triage: unit.triage, members: [], seen: new Set()});
    else triages.get(key).triage = unit.triage;
  }
  return triages;
}

function appendExtraMembers(triages, extraMembers, seenTickets) {
  if (!extraMembers) return;
  for (const [key, entry] of triages) {
    for (const ticket of extraMembers.get(key)?.rows ?? []) {
      const idKey = scopedKey(ticket.project_id, ticket.id);
      if (entry.seen.has(idKey)) continue;
      entry.seen.add(idKey);
      seenTickets.add(idKey);
      entry.members.push(ticket);
    }
  }
}

/** Flattened visible ticket order through open Triages (with state groups) and ordinary sections. */
export function visibleOrder(arranged, expanded) {
  const ordered = [];
  for (const entry of arranged.triages) {
    const key = `triage:${scopedKey(entry.triage.project_id, entry.triage.id)}`;
    if (!expanded?.has(key)) continue;
    for (const group of entry.statusGroups) ordered.push(...group.tickets);
  }
  for (const section of arranged.sections) ordered.push(...section.entries);
  return ordered;
}

/**
 * Arrange accumulated units into unified top-level Triages (each shown once, matching the Mac app)
 * followed by ordinary ungrouped tickets in their status/Epic/flat sections.
 */
export function arrange(window, group, extraMembers = null) {
  const triages = indexTriages(window.units);
  const sections = new Map();
  const seenTickets = new Set();
  for (const unit of window.units) {
    if (unit.kind !== "ticket") continue;
    const {ticket} = unit;
    const idKey = scopedKey(ticket.project_id, ticket.id);
    if (seenTickets.has(idKey)) continue;
    seenTickets.add(idKey);
    if (ticket.triage_id) {
      const entry = ensureTriage(triages, ticket, window.facets);
      entry.seen.add(idKey);
      entry.members.push(ticket);
      continue;
    }
    const meta = sectionOf(ticket, group, window.facets);
    const section = sections.get(meta.key) ?? {...meta, entries: []};
    sections.set(meta.key, section);
    section.entries.push(ticket);
  }
  appendExtraMembers(triages, extraMembers, seenTickets);
  return {
    triages: [...triages.values()].map(({triage, members}) => ({triage, members, statusGroups: groupByStatus(members)})),
    sections: [...sections.values()].sort((a, b) => a.order - b.order),
    loadedTickets: seenTickets.size,
  };
}
