/* Multi-select state, bulk selection bar (desktop only), keyboard navigation and list interaction wiring (CL-864 T2: rows 23, 61, 63). */
import {bulkBarActions, bulkCountText, openBulkSheet} from "./bulk-bar.js";
import {selectTicketWindow} from "./ticket-window.js";
import {button, el} from "./dom.js";
import {scopedKey, scopedParts} from "./routes.js";
import {activeScrollBox} from "./row-heights.js";
import {checkFilterBudget} from "./ticket-filter.js";
import {TicketSelection, adjacentTicket, maxBulkSelection} from "./ticket-groups.js";
import {hasSecondLine} from "./ticket-row.js";
import {composeHostTextScale, handleViewportAnchorChange, rememberVisibleAnchor} from "./ticket-stability.js";
import {reportDesktopView, saveTicketsPlace} from "./ticket-views.js";

export {TicketSelection, adjacentTicket, maxBulkSelection};
const byId = id => globalThis.document?.getElementById?.(id) ?? null;

export const bulkActions = bulkBarActions.map(({change, label}) => [change, label]);

function recoveryAction(host, projectId, change, label) {
  if (!projectId || !host?.can("bulk_form")) return null;
  return button(label, () => void openBulkSheet(host, {projectId, change}).catch(() => {}), {
    className: "quiet-button", data: {key: "bulk:" + change},
  });
}

/** Render the bulk selection bar that replaces the state pills while Select mode is on (desktop only). */
export function renderSelectionBar(selection, orderedTickets, {projectId = null, host, onAction, onChange}) {
  const summary = selection.eligible(projectId);
  const canSubmit = summary.eligibleCount > 0 && Boolean(summary.projectId);
  const fire = change => {
    if (!canSubmit) return;
    if (onAction) onAction(change, summary);
    else void openBulkSheet(host, {projectId: summary.projectId, taskIds: summary.ids, change}).catch(() => {});
  };
  return el("div", {className: "bulk-bar", attrs: {role: "toolbar", "aria-label": "Bulk ticket actions"}},
    el("span", {className: "bulk-count", text: bulkCountText(summary)}),
    button("Select shown", () => { selection.selectShown(orderedTickets, projectId); onChange?.(); }, {className: "quiet-button", data: {key: "select:shown"}}),
    button("Clear", () => { selection.clear(); onChange?.(); }, {className: "quiet-button", attrs: {disabled: summary.totalSelected === 0}, data: {key: "select:clear"}}),
    el("div", {className: "bulk-actions"},
      ...bulkActions.map(([change, label]) => button(label, () => fire(change), {
        className: "bulk-action", attrs: {disabled: !canSubmit}, data: {key: `bulk:${change}`},
      })),
      recoveryAction(host, projectId, "undo", "Undo…"),
      recoveryAction(host, projectId, "recover", "Recover…")),
    button("✕", () => { selection.exit(); onChange?.(); }, {
      className: "icon bulk-close", attrs: {"aria-label": "Exit selection"}, data: {key: "select:exit"},
    }));
}

/** Route a row click: ⌘/Ctrl-click or ⇧-click enters Select mode on desktop; otherwise opens the ticket in one press. */
export function routeRowClick(ticket, trigger, event, {canSelect, selection, ordered, onSelect, onSelectionChange}) {
  if (!canSelect || (!event?.metaKey && !event?.ctrlKey && !event?.shiftKey && !selection.active)) return onSelect(ticket, trigger);
  if (event?.shiftKey) selection.selectRange(ticket, ordered);
  else selection.toggle(ticket);
  onSelectionChange?.();
}

const editableTags = new Set(["INPUT", "TEXTAREA", "SELECT"]);
const isEditable = target => editableTags.has(target?.tagName?.toUpperCase?.() ?? "") || Boolean(target?.isContentEditable);

let helpDialog = null;

