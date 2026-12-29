/* Shared ticket list DOM stability helpers: live row-height probing, focused-node preservation,
 * deep place/anchor restoration across virtualized pages and scroller switches, and incremental patching (CL-864 T2). */
import {el} from "./dom.js";
import {scopedKey} from "./routes.js";
import {activeScrollBox, isDocBox, keepScroll, nudgeScroll} from "./row-heights.js";
import {findTicketIndex} from "./ticket-groups.js";
import {invalidateLayoutCache} from "./web-helpers.js";

/** Scroll either `#main` or the document scroller to an absolute vertical offset. */
export function scrollBoxTo(box, top) {
  const y = Math.max(0, top);
  if (isDocBox(box) && typeof globalThis.window?.scrollTo === "function") globalThis.window.scrollTo({top: y});
  else if (typeof box?.scrollTop === "number") box.scrollTop = y;
}

const revOf = t => { try { return BigInt(String(t?.revision ?? "0")); } catch { return 0n; } };
const hasClass = (node, name) => Boolean(node?.classes?.has?.(name) || node?.classList?.contains?.(name));
const boxTopOf = box => (!isDocBox(box) && typeof box?.getBoundingClientRect === "function" ? Math.max(0, box.getBoundingClientRect().top) : 0);
const findMountedRow = (listEl, key) => listEl.querySelector?.(`.ticket-item[data-ticket-key="${CSS.escape(key)}"]`) ?? null;

function mergeUnitSlice(units, newer) {
  let changed = false;
  const next = units.map(u => {
    if (u.kind !== "ticket") return u;
    const hit = newer.get(scopedKey(u.ticket.project_id, u.ticket.id));
    if (!hit || hit === u.ticket || revOf(hit) < revOf(u.ticket)) return u;
    changed = true;
    return {...u, ticket: hit};
  });
  return changed ? next : units;
}

/** Reconcile newer delta ticket revisions forward into a held pending page with structural sharing. */
export function reconcilePendingPage(pendingPage, deltaPage) {
  const newer = new Map();
  for (const u of deltaPage?.data?.tickets_page?.units ?? []) if (u.kind === "ticket") newer.set(scopedKey(u.ticket.project_id, u.ticket.id), u.ticket);
  if (!newer.size) return pendingPage;
  const prevUnits = pendingPage.data.tickets_page.units, nextUnits = mergeUnitSlice(prevUnits, newer);
  let bucketChanged = false;
  const pageBuckets = (pendingPage.pageBuckets ?? [pendingPage.data]).map(b => {
    const u = mergeUnitSlice(b.tickets_page.units, newer);
    if (u === b.tickets_page.units) return b;
    bucketChanged = true;
    return {...b, tickets_page: {...b.tickets_page, units: u}};
  });
  if (nextUnits === prevUnits && !bucketChanged) return pendingPage;
  const data = nextUnits === prevUnits ? pendingPage.data : {...pendingPage.data, tickets_page: {...pendingPage.data.tickets_page, units: nextUnits}};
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
  const mounted = [...listEl.querySelectorAll(".ticket-item[data-ticket-key]:not(.pinned-offscreen)")].filter(li => cls.inPlace.has(li.dataset.ticketKey));
  if (!mounted.length) return;
  const probe = el("ul", {className: "rows height-probe", attrs: {"aria-hidden": "true"}});
  root.append(probe);
  for (const li of mounted) {
    const key = li.dataset.ticketKey;
    if (rowHeightChanged(probe, li, cls.inPlace.get(key), ctx, buildRow)) { cls.inPlace.delete(key); cls.waitingCount += 1; cls.hasStructural = true; }
  }
  probe.remove();
}

