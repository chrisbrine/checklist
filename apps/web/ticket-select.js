/* Multi-select state, bulk selection bar (desktop only), keyboard navigation and list interaction wiring (CL-864 T2: rows 23, 61, 63). */
import {button, el} from "./dom.js";
import {scopedKey, scopedParts} from "./routes.js";
import {checkFilterBudget} from "./ticket-filter.js";
import {bulkMaxTickets} from "./ticket-intents.js";
import {reportDesktopView, saveTicketsPlace} from "./ticket-views.js";

const byId = id => globalThis.document?.getElementById?.(id) ?? null;

export const maxBulkSelection = bulkMaxTickets;
export const bulkActions = Object.freeze([
  ["status", "Status…"], ["tags", "Tags…"], ["assignee", "Assignee…"],
  ["epic", "Epic…"], ["triage", "Triage…"], ["archive", "Archive…"],
]);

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

function selectionCountText(summary) {
  if (!summary.totalSelected) return "0 selected";
  const base = `${summary.totalSelected} selected`;
  if (summary.crossProject) return `${base} · ${summary.eligibleCount} in one project`;
  return summary.capped ? `${base} · first ${maxBulkSelection} eligible` : base;
}

/** Render the bulk selection bar that replaces the state pills while Select mode is on (desktop only). */
export function renderSelectionBar(selection, orderedTickets, {projectId = null, host, onAction, onChange}) {
  const summary = selection.eligible(projectId);
  const canSubmit = summary.eligibleCount > 0 && Boolean(summary.projectId);
  const fire = change => {
    if (!canSubmit) return;
    if (onAction) onAction(change, summary);
    else void host?.ask?.("bulk_form", {project_id: summary.projectId, task_ids: summary.ids, change}).catch(() => {});
  };
  return el("div", {className: "bulk-bar", attrs: {role: "toolbar", "aria-label": "Bulk ticket actions"}},
    el("span", {className: "bulk-count", text: selectionCountText(summary)}),
    button("Select shown", () => { selection.selectShown(orderedTickets, projectId); onChange?.(); }, {className: "quiet-button", data: {key: "select:shown"}}),
    button("Clear", () => { selection.clear(); onChange?.(); }, {className: "quiet-button", attrs: {disabled: summary.totalSelected === 0}, data: {key: "select:clear"}}),
    el("div", {className: "bulk-actions"},
      ...bulkActions.map(([change, label]) => button(label, () => fire(change), {
        className: "bulk-action", attrs: {disabled: !canSubmit}, data: {key: `bulk:${change}`},
      }))),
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

/** Compute next/previous ticket in visible order (through open Triages and ordinary sections). */
export function adjacentTicket(ordered, currentKey, delta) {
  if (!ordered.length) return null;
  const keys = ordered.map(t => `ticket:${scopedKey(t.project_id, t.id)}`);
  const idx = currentKey ? keys.indexOf(currentKey) : -1;
  const nextIdx = idx < 0 ? (delta < 0 ? ordered.length - 1 : 0) : Math.max(0, Math.min(ordered.length - 1, idx + delta));
  return {ticket: ordered[nextIdx], key: keys[nextIdx], index: nextIdx};
}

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
  list?.addEventListener?.("focusin", () => held.setReason("focus", true));
  list?.addEventListener?.("focusout", e => { if (!list.contains(e.relatedTarget)) held.setReason("focus", false); });
  list?.addEventListener?.("touchstart", () => held.touchStart(), {passive: true});
  list?.addEventListener?.("touchend", () => held.touchEnd(), {passive: true});
  list?.addEventListener?.("touchcancel", () => held.touchEnd(), {passive: true});
  main?.addEventListener?.("click", e => {
    const empty = e.target === main || e.target === list || e.target.classList?.contains?.("ticket-list-root");
    if (shell?.dataset.view === "detail" && empty) pane.closeDetail();
  });
  window.addEventListener?.("keydown", e => dispatchPaneKeydown(pane, e));
  window.addEventListener?.("resize", () => {
    if (heights.syncEnvironment(list, pane.viewport().isNarrow) && pane.page?.kind === "tickets") pane.render("scroll");
  });
  offerHostCommands(pane);
}

function offerHostCommands(pane) {
  if (!pane.host?.available) return;
  const prev = globalThis.window?.__checklistPage;
  pane.host.offer({
    refresh: () => prev?.refresh?.(),
    move: delta => (pane.page?.kind === "tickets" ? pane.stepTicket(Math.sign(delta)) : prev?.move?.(delta)),
    select: id => prev?.select?.(id),
    find: () => byId("toolbar")?.querySelector?.('[data-key="filter:text"]')?.focus?.(),
    back: () => pane.closeDetail(),
    close: () => pane.closeDetail(),
    preview: () => { const k = document.activeElement?.closest?.("[data-key]")?.dataset?.key; const t = k && pane.findOrderedTicket(k); if (t) pane.previewTicket(t); },
  });
}

function dispatchPaneKeydown(pane, event) {
  if (pane.page?.kind !== "tickets") return;
  const list = byId("list"), shell = byId("shell");
  const key = document.activeElement?.closest?.("[data-key]")?.dataset?.key ?? null;
  handleTicketKeydown(event, {
    inList: Boolean(list?.contains(document.activeElement)), focusedTicket: key ? pane.findOrderedTicket(key) : null,
    selection: pane.selection, canSelect: pane.host.can("bulk_form"), singleKeyShortcuts: pane.singleKeyShortcuts,
    modifier: pane.host.modifier, hasDetail: shell?.dataset.view === "detail", hasSearch: Boolean(pane.app.state.filters.text),
    closePopovers: () => { const open = pane.filterPop.isOpen || pane.viewPop.isOpen; pane.filterPop.close(); pane.viewPop.close(); return open; },
    onMove: delta => paneStepTicket(pane, delta),
    onToggleSelect: t => paneToggleSelected(pane, t),
    onExitSelect: () => { pane.selection.exit(); pane.held.setReason("select", false); pane.render("passive"); },
    onCloseDetail: () => paneCloseDetail(pane),
    onClearSearch: () => paneApplyFilter(pane, {...pane.app.state.filters, text: ""}),
    onFind: () => byId("toolbar")?.querySelector?.('[data-key="filter:text"]')?.focus?.(),
    onOpenFilter: () => paneOpenFilterPop(pane),
    onOpenView: () => pane.viewPop.open(),
    onToggleSelectMode: () => paneToggleSelectMode(pane),
    onPreview: t => { const n = list?.querySelector(`[data-key="ticket:${scopedKey(t.project_id, t.id)}"]`); if (n) void pane.app.select(t, n); },
  });
}

export function paneToggleSelected(pane, t) { pane.selection.toggle(t); pane.held.setReason("select", pane.selection.active); pane.render("passive"); }
export function paneToggleSelectMode(pane) { if (pane.selection.active) pane.selection.exit(); else pane.selection.enter(); pane.held.setReason("select", pane.selection.active); pane.render("passive"); }
export function paneCloseDetail(pane) {
  pane.app.detail.clear(); pane.app.state.selected = null;
  const s = byId("shell"); if (s) s.dataset.view = "list";
  if (pane.host?.can("deselect")) {
    const pid = pane.app.state.project;
    void pane.host.ask("deselect", pid ? {project_id: pid} : {}).catch(() => {});
  }
  saveTicketsPlace(pane);
  pane.render("passive");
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

export function paneStepTicket(pane, delta) {
  const active = document.activeElement?.closest?.("[data-key]")?.dataset?.key ?? pane.app.state.selected;
  const hit = adjacentTicket(pane.orderedTickets, active, delta);
  const btn = hit && byId("list")?.querySelector(`[data-key="${CSS.escape(hit.key)}"]`);
  if (btn) { btn.focus(); void pane.app.select(hit.ticket, btn); }
}

export function paneApplyFilter(pane, nextFilters) {
  const projectId = pane.app.state.surface === "project" ? pane.app.state.project : null;
  const check = checkFilterBudget(projectId, nextFilters);
  if (!check.ok) { pane.budgetError = check.message; pane.render("passive"); return; }
  pane.budgetError = null; pane.viewPop.activeViewId = null;
  reportDesktopView(pane, nextFilters);
  void pane.app.filter(nextFilters);
}
