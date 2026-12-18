import {badge, button, disclosure, el, heading, note} from "./dom.js";
import {scopedKey} from "./routes.js";

const rank = ["active", "review", "ready", "queued", "blocked", "parked", "draft", "done", "canceled"];
const aliases = {cancelled: "canceled", completed: "done", in_progress: "active", working: "active", in_review: "review"};
export const virtualThreshold = 80;
export const defaultRowHeight = 46;
const sectionHeaderPx = 36, triageItemPx = 56, triageStatusHeadPx = 32, triageControlPx = 36, dividerPx = 24;
export const categoryLabels = {
  active: "Active", review: "Review", ready: "Ready", queued: "Queued", blocked: "Blocked",
  parked: "Parked", draft: "Draft", done: "Done", canceled: "Canceled", unknown: "Other",
};

/** Compute the visible slice `[start, end)` and spacer heights for one ticket section. */
export function virtualRange(total, offsetTop, scrollTop, viewportHeight, rowHeight = defaultRowHeight, overscan = 10) {
  if (!viewportHeight || viewportHeight <= 0 || total <= 0) return {start: 0, end: total, topPx: 0, bottomPx: 0, virtualized: false};
  const relTop = Math.max(0, scrollTop - offsetTop);
  const relBottom = scrollTop + viewportHeight - offsetTop;
  if (relBottom < -overscan * rowHeight) return {start: 0, end: 0, topPx: 0, bottomPx: total * rowHeight, virtualized: true};
  if (relTop > (total + overscan) * rowHeight) return {start: total, end: total, topPx: total * rowHeight, bottomPx: 0, virtualized: true};
  const start = Math.max(0, Math.floor(relTop / rowHeight) - overscan);
  const end = Math.min(total, start + Math.ceil(viewportHeight / rowHeight) + overscan * 2);
  return {start, end, topPx: start * rowHeight, bottomPx: Math.max(0, total - end) * rowHeight, virtualized: true};
}

export function displayCategory(ticket) {
  const category = aliases[ticket.status_category] ?? ticket.status_category;
  return ticket.readiness === "draft" && category === "queued" ? "draft" : category;
}

function categoryOrder(category) {
  const order = rank.indexOf(category);
  return order < 0 ? 99 : order;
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

export const triageDisclosureKey = triage => `triage:${scopedKey(triage.project_id, triage.id)}`;
const ticketKey = ticket => `ticket:${scopedKey(ticket.project_id, ticket.id)}`;

const activeText = value => (typeof value === "string" ? value.trim() : "");

/**
 * The active attempt's resource wait and concise progress. The server sends them only while an
 * attempt holds the ticket, so idle, queued and closed rows render neither.
 */
export function activeAttempt(ticket) {
  const progress = activeText(ticket.active_progress);
  return {wait: activeText(ticket.waiting_for_resource), progress: progress && ticket.active_progress_truncated ? `${progress}…` : progress};
}

function progressLine(progress) {
  if (!progress) return null;
  return el("span", {className: "progress", attrs: {title: progress}}, el("span", {className: "visually-hidden", text: "Progress: "}), el("span", {text: progress}));
}

function ticketRow(ticket, ctx) {
  const key = ticketKey(ticket);
  const assignee = ticket.actual_assignee
    ? `Assigned: ${ticket.actual_assignee}`
    : ticket.planned_assignee ? `Planned: ${ticket.planned_assignee}` : "";
  const project = ctx.showProject ? ctx.projectName(ticket.project_id) : "";
  const tags = ticket.tags.map(tag => tag.name).join(", ");
  const epic = facetOf(ctx.facets?.epics ?? [], ticket.project_id, ticket.epic_id);
  const {wait, progress} = activeAttempt(ticket);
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
    wait ? badge(`Waiting: ${wait}`, "waiting") : null,
    epic ? badge(`Epic: ${epic.name}`, "neutral") : null,
    progressLine(progress),
    el("span", {className: "meta", text: [project, assignee, tags && `Tags: ${tags}`].filter(Boolean).join(" · ")})));
}

function orchestratorBadge(triage) {
  if (triage.partial) return null;
  const actual = triage.orchestrator;
  if (!actual) return badge("Plan · no orchestrator", "neutral");
  const state = actual.current ? "" : " (ended)";
  return badge(`Orchestrator: ${actual.label} · ${actual.provider}${state}`, "orchestrator");
}

