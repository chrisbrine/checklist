/* Shared ticket list DOM stability helpers: live row-height probing, focused-node preservation,
 * deep place/anchor restoration across virtualized pages and scroller switches, and revision reconciliation (CL-864 T2). */
import {el} from "./dom.js";
import {scopedKey} from "./routes.js";
import {activeScrollBox, isDocBox, keepScroll} from "./row-heights.js";
import {findTicketIndex} from "./ticket-groups.js";

/** Scroll either `#main` or the document scroller to an absolute vertical offset. */
export function scrollBoxTo(box, top) {
  const y = Math.max(0, top);
  if (isDocBox(box) && typeof globalThis.window?.scrollTo === "function") globalThis.window.scrollTo({top: y});
  else if (typeof box?.scrollTop === "number") box.scrollTop = y;
}

/** Scroll either `#main` or the document scroller by a relative vertical delta. */
export function scrollBoxBy(box, delta) {
  if (!delta) return;
  if (isDocBox(box) && typeof globalThis.window?.scrollBy === "function") globalThis.window.scrollBy(0, delta);
  else if (typeof box?.scrollTop === "number") box.scrollTop = Math.max(0, box.scrollTop + delta);
}

const revOf = t => { try { return BigInt(String(t?.revision ?? "0")); } catch { return 0n; } };

/** Reconcile newer delta ticket revisions forward into a held pending page so Show/release can never roll back. */
export function reconcilePendingPage(pendingPage, deltaPage) {
  const newer = new Map();
  for (const u of deltaPage?.data?.tickets_page?.units ?? []) {
    if (u.kind === "ticket") newer.set(scopedKey(u.ticket.project_id, u.ticket.id), u.ticket);
  }
  const mergeUnits = units => units.map(u => {
    if (u.kind !== "ticket") return u;
    const hit = newer.get(scopedKey(u.ticket.project_id, u.ticket.id));
    return hit && revOf(hit) >= revOf(u.ticket) ? {...u, ticket: hit} : u;
  });
  const data = {...pendingPage.data, tickets_page: {...pendingPage.data.tickets_page, units: mergeUnits(pendingPage.data.tickets_page.units)}};
  const pageBuckets = (pendingPage.pageBuckets ?? [pendingPage.data]).map(b => ({...b, tickets_page: {...b.tickets_page, units: mergeUnits(b.tickets_page.units)}}));
  return {...pendingPage, data, pageBuckets};
}

function rowHeightChanged(probe, li, ticket, ctx, buildRow) {
  const before = li.getBoundingClientRect();
  if (!before || before.width <= 0 || before.height <= 0) return false;
  probe.style.width = `${before.width}px`;
  const sample = buildRow(ticket, ctx);
  probe.replaceChildren(sample);
  return Math.abs(sample.getBoundingClientRect().height - before.height) >= 0.5;
}

/** Measure mounted candidates at their live row width; defer any row whose rendered height changes (>= 0.5 px) behind Show. */
export function deferHeightChangingRows(listEl, cls, ctx, buildRow) {
  if (!cls.inPlace.size || typeof document?.createElement !== "function") return;
  const root = listEl?.querySelector?.(".ticket-list-root");
  if (!root || typeof root.getBoundingClientRect !== "function") return;
  const mounted = [...listEl.querySelectorAll(".ticket-item[data-ticket-key]:not(.pinned-offscreen)")]
    .filter(li => cls.inPlace.has(li.dataset.ticketKey));
  if (!mounted.length) return;
  const probe = el("ul", {className: "rows height-probe", attrs: {"aria-hidden": "true"}});
  root.append(probe);
  for (const li of mounted) {
    const key = li.dataset.ticketKey;
    if (rowHeightChanged(probe, li, cls.inPlace.get(key), ctx, buildRow)) {
      cls.inPlace.delete(key); cls.waitingCount += 1; cls.hasStructural = true;
    }
  }
  probe.remove();
}

function replaceDomNode(fresh, orig) {
  if (typeof fresh.replaceWith === "function") { fresh.replaceWith(orig); return; }
  const parent = fresh.parentNode, idx = parent?.childNodes?.indexOf(fresh) ?? -1;
  if (idx < 0) return;
  orig.remove?.();
  parent.childNodes[idx] = orig;
  orig.parentNode = parent;
  fresh.parentNode = null;
}