/** Open the keyboard shortcut reference dialog (`?`). */
export function openKeysHelp(modifier = "⌘") {
  if (!globalThis.document?.body) return;
  if (!helpDialog) {
    const entries = [
      ["↑ / ↓", "Previous or next ticket in visible order"], ["Return", "Open the focused ticket"],
      ["Space", "Preview files, or mark row in Select mode"], ["Escape", "Close popover, Select, details, or search"],
      ["/", "Focus ticket search"], ["F / V / S", "Open Filter, open View, toggle Select"],
      ["⇧F10", "Open row actions menu"], [`${modifier}R`, "Refresh without cache"],
    ];
    const list = el("dl", {className: "keys"}, ...entries.flatMap(([k, d]) => [el("dt", {}, el("kbd", {text: k})), el("dd", {text: d})]));
    helpDialog = el("dialog", {className: "keys-help", attrs: {"aria-label": "Keyboard shortcuts"}},
      el("h2", {text: "Keyboard shortcuts"}), list, button("Close", () => helpDialog.close(), {className: "primary"}));
    document.body.append(helpDialog);
  }
  if (typeof helpDialog.showModal === "function" && !helpDialog.open) helpDialog.showModal();
}

function handleEscape(ctx) {
  if (ctx.closePopovers()) return true;
  if (ctx.selection?.active) { ctx.onExitSelect(); return true; }
  if (ctx.hasDetail) { ctx.onCloseDetail(); return true; }
  if (ctx.hasSearch) { ctx.onClearSearch(); return true; }
  return false;
}

function handleListNav(event, ctx) {
  if ((event.key === "ArrowDown" || event.key === "ArrowUp") && ctx.inList) {
    event.preventDefault();
    ctx.onMove(event.key === "ArrowDown" ? 1 : -1);
    return true;
  }
  if (event.key === " " && ctx.inList && ctx.focusedTicket) {
    event.preventDefault();
    if (ctx.selection?.active) ctx.onToggleSelect(ctx.focusedTicket);
    else ctx.onPreview(ctx.focusedTicket);
    return true;
  }
  return false;
}

function handleSingleKey(event, ctx) {
  if (!ctx.singleKeyShortcuts) return false;
  const k = event.key.toLowerCase();
  if (k === "f") { event.preventDefault(); ctx.onOpenFilter(); return true; }
  if (k === "v") { event.preventDefault(); ctx.onOpenView(); return true; }
  if (k === "s" && ctx.canSelect) { event.preventDefault(); ctx.onToggleSelectMode(); return true; }
  if (event.key === "?") { event.preventDefault(); openKeysHelp(ctx.modifier); return true; }
  return false;
}

/** Shared ticket list keyboard handler (rows 23, 27, 45, 61, 63). Returns true when handled. */
export function handleTicketKeydown(event, ctx) {
  if (event.metaKey || event.ctrlKey || event.altKey) return false;
  if (event.key === "Escape") return handleEscape(ctx);
  if (isEditable(event.target)) return false;
  if (handleListNav(event, ctx)) return true;
  if (event.key === "/") { event.preventDefault(); ctx.onFind(); return true; }
  return handleSingleKey(event, ctx);
}