function triageCountLabel(triage, shown, filtered) {
  if (triage.partial) return `${shown} loaded`;
  const total = Number(triage.member_count ?? shown);
  if (total === shown) return total === 1 ? "1 ticket" : `${total} tickets`;
  return filtered ? `${shown} of ${total}` : `${shown} of ${total} loaded`;
}

function triageStatusBadges(triage, statusGroups) {
  if (statusGroups.length) return statusGroups.map(group => badge(`${group.label} ${group.tickets.length}`, group.category));
  if (!triage.partial && triage.status_state === "uniform" && triage.status_name) return [badge(triage.status_name, "neutral")];
  if (!triage.partial && triage.status_state === "mixed") return [badge("Mixed statuses", "neutral")];
  return [];
}

function triageListNode(statusGroups, loadState, total, ctx, label) {
  if (statusGroups.length) {
    return el("div", {className: "triage-members"}, ...statusGroups.flatMap(group => [
      el("h4", {className: "triage-status-head", text: `${group.label} · ${group.tickets.length}`}),
      el("ul", {className: "rows members", attrs: {"aria-label": `${group.label} members of ${label}`}},
        ...group.tickets.map(ticket => ticketRow(ticket, ctx))),
    ]));
  }
  if (loadState?.status === "loading") return note("Loading member tickets…", "hint");
  if (loadState?.error) return null;
  return note(total === 0 ? "No current tickets." : "Member tickets not loaded yet.", "hint");
}

function triageLoadControl(triage, membersCount, total, loadState, ctx) {
  if (loadState?.status === "loading") return membersCount ? [note("Loading remaining member tickets…", "hint")] : [];
  if (loadState?.error) {
    const retry = ctx.onLoadTriage ? button("Retry loading Triage tickets", () => ctx.onLoadTriage(triage), {className: "link"}) : null;
    return [note(loadState.error, "warning"), retry].filter(Boolean);
  }
  if (!triage.partial && membersCount < total && ctx.onLoadTriage) {
    return [button(`Load all ${total} tickets in this Triage`, () => ctx.onLoadTriage(triage), {className: "link"})];
  }
  return [];
}

function triageMembersBody(entry, loadState, ctx, label) {
  const {triage, members, statusGroups} = entry;
  const total = triage.partial ? members.length : Number(triage.member_count ?? members.length);
  return [
    triage.purpose ? note(triage.purpose) : null,
    triageListNode(statusGroups, loadState, total, ctx, label),
    ...triageLoadControl(triage, members.length, total, loadState, ctx),
    ctx.onTriage ? button("Show only this Triage", () => ctx.onTriage(triage), {className: "link"}) : null,
  ].filter(Boolean);
}

function triageBlock(entry, ctx) {
  const {triage, members, statusGroups} = entry;
  const scoped = scopedKey(triage.project_id, triage.id);
  const key = triageDisclosureKey(triage);
  const project = ctx.showProject ? ctx.projectName(triage.project_id) : null;
  const label = [triage.key, triage.name, project].filter(Boolean).join(" · ");
  const loadState = ctx.triageLoads?.get(scoped) ?? null;
  return el("li", {className: "triage"}, disclosure({
    label, key, expanded: ctx.expanded.has(key), onToggle: (id, open) => ctx.onToggle(id, open, triage),
    extra: el("span", {className: "triage-meta"},
      badge(triageCountLabel(triage, members.length, !ctx.onLoadTriage), "neutral"),
      ...triageStatusBadges(triage, statusGroups),
      orchestratorBadge(triage)),
    content: () => triageMembersBody(entry, loadState, ctx, label),
  }));
}

function summaryBar(window, loadedTickets, ctx) {
  const matched = window.counts.matched;
  const scoped = window.counts.scoped;
  const base = matched === scoped ? `${matched} tickets` : `${matched} of ${scoped} tickets match`;
  const progress = window.has_more ? ` · ${loadedTickets} loaded` : "";
  const categories = [...(window.counts.categories ?? [])]
    .map(item => ({category: aliases[item.category] ?? item.category, count: item.count}))
    .sort((a, b) => categoryOrder(a.category) - categoryOrder(b.category));
  const chips = categories.map(({category, count}) => {
    const active = ctx.statusFilter === category;
    const label = `${categoryLabels[category] ?? category} ${count}`;
    if (!ctx.onCategory) return badge(label, category);
    return el("button", {
      className: "badge chip",
      text: label,
      attrs: {type: "button", "aria-pressed": active ? "true" : "false"},
      data: {tone: category, key: `chip:${category}`},
      on: {click: () => ctx.onCategory(active ? "all" : category)},
    });
  });
  return el("div", {className: "summary-bar"},
    note(`${base}${progress}`, "summary"),
    chips.length ? el("div", {className: "summary-chips", attrs: {role: "group", "aria-label": "Status totals"}}, ...chips) : null);
}

