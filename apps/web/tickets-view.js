import {badge, button, disclosure, el, heading, note} from "./dom.js";
import {glyph, ticketStates} from "./glyphs.js";
import {renderPastTriages} from "./past-triages.js";
import {defaultFilters, isUnfilteredTickets, scopedKey} from "./routes.js";
import {classifyHeldUpdate} from "./row-heights.js";
import {activeFilterCount} from "./ticket-filter.js";
import {aliases, arrange, arrangePage, categoryLabels, categoryOrder, defaultRowHeight, displayCategory, findTicketIndex, mergeInPlacePage, summaryText, ticketKey, triageMatchSummary, triageStateCounts, virtualRange, visibleOrder} from "./ticket-groups.js";
import {activeAttempt, createTicketRow, hasSecondLine, patchTicketRow, stripBidi} from "./ticket-row.js";
import {paneApplyFilter, paneOpenNewTicket, paneToggleSelected, routeRowClick} from "./ticket-select.js";
import {deferHeightChangingRows, patchScrolledGrid, rememberGrid, rememberRows, estimateTriageHeight as calcTriageHeight, reconcilePendingPage, triageRanges, triageShell} from "./ticket-stability.js";
import {saveTicketsPlace} from "./ticket-views.js";

export {activeAttempt, arrange, categoryLabels, defaultRowHeight, displayCategory, virtualRange};
export const virtualThreshold = 80;
const sectionHeaderPx = 36, dividerPx = 24;

export const triageDisclosureKey = triage => `triage:${scopedKey(triage.project_id, triage.id)}`;

function sliceFor(items, offsetTop, vp, virtualize, ctx) {
  if (!virtualize) return {start: 0, end: items.length, topPx: 0, bottomPx: 0, pinnedIndex: -1, totalPx: items.length * (vp?.rowHeight ?? defaultRowHeight)};
  if (ctx.heights) {
    const isNarrow = Boolean(vp?.isNarrow);
    return ctx.heights.virtualSlice(items, t => ctx.heights.heightOf(t, hasSecondLine(t), isNarrow), offsetTop, vp.scrollTop, vp.height, vp.overscan, ctx.keepKey, isNarrow ? "n" : "w");
  }
  const r = virtualRange(items.length, offsetTop, vp.scrollTop, vp.height, vp.rowHeight, vp.overscan);
  return {...r, pinnedIndex: -1, totalPx: items.length * (vp?.rowHeight ?? defaultRowHeight)};
}

function virtualSpacer(edge, heightPx) {
  const li = el("li", {className: "virtual-spacer", attrs: {"aria-hidden": "true"}, data: {virtual: edge}});
  if (li.style?.setProperty) li.style.setProperty("height", `${heightPx}px`);
  else if (li.style) li.style.height = `${heightPx}px`;
  else li.setAttribute("style", `height:${heightPx}px`);
  return li;
}

function rowListNode(items, range, ctx, rowStart, listClass = "rows", ariaLabel = null) {
  const nodes = [];
  const pinAt = idx => { const row = createTicketRow(items[idx], ctx, rowStart + idx); row.classList.toggle("pinned-offscreen", true); return row; };
  if (range.pinnedIndex >= 0 && range.pinnedIndex < range.start) nodes.push(pinAt(range.pinnedIndex));
  if (range.topPx > 0) nodes.push(virtualSpacer("top", range.topPx));
  for (let idx = range.start; idx < range.end; idx += 1) nodes.push(createTicketRow(items[idx], ctx, rowStart + idx));
  if (range.bottomPx > 0) nodes.push(virtualSpacer("bottom", range.bottomPx));
  if (range.pinnedIndex >= range.end) nodes.push(pinAt(range.pinnedIndex));
  return rememberRows(el("ul", {
    className: listClass, attrs: ariaLabel ? {"aria-label": ariaLabel} : {},
    data: {total: String(items.length), windowStart: String(range.start), windowEnd: String(range.end)},
  }, ...nodes), items, range);
}

function orchestratorBadge(triage, shared) {
  if (triage.partial) return null;
  const actual = triage.orchestrator;
  if (!actual) return shared ? el("span", {className: "row-who planned", text: "Plan"}) : badge("Plan · no orchestrator", "neutral");
  const label = stripBidi(actual.label);
  if (shared) return el("span", {className: "row-who", text: label});
  return badge(`Orchestrator: ${label} · ${actual.provider}${actual.current ? "" : " (ended)"}`, "orchestrator");
}