function replaceDomNode(fresh, orig) {
  if (typeof fresh.replaceWith === "function") return fresh.replaceWith(orig);
  const parent = fresh.parentNode, idx = parent?.childNodes?.indexOf(fresh) ?? -1;
  if (idx < 0) return;
  orig.remove?.(); parent.childNodes[idx] = orig; orig.parentNode = parent; fresh.parentNode = null;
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

function syncFocusedLi(saved, fresh) {
  const idx = fresh.getAttribute?.("aria-rowindex");
  if (idx !== null && idx !== undefined) saved.li.setAttribute("aria-rowindex", idx);
  saved.li.classList?.toggle?.("pinned-offscreen", hasClass(fresh, "pinned-offscreen"));
  saved.li.classList?.toggle?.("is-checked", hasClass(fresh, "is-checked"));
  syncFocusedBtn(saved, fresh); replaceDomNode(fresh, saved.li); saved.btn.focus?.({preventScroll: true});
}

/** Swap the newly built row for the original focused row element so `isConnected` and `activeElement` stay identical. */
export function reattachFocusedRow(pane, listEl) {
  const saved = pane._focusedRow; pane._focusedRow = null;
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
  const isPinned = b => { for (let n = b.parentNode; n; n = n.parentNode) if (hasClass(n, "pinned-offscreen")) return true; return false; };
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
  nudgeScroll(box, (anchor.index - curIdx) * Math.max(35, vis.getBoundingClientRect?.().height || 55));
  pane.render("scroll");
  return findMountedRow(listEl, anchor.key);
}

/** Scroll `box` to mount `anchor.key` (even across virtualized 1,500-row lists) and align its viewport top. */
export function snapTicketAnchor(pane, listEl, box, anchor) {
  if (!anchor?.key || !listEl || !box) return;
  const boxTop = boxTopOf(box), maxTop = Math.max(boxTop, (globalThis.window?.innerHeight || 900) - 80);
  const rawTop = anchor.offset !== undefined ? boxTop + anchor.offset : (anchor.top ?? boxTop);
  const wantTop = Math.max(boxTop, Math.min(rawTop, maxTop));
  for (let pass = 0; pass < 3; pass += 1) {
    const node = findMountedRow(listEl, anchor.key) ?? mountAnchorRow(pane, listEl, box, anchor, wantTop);
    if (!node) break;
    if (Math.abs(pane.heights.restoreAnchor(listEl, {key: anchor.key, top: wantTop}, box)) < 2) break;
    pane.render("scroll");
  }
}

/** Capture current visible ticket anchor & scroll box for scroller-switch preservation (180% text / zoom / resize). */
export function rememberVisibleAnchor(pane, listEl, box) {
  if (!pane || pane._restoringAnchor || pane.page?.kind !== "tickets") return;
  if (pane._lastScrollBox && box && box !== pane._lastScrollBox) return;
  const anchor = pane.heights?.captureAnchor?.(listEl, box);
  pane._lastScrollBox = box;
  if (anchor) pane._lastAnchor = {...anchor, offset: Math.max(0, anchor.top - boxTopOf(box)), index: findTicketIndex(pane.orderedTickets, anchor.key)};
}

/** Restore the visible anchor ticket when resize, zoom, or setTextScale changes environment or switches scrollers. */
export function handleViewportAnchorChange(pane) {
  if (pane.page?.kind !== "tickets" || pane._restoringAnchor) return;
  const list = globalThis.document?.getElementById?.("list"), main = globalThis.document?.getElementById?.("main");
  const nextBox = activeScrollBox(main), switched = Boolean(pane._lastScrollBox && nextBox !== pane._lastScrollBox);
  if (!switched && !pane.heights.syncEnvironment(list, pane.viewport().isNarrow)) return;
  const anchor = pane._lastAnchor || pane.heights.captureAnchor(list, nextBox);
  pane._lastScrollBox = nextBox; pane._restoringAnchor = true; pane.render("scroll");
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
    invalidateLayoutCache(); handleViewportAnchorChange(pane);
    return out;
  };
  return Object.freeze({...curPage, ...(media?.playAll ? {playAll: media.playAll} : {}), setTextScale});
}

export function estimateTriageHeight(entry, ctx, triageDisclosureKey, hasSecondLine, rowHeight = 46) {
  if (!ctx.expanded?.has(triageDisclosureKey(entry.triage))) return 56;
  const isNarrow = Boolean(ctx.viewport?.isNarrow);
  const body = entry.statusGroups.length
    ? entry.statusGroups.reduce((sum, g) => sum + 32 + g.tickets.reduce((s, t) => s + (ctx.heights ? ctx.heights.heightOf(t, hasSecondLine(t), isNarrow) : rowHeight), 0), 0)
    : 36;
  return 56 + (entry.triage.purpose ? 36 : 0) + (ctx.onTriage ? 36 : 0) + body;
}