function syncFocusedBtn(saved, fresh) {
  const freshBtn = [...(fresh.querySelectorAll?.("button") ?? [])].find(b => b.dataset?.key === saved.btn.dataset?.key);
  if (!freshBtn) return;
  const ti = freshBtn.getAttribute?.("tabindex");
  if (ti !== null && ti !== undefined) saved.btn.setAttribute("tabindex", ti);
  if (saved.mode === "scroll") return;
  const label = freshBtn.getAttribute?.("aria-label"), cur = freshBtn.getAttribute?.("aria-current");
  if (label) saved.btn.setAttribute("aria-label", label);
  if (cur) saved.btn.setAttribute("aria-current", cur); else saved.btn.removeAttribute?.("aria-current");
  saved.btn.replaceChildren?.(...[...freshBtn.childNodes]);
}

/** Snapshot the live focused ticket row before `dom.js` `replace()` so its exact DOM node stays connected. */
export function captureFocusedRow(pane, listEl, mode) {
  const active = globalThis.document?.activeElement;
  let li = listEl?.contains?.(active) ? active : null;
  while (li && !li.dataset?.ticketKey) li = li.parentNode;
  pane._focusedRow = li && active !== li ? {li, btn: active, key: li.dataset.ticketKey, mode} : null;
  pane._preservingFocus = Boolean(pane._focusedRow);
}

function hasClass(node, name) { return Boolean(node?.classes?.has?.(name) || node?.classList?.contains?.(name)); }

function syncFocusedLi(saved, fresh) {
  const idx = fresh.getAttribute?.("aria-rowindex");
  if (idx !== null && idx !== undefined) saved.li.setAttribute("aria-rowindex", idx);
  saved.li.classList?.toggle?.("pinned-offscreen", hasClass(fresh, "pinned-offscreen"));
  saved.li.classList?.toggle?.("is-checked", hasClass(fresh, "is-checked"));
  syncFocusedBtn(saved, fresh);
  replaceDomNode(fresh, saved.li);
  saved.btn.focus?.({preventScroll: true});
}

/** Swap the newly built row for the original focused row element so `isConnected` and `activeElement` stay identical. */
export function reattachFocusedRow(pane, listEl) {
  const saved = pane._focusedRow;
  pane._focusedRow = null;
  if (!saved || !listEl) { pane._preservingFocus = false; return; }
  const fresh = [...(listEl.querySelectorAll?.("li") ?? [])].find(n => n.dataset?.ticketKey === saved.key);
  const sameCheck = Boolean(fresh?.querySelectorAll?.("input")?.length) === Boolean(saved.li.querySelectorAll?.("input")?.length);
  if (fresh && fresh !== saved.li && sameCheck) syncFocusedLi(saved, fresh);
  pane._preservingFocus = false;
}

/** Ensure the virtualized ticket grid always exposes one reachable `tabindex="0"` ticket entry. */
export function ensureGridTabStop(root) {
  const btns = [...(root.querySelectorAll?.("button") ?? [])].filter(b => b.dataset?.key?.startsWith("ticket:"));
  if (!btns.length || btns.some(b => b.getAttribute?.("tabindex") === "0")) return;
  const isPinned = b => { for (let n = b.parentNode; n; n = n.parentNode) if (n.classes?.has?.("pinned-offscreen") || n.classList?.contains?.("pinned-offscreen")) return true; return false; };
  (btns.find(b => !isPinned(b)) ?? btns[0]).setAttribute("tabindex", "0");
}

/** True when currently loaded pages contain the saved anchor ticket and enough scroll height (or no more pages remain). */
export function canRestorePlaceNow(pane, pending, box) {
  if (!pane.next && !pane.page?.data?.tickets_page?.has_more) return true;
  const first = pending.anchors?.find(a => a.item?.startsWith("ticket:"));
  const hasAnchor = !first || findTicketIndex(pane.orderedTickets, first.item.slice(7)) >= 0;
  const maxScroll = Math.max(0, (box.scrollHeight ?? 0) - (box.clientHeight ?? 0));
  return hasAnchor && (!pending.scrollTop || maxScroll >= pending.scrollTop - 4 || (box.scrollHeight ?? 0) === 0);
}

function findMountedRow(listEl, key) { return listEl.querySelector?.(`.ticket-item[data-ticket-key="${CSS.escape(key)}"]`) ?? null; }

function mountAnchorRow(pane, listEl, box, anchor, wantTop) {
  if (anchor.index < 0 || !pane.orderedTickets?.length) return null;
  const estTotal = Math.max(box.scrollHeight ?? 0, pane.orderedTickets.length * 50);
  scrollBoxTo(box, Math.round((anchor.index / pane.orderedTickets.length) * estTotal) - wantTop);
  pane.render("scroll");
  let node = findMountedRow(listEl, anchor.key);
  if (node) return node;
  const vis = listEl.querySelector?.(".ticket-item[aria-rowindex]:not(.pinned-offscreen)");
  const curIdx = vis ? Number(vis.getAttribute("aria-rowindex")) - 1 : -1;
  if (curIdx < 0) return null;
  scrollBoxBy(box, (anchor.index - curIdx) * Math.max(35, vis.getBoundingClientRect?.().height || 55));
  pane.render("scroll");
  return findMountedRow(listEl, anchor.key);
}

