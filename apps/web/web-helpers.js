/* Shared lightweight browser utilities: UTF-8 sizing, bidi stripping, cached date formatters,
 * reusable 32x32 alpha probe canvas, stateful Wasm scope sync, desktop port bridge and media rules. */

export const textEncoder = new TextEncoder();
const bidiAndNull = /[\p{Bidi_Control}\0]/gu;

/** UTF-8 byte length of a string using one shared TextEncoder instance. */
export const utf8Bytes = text => textEncoder.encode(String(text ?? "")).byteLength;

/** Strip Unicode bidirectional control characters and NUL bytes from untrusted display text. */
export const stripBidi = text => (text == null ? "" : String(text).replace(bidiAndNull, ""));

/** Encode an ArrayBuffer or Uint8Array view as lowercase hexadecimal. */
export function hexDigest(buffer) {
  const bytes = buffer instanceof Uint8Array ? buffer : new Uint8Array(buffer);
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) out += bytes[i].toString(16).padStart(2, "0");
  return out;
}

const utcShortDateFmt = new Intl.DateTimeFormat("en-US", {month: "short", day: "numeric", year: "numeric", timeZone: "UTC"});
const localDateTimeFmt = new Intl.DateTimeFormat(undefined, {day: "numeric", month: "short", year: "numeric", hour: "numeric", minute: "2-digit"});
const localShortDateFmt = new Intl.DateTimeFormat(undefined, {day: "numeric", month: "short"});
const localClockFmt = new Intl.DateTimeFormat(undefined, {hour: "numeric", minute: "2-digit"});

function parsedDate(value) {
  if (!value) return null;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? null : date;
}

/** Format an ISO timestamp in UTC as "Dec 24, 2026" (reuses one Intl.DateTimeFormat). */
export function formatUtcDate(iso) {
  if (!iso || typeof iso !== "string") return null;
  const date = parsedDate(iso);
  return date ? utcShortDateFmt.format(date) : stripBidi(iso);
}

/** Format an ISO timestamp as a local date+time string using a hoisted formatter. */
export const formatLocalDateTime = value => { const d = parsedDate(value); return d ? localDateTimeFmt.format(d) : null; };

/** Format an ISO timestamp as a short local date ("24 Dec") using a hoisted formatter. */
export const formatLocalShortDate = value => { const d = parsedDate(value); return d ? localShortDateFmt.format(d) : null; };

/** Format an ISO timestamp as a local clock time using a hoisted formatter. */
export const formatLocalClock = value => { const d = parsedDate(value); return d ? localClockFmt.format(d) : null; };

/** Format an ISO timestamp with `toLocaleString()`, keeping invalid text plain. */
export function formatLocaleStamp(value, cleanInvalid = false) {
  if (!value) return null;
  const date = parsedDate(value);
  return date ? date.toLocaleString() : (cleanInvalid ? stripBidi(value) : String(value));
}

let alphaCanvas = null;
let alphaCtx = null;

/** Sample a loaded image onto one reused 32x32 offscreen canvas to detect transparent pixels. */
export function hasTransparentPixels(image) {
  if (!alphaCanvas) {
    alphaCanvas = typeof OffscreenCanvas === "function"
      ? new OffscreenCanvas(32, 32)
      : Object.assign(document.createElement("canvas"), {width: 32, height: 32});
    alphaCtx = alphaCanvas.getContext("2d", {willReadFrequently: true});
  }
  if (!alphaCtx) return false;
  alphaCtx.clearRect(0, 0, 32, 32);
  alphaCtx.drawImage(image, 0, 0, 32, 32);
  const {data} = alphaCtx.getImageData(0, 0, 32, 32);
  for (let i = 3; i < data.length; i += 4) if (data[i] < 250) return true;
  return false;
}

/** Zero and release the shared 32x32 alpha probe canvas on auth wipe. */
export function clearAlphaCanvas() {
  if (!alphaCanvas) return;
  try { alphaCtx?.clearRect(0, 0, alphaCanvas.width, alphaCanvas.height); } catch {}
  alphaCanvas.width = alphaCanvas.height = 0;
  alphaCanvas = alphaCtx = null;
}

const storedProjectsScopeJson = '{"use_stored_projects":true}';
const syncedByCore = new WeakMap();

function sameIds(a, b) {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) if (a[i] !== b[i]) return false;
  return true;
}

/** Synchronize `allowed_projects` into Wasm thread-local storage only when the list changes. */
export function syncAllowedProjects(core, ids) {
  if (typeof core?.setAllowedProjects !== "function") return false;
  if (sameIds(syncedByCore.get(core), ids)) return true;
  core.setAllowedProjects(JSON.stringify(ids));
  syncedByCore.set(core, ids.slice());
  return true;
}

/** Clear cached and Wasm-stored allowed projects (called on session wipe). */
export function clearSyncedProjects(core) {
  if (core) syncedByCore.delete(core);
  core?.clearAllowedProjects?.();
}

/** Encode a decoder scope object, substituting `use_stored_projects: true` when supported by Wasm. */
export function encodeScope(core, scope) {
  if (!scope || !Array.isArray(scope.allowed_projects) || !syncAllowedProjects(core, scope.allowed_projects)) {
    return JSON.stringify(scope);
  }
  const keys = Object.keys(scope);
  if (keys.length === 1) return storedProjectsScopeJson;
  const {allowed_projects: _drop, ...rest} = scope;
  return JSON.stringify({...rest, use_stored_projects: true});
}