function triageCountChips(triage, statusGroups) {
  const fromServer = triageStateCounts(triage);
  if (fromServer.length) {
    return [el("span", {className: "triage-stats"}, ...fromServer.map(({category, count}) => {
      const spec = ticketStates[category] ?? ticketStates.queued;
      return el("span", {className: `triage-stat ${spec.tone}`}, glyph(spec.sign), el("span", {text: String(count)}));
    }))];
  }
  if (statusGroups.length) return statusGroups.map(group => badge(`${group.label} ${group.tickets.length}`, group.category));
  if (!triage.partial && triage.status_state === "uniform" && triage.status_name) return [badge(stripBidi(triage.status_name), "neutral")];
  return !triage.partial && triage.status_state === "mixed" ? [badge("Mixed statuses", "neutral")] : [];
}

function triageLoadControl(triage, membersCount, total, loadState, ctx) {
  if (loadState?.status === "loading") return membersCount ? [note("Loading remaining member tickets…", "hint")] : [];
  if (loadState?.error) {
    const retry = ctx.onLoadTriage ? button("Retry loading Triage tickets", () => ctx.onLoadTriage(triage), {className: "link"}) : null;
    return [note(loadState.error, "warning"), retry].filter(Boolean);
  }
  return !triage.partial && membersCount < total && ctx.onLoadTriage
    ? [button(`Load all ${total} tickets in this Triage`, () => ctx.onLoadTriage(triage), {className: "link"})] : [];
}

function triageMembersBody(entry, loadState, ctx, label, ranges) {
  const {triage, members, statusGroups} = entry;
  const total = triage.partial ? members.length : Number(triage.member_count ?? members.length);
  const memberList = statusGroups.length
    ? el("div", {className: "triage-members"}, ...statusGroups.flatMap((group, index) => {
      const {range, row} = ranges[index];
      const list = rowListNode(group.tickets, range, ctx, row, "rows members", `${group.label} members of ${label}`);
      return [el("h4", {className: "triage-status-head", text: `${group.label} · ${group.tickets.length}`}), list];
    }))
    : loadState?.status === "loading" ? note("Loading member tickets…", "hint")
      : loadState?.error ? null : note(total === 0 ? "No current tickets." : "Member tickets not loaded yet.", "hint");
  return [
    triage.purpose ? note(stripBidi(triage.purpose)) : null, memberList,
    ...triageLoadControl(triage, members.length, total, loadState, ctx),
    ctx.onTriage ? button("Show only this Triage", () => ctx.onTriage(triage), {className: "link"}) : null,
  ].filter(Boolean);
}

function triageBlock(entry, ctx, cursorRef, vp, virtualize) {
  const {triage, statusGroups} = entry;
  const scoped = scopedKey(triage.project_id, triage.id), key = triageDisclosureKey(triage);
  const project = ctx.showProject ? stripBidi(ctx.projectName(triage.project_id)) : null;
  const label = [stripBidi(triage.key), stripBidi(triage.name), project].filter(Boolean).join(" · ");
  const loadState = ctx.triageLoads?.get(scoped) ?? null, matchText = triageMatchSummary(triage, Boolean(ctx.filtered));
  const expanded = ctx.expanded.has(key);
  const ranges = triageRanges(entry, expanded, cursorRef, (items, y) => sliceFor(items, y, vp, virtualize, ctx));
  return triageShell(entry, ctx, label, expanded, ranges, () => {
    const block = disclosure({
      label, key, expanded, onToggle: (id, open) => ctx.onToggle(id, open, triage),
      extra: el("span", {className: "triage-meta"}, orchestratorBadge(triage, Boolean(ctx.shared)),
        ...triageCountChips(triage, statusGroups), matchText ? el("span", {className: "triage-match", text: matchText}) : null),
      content: () => triageMembersBody(entry, loadState, ctx, label, ranges),
    });
    if (ctx.onOpenTriage && block.childNodes?.[0]) {
      const openBtn = button("›", event => { event.stopPropagation(); ctx.onOpenTriage(triage, event.currentTarget); }, {
        className: "icon triage-open-btn", attrs: {"aria-label": `Open Triage ${stripBidi(triage.key || triage.name)}`}, data: {key: `triage-open:${scoped}`},
      });
      const [toggle, ...rest] = block.childNodes;
      block.replaceChildren(el("div", {className: "triage-head-wrap"}, toggle, openBtn), ...rest);
    }
    return el("li", {className: "triage"}, block);
  });
}