const boxTopOf = box => (!isDocBox(box) && typeof box?.getBoundingClientRect === "function" ? Math.max(0, box.getBoundingClientRect().top) : 0);

/** Scroll `box` to mount `anchor.key` (even across virtualized 1,500-row lists) and align its viewport top. */
export function snapTicketAnchor(pane, listEl, box, anchor) {
  if (!anchor?.key || !listEl || !box) return;
  const boxTop = boxTopOf(box), maxTop = Math.max(boxTop, (globalThis.window?.innerHeight || 900) - 80);
  const rawTop = anchor.offset !== undefined ? boxTop + anchor.offset : (anchor.top ?? boxTop);
  const wantTop = Math.max(boxTop, Math.min(rawTop, maxTop));
  for (let pass = 0; pass < 3; pass += 1) {
    const node = findMountedRow(listEl, anchor.key) ?? mountAnchorRow(pane, listEl, box, anchor, wantTop);
    if (!node) break;
    const delta = pane.heights.restoreAnchor(listEl, {key: anchor.key, top: wantTop}, box);
    if (Math.abs(delta) < 2) break;
    pane.render("scroll");
  }
}

/** Capture current visible ticket anchor & scroll box for scroller-switch preservation (180% text / zoom / resize). */
export function rememberVisibleAnchor(pane, listEl, box) {
  if (!pane || pane._restoringAnchor || pane.page?.kind !== "tickets") return;
  if (pane._lastScrollBox && box && box !== pane._lastScrollBox) return;
  const anchor = pane.heights?.captureAnchor?.(listEl, box);
  pane._lastScrollBox = box;
  if (anchor) {
    const offset = Math.max(0, anchor.top - boxTopOf(box));
    pane._lastAnchor = {...anchor, offset, index: findTicketIndex(pane.orderedTickets, anchor.key)};
  }
}

/** Restore the visible anchor ticket when resize, zoom, or setTextScale changes environment or switches scrollers. */
export function handleViewportAnchorChange(pane) {
  if (pane.page?.kind !== "tickets" || pane._restoringAnchor) return;
  const list = globalThis.document?.getElementById?.("list"), main = globalThis.document?.getElementById?.("main");
  const nextBox = activeScrollBox(main), switched = Boolean(pane._lastScrollBox && nextBox !== pane._lastScrollBox);
  const envChanged = pane.heights.syncEnvironment(list, pane.viewport().isNarrow);
  if (!switched && !envChanged) return;
  const anchor = pane._lastAnchor || pane.heights.captureAnchor(list, nextBox);
  pane._lastScrollBox = nextBox;
  pane._restoringAnchor = true;
  pane.render("scroll");
  if (anchor) snapTicketAnchor(pane, list, nextBox, anchor.index >= 0 ? anchor : {...anchor, index: findTicketIndex(pane.orderedTickets, anchor.key)});
  pane._restoringAnchor = false;
  rememberVisibleAnchor(pane, list, nextBox);
}

/** Wrap the host's `setTextScale` so anchor capture runs before `--text-scale` switches scrollers. */
export function composeHostTextScale(pane, media, curPage) {
  const origScale = media?.setTextScale ?? curPage.setTextScale;
  const setTextScale = value => {
    rememberVisibleAnchor(pane, globalThis.document?.getElementById?.("list"), activeScrollBox(globalThis.document?.getElementById?.("main")));
    const out = origScale ? origScale(value) : value;
    handleViewportAnchorChange(pane);
    return out;
  };
  return Object.freeze({...curPage, ...(media?.playAll ? {playAll: media.playAll} : {}), setTextScale});
}

/** Estimate the rendered vertical height of one Triage item, including expanded member rows. */
export function estimateTriageHeight(entry, ctx, triageDisclosureKey, hasSecondLine, rowHeight = 46) {
  if (!ctx.expanded?.has(triageDisclosureKey(entry.triage))) return 56;
  const isNarrow = Boolean(ctx.viewport?.isNarrow);
  const body = entry.statusGroups.length
    ? entry.statusGroups.reduce((sum, g) => sum + 32 + g.tickets.reduce(
      (s, t) => s + (ctx.heights ? ctx.heights.heightOf(t, hasSecondLine(t), isNarrow) : rowHeight), 0), 0)
    : 36;
  return 56 + (entry.triage.purpose ? 36 : 0) + (ctx.onTriage ? 36 : 0) + body;
}