/** Attach held-list pointer/focus/touch listeners, empty-space close, resize re-measurement and keyboard handling. */
export function wireTicketPane(pane) {
  if (typeof document === "undefined") return;
  const {held, heights} = pane;
  const list = byId("list"), main = byId("main"), shell = byId("shell");
  list?.addEventListener?.("pointerenter", () => held.setReason("pointer", true));
  list?.addEventListener?.("pointerleave", () => held.setReason("pointer", false));
  list?.addEventListener?.("focusin", e => {
    held.setReason("focus", true);
    const k = e.target?.closest?.("[data-key]")?.dataset?.key;
    if (k?.startsWith("ticket:")) { pane.activeRowKey = k; pane.lastFocusedTicketKey = k; }
  });
  list?.addEventListener?.("focusout", e => { if (!pane._preservingFocus && !list.contains(e.relatedTarget)) held.setReason("focus", false); });
  list?.addEventListener?.("touchstart", () => held.touchStart(), {passive: true});
  list?.addEventListener?.("touchend", () => held.touchEnd(), {passive: true});
  list?.addEventListener?.("touchcancel", () => held.touchEnd(), {passive: true});
  const cancelPlace = () => { pane.pendingPlaceRestore = null; };
  const trackScroll = () => rememberVisibleAnchor(pane, list, activeScrollBox(main));
  for (const ev of ["wheel", "touchmove", "pointerdown"]) { main?.addEventListener?.(ev, cancelPlace, {passive: true}); window.addEventListener?.(ev, cancelPlace, {passive: true}); }
  main?.addEventListener?.("scroll", trackScroll, {passive: true});
  window.addEventListener?.("scroll", trackScroll, {passive: true});
  main?.addEventListener?.("click", e => {
    const empty = e.target === main || e.target === list || e.target.classList?.contains?.("ticket-list-root");
    if (shell?.dataset.view === "detail" && empty) pane.closeDetail();
  });
  window.addEventListener?.("keydown", e => dispatchPaneKeydown(pane, e));
  const onResize = () => handleViewportAnchorChange(pane);
  window.addEventListener?.("resize", onResize);
  window.visualViewport?.addEventListener?.("resize", onResize);
  offerHostCommands(pane);
  queueMicrotask(() => offerHostCommands(pane));
}

/** Compose desktop host commands over any media-page registration so `find`, `back`, `close`, `preview`, `setTextScale` and `move` survive `main.js`. */
export function offerHostCommands(pane) {
  if (!pane.host?.available) return;
  const cur = globalThis.window?.__checklistPage;
  if (cur && !cur.find) pane._mediaPage = cur;
  const media = pane._mediaPage;
  pane.host.offer({
    refresh: () => media?.refresh?.(),
    move: delta => (pane.page?.kind === "tickets" ? openAdjacentTicket(pane, delta) : media?.move?.(delta)),
    select: value => {
      if (pane.host.can("view") && (typeof value === "object" || String(value).startsWith("{"))) {
        return selectTicketWindow(pane, value);
      }
      return pane.page?.kind === "tickets" ? paneSelectById(pane, String(value)) : media?.select?.(value);
    },
    find: () => (pane.page?.kind === "epics" ? byId("list")?.querySelector?.('[data-key="epics:search"]')
      : byId("toolbar")?.querySelector?.('[data-key="filter:text"]'))?.focus?.(),
    back: () => pane.app.detail?.canBack ? pane.app.detail.back() : pane.closeDetail(),
    close: () => pane.closeDetail(),
    preview: () => { const k = document.activeElement?.closest?.("[data-key]")?.dataset?.key ?? pane.activeRowKey; const t = k && pane.findOrderedTicket(k); if (t) panePreviewTicket(pane, t); },
  });
  const curPage = globalThis.window?.__checklistPage;
  if (curPage) globalThis.window.__checklistPage = composeHostTextScale(pane, media, curPage);
}

function canSelectTickets(pane) {
  const {project, projects, filters} = pane.app.state;
  return pane.host.can("bulk_form") && filters.surface !== "trash" && !projects.find(row => row.id === project)?.archived;
}