function heldContent(count, onShow) {
  if (!count) return [];
  return [el("div", {className: "held-bar", attrs: {role: "status"}},
    el("span", {text: count === 1 ? "1 change" : `${count} changes`}),
    button("Show", () => onShow?.(), {className: "link", data: {key: "held:show"}}))];
}

/** Update the reserved inline held-list slot in place without rebuilding rows or shifting layout. */
function updateHeldBar(listEl, count, onShow) {
  const slot = listEl?.querySelector?.('[data-key="held:slot"]');
  if (slot) slot.replaceChildren(...heldContent(count, onShow));
}

function summaryBar(window, loadedTickets, ctx) {
  const text = summaryText(window, loadedTickets);
  if (ctx.shared) {
    return el("div", {className: "summary-bar"},
      el("p", {className: "summary", text, data: {key: "tickets:summary"}}),
      el("div", {className: "held-slot", data: {key: "held:slot"}}, ...heldContent(ctx.heldCount, ctx.onShowHeld)));
  }
  const categories = [...(window.counts.categories ?? [])]
    .map(item => ({category: aliases[item.category] ?? item.category, count: item.count}))
    .sort((a, b) => categoryOrder(a.category) - categoryOrder(b.category));
  const chips = categories.map(({category, count}) => {
    const active = ctx.statusFilter === category, label = `${categoryLabels[category] ?? category} ${count}`;
    return ctx.onCategory ? el("button", {
      className: "badge chip", text: label, attrs: {type: "button", "aria-pressed": active ? "true" : "false"},
      data: {tone: category, key: `chip:${category}`}, on: {click: () => ctx.onCategory(active ? "all" : category)},
    }) : badge(label, category);
  });
  return el("div", {className: "summary-bar"}, note(text, "summary"),
    chips.length ? el("div", {className: "summary-chips", attrs: {role: "group", "aria-label": "Status totals"}}, ...chips) : null);
}

function emptyState(window, ctx) {
  if (ctx.filters?.surface === "trash") return el("div", {className: "ticket-empty"}, note("Trash is empty."));
  if (Number(window.counts?.scoped ?? 0) === 0 && !ctx.filtered) {
    return el("div", {className: "ticket-empty"}, note("No tickets yet."),
      !ctx.shared && ctx.host?.can("new_ticket") ? button("New ticket…", () => ctx.onNewTicket?.(), {className: "primary"}) : null);
  }
  return el("div", {className: "ticket-empty"}, note("No ticket matches."), el("div", {className: "ticket-empty-actions"},
    ctx.onClearFilters ? button("Clear all", () => ctx.onClearFilters(), {className: "quiet-button", data: {key: "empty:clear"}}) : null,
    ctx.onShowClosed && !ctx.filters?.archived ? button("Show closed", () => ctx.onShowClosed(), {className: "quiet-button", data: {key: "empty:closed"}}) : null));
}

/** Estimate the rendered vertical height of one Triage item, including expanded member rows. */
export const estimateTriageHeight = (entry, ctx, rowHeight = defaultRowHeight) => calcTriageHeight(entry, ctx, triageDisclosureKey, hasSecondLine, rowHeight);

/** Keep keyboard navigation and mounted rows on the same revisions without replacing focused buttons. */
function patchRenderedRows(container, ticketsByKey, ctx, ordered = []) {
  for (let i = 0; i < ordered.length; i += 1) ordered[i] = ticketsByKey.get(ticketKey(ordered[i])) ?? ordered[i];
  let patched = 0;
  for (const li of container?.querySelectorAll?.("li") ?? []) {
    const ticket = ticketsByKey.get(li.dataset?.ticketKey);
    if (ticket) { patchTicketRow(li, ticket, ctx); patched += 1; }
  }
  return patched;
}

