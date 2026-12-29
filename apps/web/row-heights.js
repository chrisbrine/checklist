/* Measured row heights, ResizeObserver anchor stability and held-list deferral for shared ticket lists (CL-864 T2). */
import {findTicketIndex, inArchiveGroup, ticketKey} from "./ticket-groups.js";
import {mainOverflowY, rootFontPx} from "./web-helpers.js";

export const estimateForms = Object.freeze(["wide-1", "wide-2", "narrow-1", "narrow-2", "narrow-3"]);
export const maxMeasuredRows = 2048;
const fineDefaults = Object.freeze({"wide-1": 35, "wide-2": 53, "narrow-1": 51, "narrow-2": 71, "narrow-3": 89});
const coarseDefaults = Object.freeze({"wide-1": 44, "wide-2": 53, "narrow-1": 51, "narrow-2": 71, "narrow-3": 89});
const wideCharPattern = /[\u3000-\u9FFF\uAC00-\uD7AF\uFF00-\uFFEF]/g;
const wideLatinPattern = /[MW@#%&]/g;

/** Estimate whether a title wraps onto two lines in narrow mode, accounting for wide CJK and uppercase glyphs. */
export function titleLineCount(title, isNarrow) {
  if (!isNarrow) return 1;
  const text = String(title ?? "");
  const wideCount = (text.match(wideCharPattern) ?? []).length;
  const wideLatin = (text.match(wideLatinPattern) ?? []).length * 0.5;
  return text.length + wideCount + wideLatin > 26 ? 2 : 1;
}

/** Pick one of the five row height forms from width class, title wrap and second line presence. */
export function rowFormFor(ticket, hasSecondLine, isNarrow) {
  if (!isNarrow) return hasSecondLine ? "wide-2" : "wide-1";
  if (hasSecondLine) return "narrow-3";
  return titleLineCount(ticket?.title, true) > 1 ? "narrow-2" : "narrow-1";
}

const isTouchHit = () => Boolean(globalThis.window?.matchMedia?.("(pointer: coarse), (max-width: 28.7rem)")?.matches);
const layoutSignature = isNarrow => `${isNarrow ? "n" : "w"}:${Math.round(rootFontPx() * 10)}:${isTouchHit() ? "c" : "f"}:${Math.round((globalThis.window?.devicePixelRatio ?? 1) * 100)}`;
const mk = (tag, cls, text = "") => { const n = document.createElement(tag); n.className = cls; if (text) n.textContent = text; return n; };

/** Active scroll element: `#main` when wide pane scrolls independently, else the document scroller. */
export function activeScrollBox(mainEl) {
  const ov = mainEl ? mainOverflowY(mainEl) : null;
  if (mainEl && (ov === "auto" || ov === "scroll")) return mainEl;
  return globalThis.document?.scrollingElement ?? globalThis.document?.documentElement ?? null;
}

export const isDocBox = box => box === globalThis.document?.documentElement || box === globalThis.document?.scrollingElement;

export function nudgeScroll(box, delta) {
  if (!box || !delta) return;
  if (isDocBox(box) && typeof globalThis.window?.scrollBy === "function") globalThis.window.scrollBy(0, delta);
  else if (typeof box.scrollTop === "number") box.scrollTop = Math.max(0, box.scrollTop + delta);
}

function restoreScrollPos(box, top, pageY) {
  if (typeof box.scrollTop === "number" && Math.abs(box.scrollTop - top) >= 1) box.scrollTop = top;
  const win = globalThis.window;
  if (isDocBox(box) && typeof win?.scrollTo === "function" && Math.abs((win.scrollY ?? 0) - pageY) >= 1) win.scrollTo({top: pageY});
}

/** Preserve scroll offset across DOM replacement (prevents WebKit from collapsing scrollHeight and snapping to 0). */
export function keepScroll(listEl, box, run, {scroll = false} = {}) {
  const top = box?.scrollTop ?? 0, pageY = globalThis.window?.scrollY ?? 0, minH = listEl?.offsetHeight ?? 0;
  if (listEl?.style && minH > 0) listEl.style.minHeight = `${minH}px`;
  try { run(); } finally { if (listEl?.style) listEl.style.minHeight = ""; }
  if (scroll && box) restoreScrollPos(box, top, pageY);
}

function buildSampleNode(form) {
  const isNarrow = form.startsWith("narrow"), hasTwoTitle = form === "narrow-2" || form === "narrow-3", hasSub = form === "wide-2" || form === "narrow-3";
  const li = mk("li", "ticket-item ticket-row-sample");
  li.setAttribute("aria-hidden", "true");
  const cell = mk("div", "row-cell"), row = mk("button", "row ticket");
  row.type = "button";
  row.append(mk("span", "row-key key", "CL-900"), mk("span", "title", hasTwoTitle
    ? "Design shared Tickets, Epics and Triages for both web and desktop clients with full layout"
    : "Design shared Tickets"), mk("span", "state-mark row-state", "Queued"), mk("span", "row-facts", "Painter · 20m"));
  if (hasSub) row.append(mk("span", "row-sub", isNarrow ? "Waits for CL-862 · Waiting: capture window" : "Waits for CL-862"));
  const more = mk("button", "row-more icon", "⋯");
  more.type = "button";
  cell.append(row, more);
  li.append(cell);
  return li;
}

const isPinnedNode = node => Boolean(node?.classes?.has?.("pinned-offscreen") || node?.classList?.contains?.("pinned-offscreen"));

/**
 * Per-ticket measured heights with bounded LRU storage, cached Float64Array prefix sums, and a persistent
 * ResizeObserver for anchor-preserving scroll correction. Never assigns a fixed CSS height to any row.
 */
export class RowHeightStore {
  #measured = new Map();
  #measuredVersion = 0;
  #sliceCache = new WeakMap();
  #samples = {...fineDefaults};
  #signature = null;
  #observer = null;
  #observed = new Set();
  #observeCtx = null;

  get signature() { return this.#signature; }
  get measuredCount() { return this.#measured.size; }
  estimates() { return {...this.#samples}; }

  /** Return measured height for `ticket` when known, else the live form estimate. */
  heightOf(ticket, hasSecondLine, isNarrow) {
    const known = this.#measured.get(ticketKey(ticket));
    if (known > 0) return known;
    return this.#samples[rowFormFor(ticket, hasSecondLine, isNarrow)] ?? this.#samples["wide-1"];
  }

  /** Record one measured height with bounded LRU eviction; returns delta from previous height. */
  record(key, heightPx, fallbackPx = null) {
    if (!Number.isFinite(heightPx) || heightPx <= 0) return 0;
    const prev = this.#measured.get(key), base = prev ?? fallbackPx ?? heightPx;
    this.#measured.delete(key);
    this.#measured.set(key, heightPx);
    while (this.#measured.size > maxMeasuredRows) this.#measured.delete(this.#measured.keys().next().value);
    if (prev !== heightPx) this.#measuredVersion += 1;
    return heightPx - base;
  }

  /** Re-measure the five sample forms when width class, text scale, zoom or pointer type changes. */
  syncEnvironment(container, isNarrow) {
    const sig = layoutSignature(isNarrow);
    if (sig === this.#signature) return false;
    this.#signature = sig;
    this.#measured.clear();
    this.#measuredVersion += 1;
    const defaults = isTouchHit() ? coarseDefaults : fineDefaults, scale = rootFontPx() / 15;
    this.#samples = Object.fromEntries(estimateForms.map(f => [f, Math.max(defaults[f], Math.round(defaults[f] * scale))]));
    if (container && typeof document?.createElement === "function") this.#measureSamples(container);
    return true;
  }

  #measureSamples(container) {
    const root = container.querySelector?.(".ticket-list-root");
    const probe = mk("ul", root ? "rows height-probe" : "rows"), wrap = root ? probe : mk("div", "ticket-list-root height-probe");
    wrap.setAttribute("aria-hidden", "true");
    const items = estimateForms.map(form => [form, buildSampleNode(form)]);
    for (const [, node] of items) probe.append(node);
    if (!root) wrap.append(probe);
    (root ?? container).append(wrap);
    for (const [form, node] of items) {
      const box = typeof node.getBoundingClientRect === "function" ? node.getBoundingClientRect() : null;
      if (box && box.height > 10) this.#samples[form] = box.height;
    }
    wrap.remove();
  }

  #prefixFor(items, getHeight, cacheKey) {
    if (cacheKey) {
      const hit = this.#sliceCache.get(items);
      if (hit && hit.key === cacheKey && hit.len === items.length && hit.ver === this.#measuredVersion && hit.sig === this.#signature) return hit;
    }
    const total = items.length, offsets = new Float64Array(total), heights = new Float64Array(total);
    let totalPx = 0;
    for (let i = 0; i < total; i += 1) {
      offsets[i] = totalPx;
      const h = getHeight(items[i]);
      heights[i] = h;
      totalPx += h;
    }
    const entry = {key: cacheKey, len: total, ver: this.#measuredVersion, sig: this.#signature, offsets, heights, totalPx};
    if (cacheKey) this.#sliceCache.set(items, entry);
    return entry;
  }

  /** Compute visible slice `[start, end)` and top/bottom spacers using measured/estimated heights. */
  virtualSlice(items, getHeight, offsetTop, scrollTop, viewportHeight, overscan = 10, keepKey = null, cacheKey = null) {
    const total = items.length;
    if (!viewportHeight || viewportHeight <= 0 || total <= 0) {
      return {start: 0, end: total, topPx: 0, bottomPx: 0, totalPx: 0, pinnedIndex: -1, virtualized: false};
    }
    const {offsets, heights, totalPx} = this.#prefixFor(items, getHeight, cacheKey);
    const relTop = Math.max(0, scrollTop - offsetTop), relBottom = scrollTop + viewportHeight - offsetTop;
    const margin = overscan * (this.#samples["wide-1"] || 35);
    if (relBottom < -margin) return {start: 0, end: 0, topPx: 0, bottomPx: totalPx, totalPx, pinnedIndex: findPinned(items, keepKey, 0, 0), virtualized: true};
    if (relTop > totalPx + margin) return {start: total, end: total, topPx: totalPx, bottomPx: 0, totalPx, pinnedIndex: findPinned(items, keepKey, total, total), virtualized: true};
    const start = Math.max(0, findIndexAt(offsets, heights, relTop) - overscan);
    const end = Math.min(total, findIndexAt(offsets, heights, relBottom) + 1 + overscan);
    const topPx = offsets[start] ?? 0, endPx = end < total ? offsets[end] : totalPx;
    return {start, end, topPx, bottomPx: Math.max(0, totalPx - endPx), totalPx, pinnedIndex: findPinned(items, keepKey, start, end), virtualized: true};
  }

  /** Capture current visible/focused anchor row top so height corrections above it adjust scroll in the same frame. */
  captureAnchor(container, scrollBox) {
    if (!container || typeof container.querySelectorAll !== "function") return null;
    const boxTop = !isDocBox(scrollBox) && typeof scrollBox?.getBoundingClientRect === "function" ? Math.max(0, scrollBox.getBoundingClientRect().top) : 0;
    const rows = [...container.querySelectorAll(".ticket-item[data-ticket-key]:not(.pinned-offscreen)")];
    const focused = document.activeElement?.closest?.(".ticket-item[data-ticket-key]:not(.pinned-offscreen)");
    const visible = rows.filter(n => { const r = n.getBoundingClientRect?.(); return r && r.top >= boxTop && r.top < (globalThis.window?.innerHeight || 900); });
    const anchor = focused && visible.includes(focused) ? focused : visible[0] ?? null;
    return anchor ? {key: anchor.dataset.ticketKey, top: anchor.getBoundingClientRect().top} : null;
  }

  /** Keep the captured anchor row at the exact same viewport top after a re-render in the same frame. */
  restoreAnchor(container, anchor, scrollBox) {
    if (!anchor || !container || !scrollBox) return 0;
    const node = container.querySelector?.(`.ticket-item[data-ticket-key="${CSS.escape(anchor.key)}"]`);
    const nowTop = node?.getBoundingClientRect?.()?.top;
    if (!Number.isFinite(nowTop)) return 0;
    const delta = nowTop - anchor.top;
    if (Math.abs(delta) >= 0.5) nudgeScroll(scrollBox, delta);
    return delta;
  }

  #handleResize(entries) {
    const ctx = this.#observeCtx;
    if (!ctx) return;
    const anchor = this.captureAnchor(ctx.container, ctx.scrollBox);
    let aboveDelta = 0, changed = false;
    for (const entry of entries) {
      const key = entry.target?.dataset?.ticketKey;
      if (!key) continue;
      const height = entry.borderBoxSize?.[0]?.blockSize ?? entry.contentRect?.height ?? 0;
      const delta = this.record(key, height);
      if (!delta) continue;
      changed = true;
      if (anchor && entry.target.getBoundingClientRect().top < anchor.top - 1) aboveDelta += delta;
    }
    nudgeScroll(ctx.scrollBox, aboveDelta);
    if (changed) ctx.onMeasure?.(aboveDelta);
  }

  observeNode(node) {
    if (!this.#observer || !node?.dataset?.ticketKey || isPinnedNode(node) || this.#observed.has(node)) return;
    this.#observed.add(node);
    this.#observer.observe(node);
  }

  unobserveNode(node) {
    if (!this.#observer || !node || !this.#observed.has(node)) return;
    this.#observed.delete(node);
    this.#observer.unobserve(node);
  }

  /** Incrementally sync the persistent ResizeObserver across mounted rows without recreating it on every scroll. */
  observe(container, scrollBox, onMeasure) {
    if (typeof ResizeObserver !== "function" || !container) { this.disconnect(); return; }
    if (!this.#observer || this.#observeCtx?.container !== container || this.#observeCtx?.scrollBox !== scrollBox) {
      this.disconnect();
      this.#observeCtx = {container, scrollBox, onMeasure};
      this.#observer = new ResizeObserver(entries => this.#handleResize(entries));
    } else {
      this.#observeCtx.onMeasure = onMeasure;
    }
    const next = new Set(container.querySelectorAll(".ticket-item[data-ticket-key]:not(.pinned-offscreen)"));
    for (const node of [...this.#observed]) if (!next.has(node)) this.unobserveNode(node);
    for (const node of next) this.observeNode(node);
  }

  /** Estimate vertical scroll offset of `targetIndex` within `items` (for arrow navigation to unmounted rows). */
  estimateOffset(items, targetIndex, hasSubLine, isNarrow) {
    let y = 0;
    for (let i = 0; i < Math.min(targetIndex, items.length); i += 1) y += this.heightOf(items[i], hasSubLine(items[i]), isNarrow);
    return y;
  }

  disconnect() { this.#observer?.disconnect(); this.#observer = null; this.#observed.clear(); this.#observeCtx = null; }
  clear() { this.#measured.clear(); this.#measuredVersion += 1; this.#signature = null; this.disconnect(); }
}

function findIndexAt(offsets, heights, targetY) {
  let lo = 0, hi = offsets.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (offsets[mid] + heights[mid] <= targetY) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

function findPinned(items, keepKey, start, end) {
  if (!keepKey) return -1;
  const idx = findTicketIndex(items, keepKey.slice(7));
  return idx >= 0 && (idx < start || idx >= end) ? idx : -1;
}

const sameSection = (prev, next, group) => prev.triage_id === next.triage_id
  && prev.status_category === next.status_category && inArchiveGroup(prev, group) === inArchiveGroup(next, group);

/** Classify incoming ticket units against current units while the list is held. */
export function classifyHeldUpdate(prevUnits, nextUnits, {isNarrow, hasSubLine, group}) {
  const prevTriages = prevUnits.filter(u => u.kind === "triage").map(u => u.triage);
  const nextTriages = nextUnits.filter(u => u.kind === "triage").map(u => u.triage);
  let waitingCount = JSON.stringify(prevTriages) === JSON.stringify(nextTriages) ? 0 : 1;
  const prevTickets = prevUnits.filter(u => u.kind === "ticket").map(u => u.ticket);
  const nextTickets = nextUnits.filter(u => u.kind === "ticket").map(u => u.ticket);
  const prevByKey = new Map(prevTickets.map((t, idx) => [ticketKey(t), {t, idx}]));
  const nextByKey = new Map(nextTickets.map((t, idx) => [ticketKey(t), {t, idx}]));
  const inPlace = new Map();
  for (const [key, {t: prev, idx: prevIdx}] of prevByKey) {
    const hit = nextByKey.get(key);
    if (!hit) { waitingCount += 1; continue; }
    const samePlace = hit.idx === prevIdx && sameSection(prev, hit.t, group);
    const sameForm = rowFormFor(prev, hasSubLine(prev), isNarrow) === rowFormFor(hit.t, hasSubLine(hit.t), isNarrow);
    if (!samePlace || !sameForm) { waitingCount += 1; continue; }
    if (prev !== hit.t && JSON.stringify(prev) !== JSON.stringify(hit.t)) inPlace.set(key, hit.t);
  }
  for (const key of nextByKey.keys()) if (!prevByKey.has(key)) waitingCount += 1;
  return {waitingCount, inPlace, hasStructural: waitingCount > 0};
}

/** Tracks hold conditions (pointer, focus, touch + 1 s cooldown, scroll, Select mode) and defers structural updates. */
export class HeldListController {
  #reasons = new Set(); #touchTimer = null; #scrollTimer = null;
  #pending = null; #pendingCount = 0; #announcedCount = 0; #onFlush = null;

  get isHeld() { return this.#reasons.size > 0; }
  get pendingCount() { return this.#pendingCount; }
  get hasPending() { return this.#pending !== null && this.#pendingCount > 0; }
  get pending() { return this.#pending; }

  setReason(reason, active) {
    if (active) this.#reasons.add(reason);
    else this.#reasons.delete(reason);
    if (!this.isHeld && this.hasPending) this.flush();
  }

  touchStart() { clearTimeout(this.#touchTimer); this.#reasons.add("touch"); }
  touchEnd() {
    this.#reasons.delete("touch"); this.#reasons.add("touchCooldown");
    clearTimeout(this.#touchTimer);
    this.#touchTimer = setTimeout(() => this.setReason("touchCooldown", false), 1000);
  }

  noteScroll() {
    this.#reasons.add("scroll"); clearTimeout(this.#scrollTimer);
    this.#scrollTimer = setTimeout(() => this.setReason("scroll", false), 180);
  }

  hold(payload, count) {
    this.#pending = payload; this.#pendingCount = Math.max(1, count);
    if (this.#pendingCount !== this.#announcedCount) { this.#announcedCount = this.#pendingCount; return true; }
    return false;
  }

  onFlush(handler) { this.#onFlush = handler; }

  flush() {
    if (!this.#pending) return null;
    const payload = this.#pending;
    this.dropPending();
    this.#onFlush?.(payload);
    return payload;
  }

  dropPending() { this.#pending = null; this.#pendingCount = 0; this.#announcedCount = 0; }
  clear() { clearTimeout(this.#touchTimer); clearTimeout(this.#scrollTimer); this.#reasons.clear(); this.dropPending(); }
}