/** Resolve a verified desktop host bridge object (`__checklistHost`) matching `contract`. */
export function resolveDesktopPort(scope = globalThis.window, contract = 1) {
  const port = scope?.__checklistHost ?? null;
  return port?.version === contract && typeof port.request === "function" ? port : null;
}

/** Capability set advertised by a resolved desktop host port. */
export function portCapabilities(port) {
  return new Set(port && Array.isArray(port.capabilities) ? port.capabilities : []);
}

export const isVideoFile = name => /\.(mp4|webm|mov|m4v|avi|mkv|mpe?g)$/i.test(name ?? "");
export const isImageFile = name => /\.(png|jpe?g|webp|gif|heic|heif|tiff?|bmp|avif)$/i.test(name ?? "");
export const isVisualFile = name => isVideoFile(name) || isImageFile(name);

/** Update relative `<time data-relative-time>` nodes in place on 60 s ticks without DOM rebuilds. */
export function updateRelativeTimes(roots, formatAgo, now = Date.now()) {
  for (const root of roots) {
    if (!root?.querySelectorAll) continue;
    for (const node of root.querySelectorAll("time")) {
      if (node.dataset?.relativeTime !== "1") continue;
      const next = formatAgo(node.getAttribute("datetime"), now);
      if (!next) continue;
      const last = node.lastChild;
      if (last && last.nodeType === 3) {
        if (last.nodeValue !== next) last.nodeValue = next;
      } else if (node.textContent !== next) {
        node.textContent = next;
      }
    }
  }
}

let fontCache = {px: null, width: null, inline: null};
let overflowCache = {box: null, width: null, ch: null, sh: null, value: null};

/** Invalidate cached root font size and #main overflow-y (on resize or text-scale change). */
export function invalidateLayoutCache() {
  fontCache = {px: null, width: null, inline: null};
  overflowCache = {box: null, width: null, ch: null, sh: null, value: null};
}

/** Cached computed root font size in px; avoids forced style recalcs on scroll. */
export function rootFontPx() {
  const width = globalThis.window?.innerWidth ?? 1280;
  const inline = globalThis.document?.documentElement?.style?.fontSize ?? "";
  if (fontCache.px !== null && fontCache.width === width && fontCache.inline === inline) return fontCache.px;
  const px = Number.parseFloat(globalThis.getComputedStyle?.(globalThis.document?.documentElement)?.fontSize) || 15;
  fontCache = {px, width, inline};
  return px;
}

/** Cached computed overflow-y for a scroll pane container. */
export function mainOverflowY(box) {
  if (!box) return null;
  const width = globalThis.window?.innerWidth ?? 1280, ch = box.clientHeight ?? 0, sh = box.scrollHeight ?? 0;
  if (overflowCache.box === box && overflowCache.width === width && overflowCache.ch === ch && overflowCache.sh === sh) {
    return overflowCache.value;
  }
  const value = globalThis.getComputedStyle?.(box)?.overflowY ?? null;
  overflowCache = {box, width, ch, sh, value};
  return value;
}

const scrollListeners = new Set();
let scrollBusWired = false, scrollBusRaf = null, scrollBusWin = null, scrollBusMain = null, scrollBusDispatch = null;

function wireScrollBus() {
  if (scrollBusWired || typeof globalThis.window === "undefined") return;
  scrollBusWired = true;
  scrollBusWin = globalThis.window;
  scrollBusMain = globalThis.document?.getElementById?.("main") ?? null;
  scrollBusDispatch = () => {
    if (scrollBusRaf !== null) return;
    const run = () => { scrollBusRaf = null; for (const cb of scrollListeners) cb(); };
    if (typeof scrollBusWin?.requestAnimationFrame === "function") scrollBusRaf = scrollBusWin.requestAnimationFrame(run);
    else run();
  };
  scrollBusWin.addEventListener?.("scroll", scrollBusDispatch, {passive: true});
  scrollBusMain?.addEventListener?.("scroll", scrollBusDispatch, {passive: true});
  scrollBusWin.addEventListener?.("resize", invalidateLayoutCache, {passive: true});
}

function unwireScrollBus() {
  if (!scrollBusWired) return;
  if (scrollBusRaf !== null) { scrollBusWin?.cancelAnimationFrame?.(scrollBusRaf); scrollBusRaf = null; }
  scrollBusWin?.removeEventListener?.("scroll", scrollBusDispatch);
  scrollBusMain?.removeEventListener?.("scroll", scrollBusDispatch);
  scrollBusWin?.removeEventListener?.("resize", invalidateLayoutCache);
  scrollBusWired = false; scrollBusWin = scrollBusMain = scrollBusDispatch = null;
}

/** Subscribe to the single rAF-coalesced scroll bus shared across pagination, virtual scroll and place keeping. */
export function onListScroll(cb) {
  wireScrollBus();
  scrollListeners.add(cb);
  return () => {
    scrollListeners.delete(cb);
    if (!scrollListeners.size) unwireScrollBus();
  };
}
