import {badge, button, disclosure, el, heading, note} from "./dom.js";
import {glyph, ticketStates} from "./glyphs.js";
import {renderPastTriages} from "./past-triages.js";
import {defaultFilters, isUnfilteredTickets, scopedKey} from "./routes.js";
import {classifyHeldUpdate} from "./row-heights.js";
import {aliases, arrange, categoryLabels, categoryOrder, displayCategory, triageMatchSummary, triageStateCounts, visibleOrder} from "./ticket-groups.js";
import {activeAttempt, createTicketRow, hasSecondLine, patchTicketRow, stripBidi} from "./ticket-row.js";
import {paneApplyFilter, paneOpenNewTicket, paneToggleSelected, routeRowClick} from "./ticket-select.js";
import {saveTicketsPlace} from "./ticket-views.js";

export {activeAttempt, arrange, categoryLabels, displayCategory};
export const virtualThreshold = 80;
export const defaultRowHeight = 46;
const sectionHeaderPx = 36, triageItemPx = 56, triageStatusHeadPx = 32, triageControlPx = 36, dividerPx = 24;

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

export const triageDisclosureKey = triage => `triage:${scopedKey(triage.project_id, triage.id)}`;

function sliceFor(items, offsetTop, vp, virtualize, ctx) {
  if (!virtualize) return {start: 0, end: items.length, topPx: 0, bottomPx: 0, pinnedIndex: -1, totalPx: items.length * (vp?.rowHeight ?? defaultRowHeight)};
  if (ctx.heights) {
    const isNarrow = Boolean(vp?.isNarrow);
    return ctx.heights.virtualSlice(items, t => ctx.heights.heightOf(t, hasSecondLine(t), isNarrow), offsetTop, vp.scrollTop, vp.height, vp.overscan, ctx.keepKey);
  }
  const r = virtualRange(items.length, offsetTop, vp.scrollTop, vp.height, vp.rowHeight, vp.overscan);
  return {...r, pinnedIndex: -1, totalPx: items.length * (vp.rowHeight ?? defaultRowHeight)};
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
  return el("ul", {
    className: listClass, attrs: ariaLabel ? {"aria-label": ariaLabel} : {},
    data: {total: String(items.length), windowStart: String(range.start), windowEnd: String(range.end)},
  }, ...nodes);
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

function triageMembersBody(entry, loadState, ctx, label, cursorRef, vp, virtualize) {
  const {triage, members, statusGroups} = entry;
  const total = triage.partial ? members.length : Number(triage.member_count ?? members.length);
  const memberList = statusGroups.length
    ? el("div", {className: "triage-members"}, ...statusGroups.flatMap(group => {
      cursorRef.y += triageStatusHeadPx;
      const range = sliceFor(group.tickets, cursorRef.y, vp, virtualize, ctx);
      const list = rowListNode(group.tickets, range, ctx, cursorRef.row, "rows members", `${group.label} members of ${label}`);
      cursorRef.y += range.totalPx;
      cursorRef.row += group.tickets.length;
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
  cursorRef.y += triageItemPx;
  const block = disclosure({
    label, key, expanded: ctx.expanded.has(key), onToggle: (id, open) => ctx.onToggle(id, open, triage),
    extra: el("span", {className: "triage-meta"}, orchestratorBadge(triage, Boolean(ctx.shared)),
      ...triageCountChips(triage, statusGroups), matchText ? el("span", {className: "triage-match", text: matchText}) : null),
    content: () => triageMembersBody(entry, loadState, ctx, label, cursorRef, vp, virtualize),
  });
  if (ctx.onOpenTriage && block.childNodes?.[0]) {
    const openBtn = button("›", event => { event.stopPropagation(); ctx.onOpenTriage(triage, event.currentTarget); }, {
      className: "icon triage-open-btn", attrs: {"aria-label": `Open Triage ${stripBidi(triage.key || triage.name)}`}, data: {key: `triage-open:${scoped}`},
    });
    const [toggle, ...rest] = block.childNodes;
    block.replaceChildren(el("div", {className: "triage-head-wrap"}, toggle, openBtn), ...rest);
  }
  return el("li", {className: "triage"}, block);
}

function summaryBar(window, loadedTickets, ctx) {
  const {matched, scoped} = window.counts;
  const base = matched === scoped ? `${matched} tickets` : `${matched} of ${scoped} tickets match`;
  const text = `${base}${window.has_more ? ` · ${loadedTickets} loaded` : ""}`;
  if (ctx.shared) return el("div", {className: "summary-bar"}, note(text, "summary"));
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
      ctx.host?.can("new_ticket") ? button("New ticket…", () => ctx.onNewTicket?.(), {className: "primary"}) : null);
  }
  return el("div", {className: "ticket-empty"}, note("No ticket matches."), el("div", {className: "ticket-empty-actions"},
    ctx.onClearFilters ? button("Clear all", () => ctx.onClearFilters(), {className: "quiet-button", data: {key: "empty:clear"}}) : null,
    ctx.onShowClosed && !ctx.filters?.archived ? button("Show closed", () => ctx.onShowClosed(), {className: "quiet-button", data: {key: "empty:closed"}}) : null));
}

function heldBar(ctx) {
  if (!ctx.heldCount) return null;
  return el("div", {className: "held-bar", attrs: {role: "status"}},
    el("span", {text: ctx.heldCount === 1 ? "1 change" : `${ctx.heldCount} changes`}),
    button("Show", () => ctx.onShowHeld?.(), {className: "link", data: {key: "held:show"}}));
}

/** Estimate the rendered vertical height of one Triage item, including expanded member rows. */
export function estimateTriageHeight(entry, ctx, rowHeight = defaultRowHeight) {
  if (!ctx.expanded?.has(triageDisclosureKey(entry.triage))) return triageItemPx;
  const isNarrow = Boolean(ctx.viewport?.isNarrow);
  const body = entry.statusGroups.length
    ? entry.statusGroups.reduce((sum, group) => sum + triageStatusHeadPx + group.tickets.reduce(
      (s, t) => s + (ctx.heights ? ctx.heights.heightOf(t, hasSecondLine(t), isNarrow) : rowHeight), 0), 0)
    : triageControlPx;
  return triageItemPx + (entry.triage.purpose ? triageControlPx : 0) + (ctx.onTriage ? triageControlPx : 0) + body;
}

/** Patch already-mounted ticket row elements in place so focus and VoiceOver cursor never reset on live updates. */
export function patchRenderedRows(container, ticketsByKey, ctx) {
  let patched = 0;
  for (const li of container?.querySelectorAll?.("li") ?? []) {
    const key = li.dataset?.ticketKey;
    if (!key || !ticketsByKey.has(key)) continue;
    patchTicketRow(li, ticketsByKey.get(key), ctx);
    patched += 1;
  }
  return patched;
}

/** Build the shared ticket row context bundle for `MainPane`. */
export function buildSharedRowContext(pane, data, viewport, announce) {
  const {state} = pane.app, canSelect = pane.host.can("bulk_form");
  const arranged = arrange(data.tickets_page, state.filters.group, pane.triageLoads);
  const ordered = visibleOrder(arranged, state.expanded);
  const ctx = {
    ...pane.app.listContext(), shared: true, viewport, heights: pane.heights, host: pane.host, isDesktop: pane.host.available,
    announce, filters: state.filters, filtered: !isUnfilteredTickets(state.filters), rowFields: pane.currentRowFields(),
    selecting: canSelect && pane.selection.active, isSelected: t => pane.selection.has(t),
    keepKey: document.activeElement?.closest?.("[data-key]")?.dataset?.key ?? null,
    heldCount: pane.held.pendingCount, onShowHeld: () => pane.held.flush(),
    pastTriages: pane.pastTriages, app: pane.app, onPastRender: () => pane.render("passive"),
    onToggleSelect: t => paneToggleSelected(pane, t),
    onToggle: (key, open, triage) => { pane.app.toggle(key, open, triage); saveTicketsPlace(pane); },
    onRowClick: (t, node, ev) => routeRowClick(t, node, ev, {
      canSelect, selection: pane.selection, ordered, onSelect: (r, elNode) => pane.app.select(r, elNode),
      onSelectionChange: () => { pane.held.setReason("select", pane.selection.active); pane.render("passive"); },
    }),
    onNewTicket: () => paneOpenNewTicket(pane),
    onClearFilters: () => paneApplyFilter(pane, {...defaultFilters(), group: state.filters.group, order: state.filters.order}),
    onShowClosed: () => paneApplyFilter(pane, {...state.filters, surface: "archived", archived: true, status: "all"}),
    onOpenTriage: (triage, node) => pane.app.open({kind: "triage", project: triage.project_id, id: triage.id, title: `${triage.key} · ${triage.name}`, row: triage}, node),
  };
  return {ctx, ordered};
}

/** Commit an incoming ticket page update, applying safe in-place row patches immediately and holding structural changes while held. */
export function commitTicketUpdate(pane, nextPage, mode, listEl, announce) {
  if (mode === "passive" && pane.held.isHeld && pane.page?.kind === "tickets" && nextPage?.kind === "tickets") {
    const cls = classifyHeldUpdate(pane.page.data.tickets_page.units, nextPage.data.tickets_page.units, {isNarrow: pane.viewport().isNarrow, hasSubLine: hasSecondLine});
    if (cls.inPlace.size) patchRenderedRows(listEl, cls.inPlace, buildSharedRowContext(pane, pane.page.data, pane.viewport(), announce).ctx);
    if (cls.hasStructural) {
      if (pane.held.hold(nextPage, cls.waitingCount)) announce(cls.waitingCount === 1 ? "1 change waiting" : `${cls.waitingCount} changes waiting`);
      pane.render("passive");
      return;
    }
  }
  pane.page = nextPage;
  pane.render(mode);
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

/** Render accumulated ticket units as top-level Triages plus ungrouped status/Epic sections inside a `role="grid"`. */
export function ticketSections(page, ctx) {
  const window = page.tickets_page, scoped = {...ctx, facets: window.facets};
  const {triages, sections, loadedTickets} = arrange(window, scoped.group, scoped.triageLoads);
  const vp = scoped.viewport ? {rowHeight: defaultRowHeight, overscan: 10, threshold: virtualThreshold, ...scoped.viewport} : null;
  const totalVisible = triages.reduce((s, e) => s + (scoped.expanded?.has(triageDisclosureKey(e.triage)) ? e.members.length : 0), 0)
    + sections.reduce((s, sec) => s + sec.entries.length, 0);
  const virtualize = Boolean(vp && vp.height > 0 && totalVisible > vp.threshold);
  const blocks = buildSectionBlocks(triages, sections, window, scoped, vp, virtualize);
  if (!blocks.length) blocks.push(emptyState(window, scoped));
  const summary = summaryBar(window, loadedTickets, scoped);
  if (!scoped.shared) return [summary, ...blocks];
  const past = scoped.pastTriages && scoped.app ? renderPastTriages(scoped.pastTriages, {
    app: scoped.app, onRender: scoped.onPastRender, onOpenTriage: scoped.onOpenTriage, onFilterTriage: scoped.onTriage,
  }) : null;
  return [el("div", {className: "ticket-list-root", attrs: {role: "grid", "aria-label": "Tickets", "aria-rowcount": String(totalVisible)}},
    heldBar(scoped), summary, ...blocks, past)];
}