/** Lay out each open Triage once, advancing the logical cursor even for groups with no mounted tickets. */
export function triageRanges(entry, expanded, cursor, slice) {
  cursor.y += 56;
  if (!expanded) return [];
  return entry.statusGroups.map(({tickets}) => {
    cursor.y += 32;
    const row = cursor.row, range = slice(tickets, cursor.y);
    cursor.y += range.totalPx;
    cursor.row += tickets.length;
    return {row, range};
  });
}

const spareTriages = new WeakMap();

function canReuseTriage(ctx, ranges) {
  return ctx.shared && ctx.app && !ctx.triageLoads?.size && typeof WeakRef === "function"
    && ranges.every(({range}) => range.start === range.end && range.pinnedIndex < 0);
}

/**
 * Reuse detached Triage blocks from the same immutable arrangement. Only empty virtual windows can
 * be reused. Never move a live node before focus and scroll are captured, or retain an old grid.
 */
export function triageShell(entry, ctx, label, expanded, ranges, build) {
  if (!canReuseTriage(ctx, ranges)) return build();
  const geometry = ranges.map(({range}) => `${range.topPx}/${range.bottomPx}`).join(",");
  const cached = spareTriages.get(entry);
  const matches = cached && cached.app === ctx.app && cached.label === label && cached.filtered === ctx.filtered
    && cached.expanded === expanded && cached.geometry === geometry;
  const spare = matches && cached.previous?.deref();
  const node = spare && spare.isConnected === false && !shiftedTriages.has(spare) ? spare : build();
  spareTriages.set(entry, {
    app: ctx.app, label, filtered: ctx.filtered, expanded, geometry,
    previous: matches ? cached.current : null, current: new WeakRef(node),
  });
  return node;
}

const mountedGrids = new WeakMap(), mountedRows = new WeakMap(), shiftedTriages = new WeakSet();

export function rememberRows(list, items, range) {
  mountedRows.set(list, {items, range});
  return list;
}

function gridState(ctx) {
  const {project, surface, tab} = ctx.app.state;
  return [ctx.app, ctx.arranged, project, surface, tab, ctx.filters, ctx.selected, ctx.selecting, ctx.activeRowKey,
    ctx.heights.signature, JSON.stringify(ctx.rowFields), JSON.stringify([...ctx.expanded])];
}

export function rememberGrid(root, ctx) {
  if (ctx.app && ctx.arranged && ctx.heights) mountedGrids.set(root, gridState(ctx));
  ensureGridTabStop(root);
}

function sameSlice(old, next) {
  return old.start === next.start && old.end === next.end && old.pinnedIndex === next.pinnedIndex
    && old.topPx === next.topPx && old.bottomPx === next.bottomPx;
}

function patchRowList({list, items, range, row}, ctx, makeList) {
  const parent = list.closest(".triage");
  if (parent) shiftedTriages.add(parent);
  list.replaceWith(makeList(items, range, ctx, row, list.className, list.getAttribute("aria-label")));
}

function canPatchGrid(root, ctx) {
  const previous = mountedGrids.get(root);
  return previous && !root.contains(document.activeElement) && !ctx.keepKey && !ctx.selecting
    && gridState(ctx).every((value, index) => value === previous[index]);
}

/** A scroll of the same grid may change a handful of windows. Read all offsets before moving any list. */
export function patchScrolledGrid(scroll, ctx, vp, slice, makeList) {
  const root = scroll?.list.querySelector(".ticket-list-root");
  if (!canPatchGrid(root, ctx)) return false;
  const top = scroll.list.getBoundingClientRect().top, changes = [];
  let row = 1;
  for (const list of root.querySelectorAll("ul[data-window-start]")) {
    const old = mountedRows.get(list);
    if (!old) return false;
    const range = slice(old.items, list.getBoundingClientRect().top - top, vp, true, ctx);
    if (!sameSlice(old.range, range)) changes.push({list, items: old.items, range, row});
    row += old.items.length;
  }
  if (row - 1 !== Number(root.getAttribute("aria-rowcount"))) return false;
  if (!changes.length) return true;
  keepScroll(scroll.list, scroll.box, () => {
    for (const change of changes) patchRowList(change, ctx, makeList);
  }, {scroll: true});
  for (const btn of root.querySelectorAll('.row.ticket[tabindex="0"]')) {
    if (btn.dataset.key !== ctx.activeRowKey) btn.setAttribute("tabindex", "-1");
  }
  ensureGridTabStop(root);
  return true;
}