export function triageRanges(entry, expanded, cursor, slice) {
  cursor.y += 56;
  if (!expanded) return [];
  return entry.statusGroups.map(({tickets}) => {
    cursor.y += 32;
    const row = cursor.row, range = slice(tickets, cursor.y);
    cursor.y += range.totalPx; cursor.row += tickets.length;
    return {row, range};
  });
}

const spareTriages = new WeakMap(), mountedGrids = new WeakMap(), mountedRows = new WeakMap(), shiftedTriages = new WeakSet();
const canReuseTriage = (ctx, ranges) => ctx.shared && ctx.app && !ctx.triageLoads?.size && typeof WeakRef === "function" && ranges.every(({range}) => range.start === range.end && range.pinnedIndex < 0);

export function triageShell(entry, ctx, label, expanded, ranges, build) {
  if (!canReuseTriage(ctx, ranges)) return build();
  const geometry = ranges.map(({range}) => `${range.topPx}/${range.bottomPx}`).join(","), cached = spareTriages.get(entry);
  const matches = cached && cached.app === ctx.app && cached.label === label && cached.filtered === ctx.filtered && cached.expanded === expanded && cached.geometry === geometry;
  const spare = matches && cached.previous?.deref();
  const node = spare && spare.isConnected === false && !shiftedTriages.has(spare) ? spare : build();
  spareTriages.set(entry, {app: ctx.app, label, filtered: ctx.filtered, expanded, geometry, previous: matches ? cached.current : null, current: new WeakRef(node)});
  return node;
}

export function rememberRows(list, items, range) { mountedRows.set(list, {items, range}); return list; }
const gridState = ctx => [ctx.app, ctx.arranged, ctx.app.state.project, ctx.app.state.surface, ctx.app.state.tab, ctx.filters, ctx.selected, ctx.selecting, ctx.activeRowKey, ctx.heights.signature, JSON.stringify(ctx.rowFields), JSON.stringify([...ctx.expanded])];
export function rememberGrid(root, ctx) { if (ctx.app && ctx.arranged && ctx.heights) mountedGrids.set(root, gridState(ctx)); ensureGridTabStop(root); }
const sameSlice = (old, next) => old.start === next.start && old.end === next.end && old.pinnedIndex === next.pinnedIndex && old.topPx === next.topPx && old.bottomPx === next.bottomPx;

function setSpacerHeight(node, px) {
  if (node.style?.setProperty) node.style.setProperty("height", `${px}px`);
  else if (node.style) node.style.height = `${px}px`;
  else node.setAttribute("style", `height:${px}px`);
}

function takeRow(existing, item, rowIdx, pinned, ctx, makeRow) {
  const key = scopedKey(item.project_id, item.id), li = existing.get(key) ?? makeRow(item, ctx, rowIdx);
  if (existing.has(key)) li.setAttribute("aria-rowindex", String(rowIdx));
  li.classList?.toggle?.("pinned-offscreen", pinned);
  if (pinned) ctx.heights?.unobserveNode?.(li); else ctx.heights?.observeNode?.(li);
  return li;
}

function indexListChildren(list) {
  const existing = new Map(); let topSp = null, botSp = null;
  for (const child of list.childNodes) {
    if (child.dataset?.ticketKey) existing.set(child.dataset.ticketKey, child);
    else if (child.dataset?.virtual === "top") topSp = child;
    else if (child.dataset?.virtual === "bottom") botSp = child;
  }
  return {existing, topSp, botSp};
}

const buildSpacer = (existing, edge, px, makeSpacer) => (px <= 0 ? null : existing ? (setSpacerHeight(existing, px), existing) : makeSpacer(edge, px));