/** Build the shared ticket row context bundle for `MainPane`. */
export function buildSharedRowContext(pane, data, viewport, announce) {
  const {state} = pane.app;
  const canSelect = pane.host.can("bulk_form") && state.filters.surface !== "trash"
    && !state.projects?.find(p => p.id === state.project)?.archived;
  const arranged = arrangePage(data.tickets_page, state.filters.group, pane.triageLoads);
  const ordered = visibleOrder(arranged, state.expanded);
  const firstKey = ordered[0] ? `ticket:${scopedKey(ordered[0].project_id, ordered[0].id)}` : null;
  const activeRowKey = pane.activeRowKey?.startsWith("ticket:") && findTicketIndex(ordered, pane.activeRowKey.slice(7)) >= 0 ? pane.activeRowKey : firstKey;
  const fKey = document.activeElement?.closest?.("[data-key]")?.dataset?.key;
  const ctx = {
    ...pane.app.listContext(), shared: true, viewport, heights: pane.heights, host: pane.host, isDesktop: pane.host.available,
    arranged, announce, filters: state.filters, filtered: !isUnfilteredTickets(state.filters) || activeFilterCount(state.filters) > 0, rowFields: pane.currentRowFields(),
    selecting: canSelect && pane.selection.active, isSelected: t => canSelect && pane.selection.has(t), activeRowKey,
    keepKey: fKey?.startsWith("ticket:") ? fKey : null,
    heldCount: pane.held.pendingCount, onShowHeld: () => pane.flushHeld(),
    pastTriages: pane.pastTriages, app: pane.app, onPastRender: () => pane.render("passive"),
    onToggleSelect: t => paneToggleSelected(pane, t),
    onToggle: (key, open, triage) => { pane.app.toggle(key, open, triage); saveTicketsPlace(pane); },
    onRowClick: (t, node, ev) => routeRowClick(t, node, ev, {
      canSelect, selection: pane.selection, ordered, onSelect: (r, elNode) => pane.app.select(r, elNode),
      onSelectionChange: () => { pane.held.setReason("select", pane.selection.active); pane.render("toolbar"); },
    }),
    onNewTicket: () => paneOpenNewTicket(pane),
    onClearFilters: () => paneApplyFilter(pane, {...defaultFilters(), epic_id: "", triage_id: "", group: state.filters.group, order: state.filters.order}),
    onShowClosed: () => paneApplyFilter(pane, {...state.filters, surface: "archived", archived: true, status: "all"}),
    onOpenTriage: (triage, node) => pane.app.open({kind: "triage", project: triage.project_id, id: triage.id, title: `${triage.key} · ${triage.name}`, row: triage}, node),
  };
  return {ctx, ordered};
}

function applyInPlaceTicketUpdate(pane, nextPage, inPlace, ctx, listEl, clearPending = false) {
  const prev = pane.page.data.tickets_page, next = nextPage.data.tickets_page;
  const toolbarStale = JSON.stringify(prev.facets) !== JSON.stringify(next.facets) || JSON.stringify(prev.counts) !== JSON.stringify(next.counts);
  pane.page = nextPage; pane.next = nextPage.next;
  if (inPlace.size) patchRenderedRows(listEl, inPlace, ctx, pane.orderedTickets);
  const sumEl = listEl?.querySelector?.('[data-key="tickets:summary"]');
  if (sumEl) sumEl.textContent = summaryText(next, next.units.filter(u => u.kind === "ticket").length);
  if (clearPending && pane.held.hasPending) { pane.held.dropPending(); updateHeldBar(listEl, 0); }
  if (toolbarStale) pane.refreshToolbar?.();
  pane.syncSummary?.();
}

function holdStructuralUpdate(pane, nextPage, cls, ctx, listEl, announce) {
  if (cls.inPlace.size) { pane.page = mergeInPlacePage(pane.page, cls.inPlace); patchRenderedRows(listEl, cls.inPlace, ctx, pane.orderedTickets); }
  if (pane.held.hold(nextPage, cls.waitingCount)) announce(cls.waitingCount === 1 ? "1 change waiting" : `${cls.waitingCount} changes waiting`);
  updateHeldBar(listEl, pane.held.pendingCount, () => pane.flushHeld());
}

function classifyLivePage(pane, nextPage, listEl, announce) {
  const vp = pane.viewport();
  const opts = {isNarrow: vp.isNarrow, hasSubLine: hasSecondLine, group: pane.app.state.filters.group};
  const cls = classifyHeldUpdate(pane.page.data.tickets_page.units, nextPage.data.tickets_page.units, opts);
  const ctx = cls.inPlace.size ? buildSharedRowContext(pane, pane.page.data, vp, announce).ctx : null;
  if (pane.held.isHeld && cls.inPlace.size) deferHeightChangingRows(listEl, cls, ctx, createTicketRow);
  return {cls, ctx};
}