function virtualSpacer(edge, heightPx) {
  const li = el("li", {className: "virtual-spacer", attrs: {"aria-hidden": "true"}, data: {virtual: edge}});
  if (li.style) li.style.height = `${heightPx}px`; else li.setAttribute("style", `height:${heightPx}px`);
  return li;
}

function sectionList(section, range, ctx) {
  const items = [];
  if (range.topPx > 0) items.push(virtualSpacer("top", range.topPx));
  for (let idx = range.start; idx < range.end; idx += 1) items.push(ticketRow(section.entries[idx], ctx));
  if (range.bottomPx > 0) items.push(virtualSpacer("bottom", range.bottomPx));
  return el("ul", {className: "rows", data: {total: String(section.entries.length), windowStart: String(range.start), windowEnd: String(range.end)}}, ...items);
}

function ordinarySection(section, offsetTop, vp, virtualize, ctx) {
  const range = virtualize
    ? virtualRange(section.entries.length, offsetTop, vp.scrollTop, vp.height, vp.rowHeight, vp.overscan)
    : {start: 0, end: section.entries.length, topPx: 0, bottomPx: 0, virtualized: false};
  return el("section", {className: "status-section", data: {section: section.key}},
    heading(3, `${section.label} · ${section.entries.length}`, `section:${section.key}`),
    sectionList(section, range, ctx));
}

function triagesBlock(triages, hasMore, ctx) {
  const label = hasMore ? `Triages · ${triages.length}+` : `Triages · ${triages.length}`;
  return el("section", {className: "status-section triages-section", data: {section: "triages"}},
    heading(3, label, "section:triages"),
    el("ul", {className: "rows"}, ...triages.map(entry => triageBlock(entry, ctx))));
}

/** Estimate the rendered vertical height of one Triage item, including expanded member rows. */
export function estimateTriageHeight(entry, ctx, rowHeight = defaultRowHeight) {
  if (!ctx.expanded?.has(triageDisclosureKey(entry.triage))) return triageItemPx;
  const body = entry.statusGroups.length
    ? entry.statusGroups.reduce((sum, group) => sum + triageStatusHeadPx + group.tickets.length * rowHeight, 0)
    : triageControlPx;
  return triageItemPx + (entry.triage.purpose ? triageControlPx : 0) + (ctx.onTriage ? triageControlPx : 0) + body;
}

const triagesHeight = (triages, scoped, vp, rowHeight) => vp?.triagesHeight > 0
  ? vp.triagesHeight
  : sectionHeaderPx + triages.reduce((sum, entry) => sum + estimateTriageHeight(entry, scoped, rowHeight), 0);

/** Render accumulated ticket units as top-level Triages plus ungrouped status/Epic sections. */
export function ticketSections(page, ctx) {
  const window = page.tickets_page, scoped = {...ctx, facets: window.facets};
  const {triages, sections, loadedTickets} = arrange(window, scoped.group, scoped.triageLoads);
  const vp = scoped.viewport ? {rowHeight: defaultRowHeight, overscan: 10, threshold: virtualThreshold, ...scoped.viewport} : null;
  const virtualize = Boolean(vp && vp.height > 0 && sections.reduce((sum, s) => sum + s.entries.length, 0) > vp.threshold);
  const rowHeight = vp?.rowHeight ?? defaultRowHeight;
  let cursorY = sectionHeaderPx;
  const blocks = [];
  if (triages.length) { blocks.push(triagesBlock(triages, window.has_more, scoped)); cursorY += triagesHeight(triages, scoped, vp, rowHeight); }
  if (triages.length && sections.length) { blocks.push(el("hr", {className: "section-divider"})); cursorY += dividerPx; }
  for (const section of sections) {
    cursorY += sectionHeaderPx;
    blocks.push(ordinarySection(section, cursorY, vp, virtualize, scoped));
    cursorY += section.entries.length * rowHeight;
  }
  if (!blocks.length) blocks.push(note("No tickets match this view."));
  return [summaryBar(window, loadedTickets, scoped), ...blocks];
}