function dispatchPaneKeydown(pane, event) {
  if (pane.page?.kind !== "tickets") return;
  const list = byId("list"), shell = byId("shell");
  const key = document.activeElement?.closest?.("[data-key]")?.dataset?.key ?? null;
  handleTicketKeydown(event, {
    inList: Boolean(list?.contains(document.activeElement)), focusedTicket: key ? pane.findOrderedTicket(key) : null,
    selection: pane.selection, canSelect: canSelectTickets(pane), singleKeyShortcuts: pane.singleKeyShortcuts,
    modifier: pane.host.modifier, hasDetail: shell?.dataset.view === "detail", hasSearch: Boolean(pane.app.state.filters.text),
    closePopovers: () => { const open = pane.filterPop.isOpen || pane.viewPop.isOpen; pane.filterPop.close(); pane.viewPop.close(); return open; },
    onMove: delta => paneStepTicket(pane, delta),
    onToggleSelect: t => paneToggleSelected(pane, t),
    onExitSelect: () => { pane.selection.exit(); pane.held.setReason("select", false); pane.render("toolbar"); },
    onCloseDetail: () => paneCloseDetail(pane),
    onClearSearch: () => paneApplyFilter(pane, {...pane.app.state.filters, text: ""}),
    onFind: () => byId("toolbar")?.querySelector?.('[data-key="filter:text"]')?.focus?.(),
    onOpenFilter: () => paneOpenFilterPop(pane),
    onOpenView: () => pane.viewPop.open(),
    onToggleSelectMode: () => paneToggleSelectMode(pane),
    onPreview: t => panePreviewTicket(pane, t),
  });
}

export function paneToggleSelected(pane, t) { pane.selection.toggle(t); pane.held.setReason("select", pane.selection.active); pane.render("toolbar"); }
export function paneToggleSelectMode(pane) { if (pane.selection.active) pane.selection.exit(); else pane.selection.enter(); pane.held.setReason("select", pane.selection.active); pane.render("toolbar"); }

/** Apply flushed held-list update while preserving focus on the last focused ticket (never stranding focus on a heading). */
export function paneFlushHeld(pane, nextPage) {
  const wasShow = document.activeElement?.dataset?.key === "held:show";
  const wantKey = pane.lastFocusedTicketKey ?? pane.activeRowKey;
  pane.page = nextPage;
  pane.render("passive");
  if (!wasShow || !wantKey) return;
  const list = byId("list");
  const target = list?.querySelector(`[data-key="${CSS.escape(wantKey)}"]`) ?? list?.querySelector(".row.ticket");
  target?.focus?.({preventScroll: true});
}

/** Open the ticket's files preview safely once detail data loads (never throws on scoped JSON keys or null detail). */
function displaying(detail, ticket) {
  return detail?.view?.kind === "ticket" && detail.view.id === ticket.id
    && detail.data?.summary?.project_id === ticket.project_id;
}

export function panePreviewTicket(pane, ticket) {
  const key = `ticket:${scopedKey(ticket.project_id, ticket.id)}`;
  const node = byId("list")?.querySelector(`[data-key="${CSS.escape(key)}"]`) ?? {dataset: {key}};
  const detail = pane.app.detail;
  if (displaying(detail, ticket)) {
    detail.selectSegment?.("files");
    return;
  }
  const opening = pane.app.select(ticket, node);
  if (typeof detail?.selectSegment === "function") {
    Promise.resolve(opening).then(() => {
      if (displaying(pane.app.detail, ticket)) pane.app.detail.selectSegment("files");
    });
  }
}

export function paneSelectById(pane, id) {
  const ticket = pane.orderedTickets.find(t => t.id === id || t.key === id);
  if (!ticket) return;
  const key = `ticket:${scopedKey(ticket.project_id, ticket.id)}`;
  pane.activeRowKey = key;
  const node = byId("list")?.querySelector(`[data-key="${CSS.escape(key)}"]`) ?? {dataset: {key}};
  void pane.app.select(ticket, node);
}
export function paneCloseDetail(pane) {
  if (pane.app.detail.view && pane.app.detail.close) return pane.app.detail.close();
  pane.app.detail.clear(); pane.app.state.selected = null;
  const s = byId("shell"); if (s) s.dataset.view = "list";
  if (pane.host?.can("deselect")) {
    const pid = pane.app.state.project;
    void pane.host.ask("deselect", pid ? {project_id: pid} : {}).catch(() => {});
  }
  saveTicketsPlace(pane);
  pane.render("passive");
  const want = pane.lastFocusedTicketKey ?? pane.activeRowKey;
  if (want) byId("list")?.querySelector(`[data-key="${CSS.escape(want)}"]`)?.focus?.({preventScroll: true});
}
export function paneOpenNewTicket(pane) {
  const {project, filters} = pane.app.state;
  if (!project) return;
  const epicId = scopedParts(filters.epic)?.[1] || (filters.epic && filters.epic !== "none" ? filters.epic : "");
  void pane.host.ask("new_ticket", {project_id: project, ...(epicId ? {epic_id: epicId} : {})}).catch(() => {});
}