/** Commit an incoming ticket update: patch measured same-height rows in place, reconcile pending revisions, hold height/structural changes. */
export function commitTicketUpdate(pane, nextPage, mode, listEl, announce, fallbackRender = true) {
  if (mode === "passive" && pane.page?.kind === "tickets" && nextPage?.kind === "tickets") {
    const isDelta = fallbackRender && pane.held.hasPending, target = isDelta ? reconcilePendingPage(pane.held.pending, nextPage) : nextPage;
    const {cls, ctx} = classifyLivePage(pane, target, listEl, announce);
    if (!cls.hasStructural) { applyInPlaceTicketUpdate(pane, target, cls.inPlace, ctx, listEl, true); return true; }
    if (pane.held.isHeld) { holdStructuralUpdate(pane, target, cls, ctx, listEl, announce); return true; }
    if (isDelta) { pane.held.dropPending(); pane.page = target; pane.render(mode); return true; }
  }
  if (!fallbackRender) return false;
  pane.held.dropPending(); pane.page = nextPage; pane.render(mode); return true;
}

function buildSectionBlocks(triages, sections, window, scoped, vp, virtualize) {
  const cursorRef = {y: sectionHeaderPx, row: 1}, blocks = [];
  if (triages.length) {
    const label = window.has_more ? `Triages · ${triages.length}+` : `Triages · ${triages.length}`;
    blocks.push(el("section", {className: "status-section triages-section", data: {section: "triages"}},
      heading(3, label, "section:triages"),
      el("ul", {className: "rows"}, ...triages.map(entry => triageBlock(entry, scoped, cursorRef, vp, virtualize)))));
    if (vp?.triagesHeight > 0) cursorRef.y = sectionHeaderPx + vp.triagesHeight;
  }
  if (triages.length && sections.length) { blocks.push(el("hr", {className: "section-divider"})); cursorRef.y += dividerPx; }
  for (const section of sections) {
    cursorRef.y += sectionHeaderPx;
    const range = sliceFor(section.entries, cursorRef.y, vp, virtualize, scoped);
    blocks.push(el("section", {className: "status-section", data: {section: section.key}},
      heading(scoped.shared ? 2 : 3, `${section.label} · ${section.entries.length}`, `section:${section.key}`),
      rowListNode(section.entries, range, scoped, cursorRef.row)));
    cursorRef.y += range.totalPx;
    cursorRef.row += section.entries.length;
  }
  return blocks;
}

// Keep the live update slot beside the first group title when All already shows the total.
function placeSummary(summary, first, window, ctx) {
  if (window.has_more || ctx.filtered || ctx.filters?.surface === "trash" ||
      window.counts.scoped !== window.counts.matched || !first?.matches("h2, h3")) return summary;
  first.replaceWith(summary);
  summary.querySelector(".summary").classList.add("visually-hidden");
  summary.prepend(first);
  return null;
}

/** Render accumulated ticket units as top-level Triages plus ungrouped status/Epic sections inside a `role="grid"`. */
export function ticketSections(page, ctx, scrollList = null) {
  const window = page.tickets_page, scoped = {...ctx, facets: window.facets};
  const {triages, sections, loadedTickets} = scoped.arranged ?? arrange(window, scoped.group, scoped.triageLoads);
  const vp = scoped.viewport ? {rowHeight: defaultRowHeight, overscan: 10, threshold: virtualThreshold, ...scoped.viewport} : null;
  const totalVisible = triages.reduce((s, e) => s + (scoped.expanded?.has(triageDisclosureKey(e.triage)) ? e.members.length : 0), 0)
    + sections.reduce((s, sec) => s + sec.entries.length, 0);
  const virtualize = Boolean(vp && vp.height > 0 && totalVisible > vp.threshold);
  if (virtualize && patchScrolledGrid(scrollList, scoped, vp, sliceFor, createTicketRow, virtualSpacer)) return null;
  const blocks = buildSectionBlocks(triages, sections, window, scoped, vp, virtualize);
  if (!blocks.length) blocks.push(emptyState(window, scoped));
  const summary = summaryBar(window, loadedTickets, scoped);
  if (!scoped.shared) return [summary, ...blocks];
  const past = scoped.pastTriages && scoped.app ? renderPastTriages(scoped.pastTriages, {
    app: scoped.app, onRender: scoped.onPastRender, onOpenTriage: scoped.onOpenTriage, onFilterTriage: scoped.onTriage,
  }) : null;
  const root = el("div", {className: "ticket-list-root", attrs: {role: "grid", "aria-label": "Tickets", "aria-rowcount": String(totalVisible)}},
    placeSummary(summary, blocks[0].firstElementChild, window, scoped), ...blocks, past);
  rememberGrid(root, scoped);
  return [root];
}
