import {scopedKey} from "./routes.js";
import {bulkMaxTickets} from "./ticket-intents.js";

export const maxBulkSelection = bulkMaxTickets;
export const defaultRowHeight = 46;

const keys = new WeakMap();

/** Reuse the scoped string across measurements and keyboard steps without retaining old tickets. */
export function ticketKey(ticket) {
  let record = keys.get(ticket);
  if (!record || record.project !== ticket.project_id || record.id !== ticket.id) {
    record = {project: ticket.project_id, id: ticket.id, key: scopedKey(ticket.project_id, ticket.id)};
    keys.set(ticket, record);
  }
  return record.key;
}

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

const facetIndex = new WeakMap();

/** O(1) indexed facet lookup by project and ID; IDs alone repeat across projects in All Tickets. */
export function facetOf(items, projectId, id) {
  if (!id || !Array.isArray(items) || !items.length) return null;
  let map = facetIndex.get(items);
  if (!map) {
    map = new Map();
    for (const item of items) map.set(`${item.project_id}\0${item.id}`, item);
    facetIndex.set(items, map);
  }
  return map.get(`${projectId}\0${id}`) ?? null;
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

/** Triage members always have status sections, even in flat and Epic lists. */
export function inArchiveGroup(ticket, group = "status") {
  if (!ticket.archived || ticket.trashed) return false;
  return Boolean(ticket.triage_id) || (group !== "epic" && group !== "none");
}

function statusSection(category) {
  return {key: category, category, label: categoryLabels[category] ?? category, order: categoryOrder(category)};
}

function sectionOf(ticket, group, facets) {
  if (group === "epic") {
    if (!ticket.epic_id) return {key: "epic:none", label: "No Epic", order: 1};
    const epic = facetOf(facets.epics, ticket.project_id, ticket.epic_id);
    return {key: `epic:${scopedKey(ticket.project_id, ticket.epic_id)}`, label: epic?.name ?? "Epic", order: 0};
  }
  if (group === "none") return {key: "all", label: "Tickets", order: 0};
  return statusSection(displayCategory(ticket));
}

// The service and native status list group by archive flag before category.
// An archived-only list already shows the archive state on every row.
function orderedSections(current, archived) {
  const sorted = groups => [...groups.values()].sort((a, b) => a.order - b.order);
  if (!archived.size) return sorted(current);
  if (!current.size) return sorted(archived);
  const result = sorted(current);
  for (const section of sorted(archived)) {
    result.push({...section, key: `archived:${section.key}`, label: `Archived · ${section.label}`});
  }
  return result;
}

function groupByStatus(tickets) {
  const current = new Map(), archived = new Map();
  for (const ticket of tickets) {
    const category = displayCategory(ticket);
    const groups = inArchiveGroup(ticket) ? archived : current;
    let group = groups.get(category);
    if (!group) {
      group = {...statusSection(category), tickets: []};
      groups.set(category, group);
    }
    group.tickets.push(ticket);
  }
  return orderedSections(current, archived);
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
      const idKey = ticketKey(ticket);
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
  const current = new Map(), archived = new Map();
  const seenTickets = new Set();
  for (const unit of window.units) {
    if (unit.kind !== "ticket") continue;
    const {ticket} = unit;
    const idKey = ticketKey(ticket);
    if (seenTickets.has(idKey)) continue;
    seenTickets.add(idKey);
    if (ticket.triage_id) {
      const entry = ensureTriage(triages, ticket, window.facets);
      entry.seen.add(idKey);
      entry.members.push(ticket);
      continue;
    }
    const meta = sectionOf(ticket, group, window.facets);
    const sections = inArchiveGroup(ticket, group) ? archived : current;
    const section = sections.get(meta.key) ?? {...meta, entries: []};
    sections.set(meta.key, section);
    section.entries.push(ticket);
  }
  appendExtraMembers(triages, extraMembers, seenTickets);
  return {
    triages: [...triages.values()].map(({triage, members}) => ({triage, members, statusGroups: groupByStatus(members)})),
    sections: orderedSections(current, archived),
    loadedTickets: seenTickets.size,
  };
}

const arrangements = new WeakMap();

/** Scroll and disclosure changes reuse the immutable page. Separately fetched members can change independently. */
export function arrangePage(page, group, extraMembers) {
  if (extraMembers?.size) return arrange(page, group, extraMembers);
  const cached = arrangements.get(page);
  if (cached && cached.group === group) return cached.result;
  const result = arrange(page, group);
  arrangements.set(page, {group, result});
  return result;
}

/** Compute the visible slice `[start, end)` and spacer heights for one ticket section (uniform fallback). */
export function virtualRange(total, offsetTop, scrollTop, viewportHeight, rowHeight = defaultRowHeight, overscan = 10) {
  if (!viewportHeight || viewportHeight <= 0 || total <= 0) return {start: 0, end: total, topPx: 0, bottomPx: 0, virtualized: false};
  const relTop = Math.max(0, scrollTop - offsetTop), relBottom = scrollTop + viewportHeight - offsetTop;
  if (relBottom < -overscan * rowHeight) return {start: 0, end: 0, topPx: 0, bottomPx: total * rowHeight, virtualized: true};
  if (relTop > (total + overscan) * rowHeight) return {start: total, end: total, topPx: total * rowHeight, bottomPx: 0, virtualized: true};
  const start = Math.max(0, Math.floor(relTop / rowHeight) - overscan);
  const end = Math.min(total, start + Math.ceil(viewportHeight / rowHeight) + overscan * 2);
  return {start, end, topPx: start * rowHeight, bottomPx: Math.max(0, total - end) * rowHeight, virtualized: true};
}

/** Format singular/plural ticket count summary for the shared list header. */
export function summaryText(window, loadedTickets) {
  const {matched, scoped} = window.counts;
  const word = Number(scoped) === 1 ? "ticket" : "tickets";
  const base = matched === scoped ? `${matched} ${word}` : `${matched} of ${scoped} ${word} match`;
  return `${base}${window.has_more ? ` · ${loadedTickets} loaded` : ""}`;
}

function patchUnitsShared(units, inPlace) {
  let changed = false;
  const next = units.map(u => {
    if (u.kind !== "ticket") return u;
    const hit = inPlace.get(scopedKey(u.ticket.project_id, u.ticket.id));
    if (!hit || hit === u.ticket) return u;
    changed = true;
    return {...u, ticket: hit};
  });
  return changed ? next : units;
}

/** Merge safe same-height ticket updates into an existing page snapshot with structural sharing. */
export function mergeInPlacePage(page, inPlace) {
  if (!inPlace?.size) return page;
  const prevUnits = page.data.tickets_page.units, nextUnits = patchUnitsShared(prevUnits, inPlace);
  let bucketChanged = false;
  const pageBuckets = (page.pageBuckets ?? [page.data]).map(b => {
    const u = patchUnitsShared(b.tickets_page.units, inPlace);
    if (u === b.tickets_page.units) return b;
    bucketChanged = true;
    return {...b, tickets_page: {...b.tickets_page, units: u}};
  });
  if (nextUnits === prevUnits && !bucketChanged) return page;
  const data = nextUnits === prevUnits ? page.data : {...page.data, tickets_page: {...page.data.tickets_page, units: nextUnits}};
  return {...page, data, pageBuckets};
}

/** Find index of a scoped ticket key (`["proj","id"]`) inside `orderedTickets`. */
export const findTicketIndex = (ordered, key) => (ordered ?? []).findIndex(t => ticketKey(t) === key);

/** Compute next/previous ticket in visible order (through open Triages and ordinary sections). */
export function adjacentTicket(ordered, currentKey, delta) {
  if (!ordered.length) return null;
  const idx = currentKey?.startsWith("ticket:") ? findTicketIndex(ordered, currentKey.slice(7)) : -1;
  const nextIdx = idx < 0 ? (delta < 0 ? ordered.length - 1 : 0) : Math.max(0, Math.min(ordered.length - 1, idx + delta));
  return {ticket: ordered[nextIdx], key: `ticket:${ticketKey(ordered[nextIdx])}`, index: nextIdx};
}

/** Selection state over displayed tickets, supporting single toggles, ⇧-ranges, Select shown and 200-ticket project scope. */
export class TicketSelection {
  #active = false;
  #items = new Map();
  #anchorKey = null;

  get active() { return this.#active; }
  get count() { return this.#items.size; }
  get anchorKey() { return this.#anchorKey; }
  has(ticket) { return this.#items.has(scopedKey(ticket.project_id, ticket.id)); }
  enter() { this.#active = true; }
  clear() { this.#items.clear(); this.#anchorKey = null; }
  exit() { this.clear(); this.#active = false; }

  toggle(ticket) {
    this.#active = true;
    const key = scopedKey(ticket.project_id, ticket.id);
    if (this.#items.has(key)) this.#items.delete(key);
    else this.#items.set(key, {id: ticket.id, project_id: ticket.project_id, key: ticket.key});
    this.#anchorKey = key;
    return this.#items.has(key);
  }

  selectRange(ticket, orderedTickets) {
    this.#active = true;
    const targetKey = scopedKey(ticket.project_id, ticket.id);
    const keys = orderedTickets.map(item => scopedKey(item.project_id, item.id));
    const endIdx = keys.indexOf(targetKey);
    if (endIdx < 0) return this.toggle(ticket);
    const startIdx = this.#anchorKey ? keys.indexOf(this.#anchorKey) : endIdx;
    const [from, to] = startIdx >= 0 ? [Math.min(startIdx, endIdx), Math.max(startIdx, endIdx)] : [endIdx, endIdx];
    for (let i = from; i <= to; i += 1) {
      const row = orderedTickets[i];
      this.#items.set(keys[i], {id: row.id, project_id: row.project_id, key: row.key});
    }
    this.#anchorKey = targetKey;
    return this.#items.size;
  }

  selectShown(orderedTickets, preferredProjectId = null) {
    this.#active = true;
    const targetProject = preferredProjectId || this.#primaryProject() || orderedTickets[0]?.project_id || null;
    if (!targetProject) return 0;
    for (const row of orderedTickets) {
      if (row.project_id !== targetProject) continue;
      if (this.#items.size >= maxBulkSelection) break;
      this.#items.set(scopedKey(row.project_id, row.id), {id: row.id, project_id: row.project_id, key: row.key});
    }
    return this.#items.size;
  }

  retain(validKeys) {
    if (!validKeys) return;
    for (const key of [...this.#items.keys()]) if (!validKeys.has(key)) this.#items.delete(key);
  }

  #primaryProject() { return this.#items.values().next().value?.project_id ?? null; }

  eligible(preferredProjectId = null) {
    const all = [...this.#items.values()], projectId = preferredProjectId || this.#primaryProject();
    const sameProject = projectId ? all.filter(item => item.project_id === projectId) : [];
    const ids = sameProject.slice(0, maxBulkSelection).map(item => item.id);
    return {
      projectId, ids, totalSelected: all.length, eligibleCount: ids.length,
      crossProject: all.length > sameProject.length, capped: sameProject.length > maxBulkSelection,
    };
  }
}