export function paneOpenFilterPop(pane) {
  if (pane.app.state.surface === "project" && pane.app.state.project) {
    const pid = pane.app.state.project;
    void pane.workers.load(pane.app, pid, null, () => pane.filterPop.refresh(pane.workers.stateFor(pid)));
  }
  pane.filterPop.open();
}

function mountRowForStep(pane, list, hit) {
  const box = activeScrollBox(byId("main")), vp = pane.viewport();
  const y = (box?.scrollHeight ?? 0) > 0
    ? Math.round((hit.index / Math.max(1, pane.orderedTickets.length)) * box.scrollHeight)
    : pane.heights.estimateOffset(pane.orderedTickets, hit.index, hasSecondLine, vp.isNarrow);
  if (box && typeof box.scrollTop === "number") box.scrollTop = Math.max(0, y - Math.floor((vp.height || 600) / 3));
  pane.render("scroll");
  return list.querySelector(`[data-key="${CSS.escape(hit.key)}"]`);
}

/** Desktop Move and detail chevrons open a ticket. Arrow keys in the list only move focus. */
export function openAdjacentTicket(pane, delta) {
  const active = pane.app.state.selected ?? pane.activeRowKey;
  const hit = adjacentTicket(pane.orderedTickets, active, Math.sign(delta));
  if (!hit || hit.key === pane.app.state.selected) return;
  pane.activeRowKey = pane.lastFocusedTicketKey = hit.key;
  const list = byId("list");
  const node = list?.querySelector(`[data-key="${CSS.escape(hit.key)}"]`) ?? (list && mountRowForStep(pane, list, hit));
  node?.scrollIntoView?.({block: "nearest"});
  return pane.app.select(hit.ticket, node ?? {dataset: {key: hit.key}});
}

export function paneStepTicket(pane, delta) {
  const list = byId("list");
  const active = document.activeElement?.closest?.("[data-key]")?.dataset?.key ?? pane.activeRowKey ?? pane.app.state.selected;
  const hit = adjacentTicket(pane.orderedTickets, active, delta);
  if (!hit) return;
  pane.activeRowKey = hit.key; pane.lastFocusedTicketKey = hit.key;
  const btn = list?.querySelector(`[data-key="${CSS.escape(hit.key)}"]`) ?? (list ? mountRowForStep(pane, list, hit) : null);
  if (!btn) return;
  for (const prev of list?.querySelectorAll?.('.row.ticket[tabindex="0"]') ?? []) prev.setAttribute("tabindex", "-1");
  btn.setAttribute("tabindex", "0");
  btn.focus();
  btn.scrollIntoView?.({block: "nearest"});
}

export function paneApplyFilter(pane, nextFilters) {
  clearTimeout(pane.filterPop.debounce.timer);
  const normalized = {...nextFilters, epic_id: nextFilters.epic === "none" || nextFilters.epic_id === "none" ? "none" : "", triage_id: nextFilters.triage === "none" || nextFilters.triage_id === "none" ? "none" : ""};
  const projectId = pane.app.state.surface === "project" ? pane.app.state.project : null;
  const check = checkFilterBudget(projectId, normalized);
  if (!check.ok) { pane.budgetError = check.message; pane.render("toolbar"); return; }
  pane.budgetError = null; reportDesktopView(pane, normalized); void pane.app.filter(normalized);
}