function desiredRowNodes(existing, spacers, items, range, row, ctx, makeRow, makeSpacer) {
  const want = [];
  if (range.pinnedIndex >= 0 && range.pinnedIndex < range.start) want.push(takeRow(existing, items[range.pinnedIndex], row + range.pinnedIndex, true, ctx, makeRow));
  const topSp = buildSpacer(spacers.topSp, "top", range.topPx, makeSpacer);
  if (topSp) want.push(topSp);
  for (let idx = range.start; idx < range.end; idx += 1) want.push(takeRow(existing, items[idx], row + idx, false, ctx, makeRow));
  const botSp = buildSpacer(spacers.botSp, "bottom", range.bottomPx, makeSpacer);
  if (botSp) want.push(botSp);
  if (range.pinnedIndex >= range.end) want.push(takeRow(existing, items[range.pinnedIndex], row + range.pinnedIndex, true, ctx, makeRow));
  return {want, topSp, botSp};
}

function patchRowList({list, items, range, oldRange, row}, ctx, makeRow, makeSpacer) {
  const parent = list.closest?.(".triage");
  if (parent) shiftedTriages.add(parent);
  const {existing, topSp, botSp} = indexListChildren(list);
  const next = desiredRowNodes(existing, {topSp, botSp}, items, range, row, ctx, makeRow, makeSpacer), keep = new Set(next.want);
  for (const child of [...list.childNodes]) if (!keep.has(child)) { ctx.heights?.unobserveNode?.(child); child.remove(); }
  if (range.pinnedIndex >= 0 || oldRange.pinnedIndex >= 0) { next.topSp?.remove(); next.botSp?.remove(); }
  let cursor = list.firstChild;
  for (const node of next.want) { if (node === cursor) cursor = cursor.nextSibling; else list.insertBefore(node, cursor); }
  list.dataset.windowStart = String(range.start); list.dataset.windowEnd = String(range.end);
  rememberRows(list, items, range);
}

function hasNonTicketFocus(root) {
  const active = globalThis.document?.activeElement;
  if (!active || !root?.contains?.(active)) return false;
  for (let n = active; n && n !== root; n = n.parentNode) if (n.dataset?.ticketKey) return false;
  return true;
}

const canPatchGrid = (root, ctx) => { const prev = mountedGrids.get(root); return Boolean(prev && !ctx.selecting && !hasNonTicketFocus(root) && gridState(ctx).every((v, i) => v === prev[i])); };

function collectScrollChanges(root, top, vp, slice, ctx) {
  const lists = [...(root.querySelectorAll?.("ul") ?? [])].filter(ul => ul.dataset?.windowStart !== undefined);
  if (lists.length > 1 && !root.getBoundingClientRect().height) return null;
  const changes = []; let row = 1;
  for (const list of lists) {
    const old = mountedRows.get(list);
    if (!old) return null;
    const range = slice(old.items, list.getBoundingClientRect().top - top, vp, true, ctx);
    if (!sameSlice(old.range, range)) changes.push({list, items: old.items, range, oldRange: old.range, row});
    row += old.items.length;
  }
  return row - 1 === Number(root.getAttribute("aria-rowcount")) ? changes : null;
}

function resetInactiveTabStops(root, activeRowKey) {
  for (const btn of root.querySelectorAll?.("button") ?? []) {
    if (btn.dataset?.key?.startsWith("ticket:") && btn.getAttribute?.("tabindex") === "0" && btn.dataset.key !== activeRowKey) btn.setAttribute("tabindex", "-1");
  }
  ensureGridTabStop(root);
}

/** Patch only changed virtual row windows on scroll, keeping surviving and focused `<li>` rows connected. */
export function patchScrolledGrid(scroll, ctx, vp, slice, makeRow, makeSpacer) {
  const root = scroll?.list.querySelector(".ticket-list-root");
  if (!canPatchGrid(root, ctx)) return false;
  const changes = collectScrollChanges(root, scroll.list.getBoundingClientRect().top, vp, slice, ctx);
  if (!changes) return false;
  if (!changes.length) return true;
  keepScroll(scroll.list, scroll.box, () => { for (const c of changes) patchRowList(c, ctx, makeRow, makeSpacer); }, {scroll: true});
  resetInactiveTabStops(root, ctx.activeRowKey);
  return true;
}
