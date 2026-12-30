/* Text-only DOM construction. User content is assigned with textContent and never parsed. */

let uniqueId = 0;
const listenerSlots = new WeakMap();

function bindSlot(node, slot, name, fn) {
  // The same handler may move from a fresh drawing to a retained control.
  fn.onBind?.(node);
  const current = slot.get(name);
  if (current) {
    current.fn = fn;
    return;
  }
  const entry = {fn, wrap: event => entry.fn(event)};
  slot.set(name, entry);
  node.addEventListener(name, entry.wrap);
}

export function attachListeners(node, on) {
  const entries = Object.entries(on ?? {}).filter(([, fn]) => typeof fn === "function");
  if (!entries.length) return;
  const slot = new Map();
  listenerSlots.set(node, slot);
  for (const [name, fn] of entries) bindSlot(node, slot, name, fn);
}

/** Update `el()`-registered listeners on a reused DOM node in place so stale closures are released. */
export function syncListeners(old, fresh) {
  const oldSlot = listenerSlots.get(old), freshSlot = listenerSlots.get(fresh);
  if (!oldSlot && !freshSlot) return;
  const target = oldSlot ?? new Map();
  if (!oldSlot) listenerSlots.set(old, target);
  for (const [name, entry] of [...target]) {
    if (freshSlot?.has(name)) continue;
    entry.fn = () => {};
    old.removeEventListener(name, entry.wrap);
    target.delete(name);
  }
  for (const [name, {fn}] of freshSlot ?? []) bindSlot(old, target, name, fn);
  if (!target.size) listenerSlots.delete(old);
}

function setAttributes(node, attrs) {
  for (const [name, value] of Object.entries(attrs)) {
    if (value === null || value === undefined || value === false) continue;
    node.setAttribute(name, value === true ? "" : String(value));
  }
}

export function el(tag, options = {}, ...children) {
  const node = document.createElement(tag);
  if (options.className) node.className = options.className;
  if (options.text !== undefined && options.text !== null) node.textContent = String(options.text);
  setAttributes(node, options.attrs ?? {});
  Object.assign(node.dataset, options.data ?? {});
  attachListeners(node, options.on);
  node.append(...children.filter(child => child !== null && child !== undefined && child !== false));
  return node;
}

export function button(text, onClick, options = {}) {
  return el("button", {...options, text, attrs: {type: "button", ...options.attrs}, on: {click: onClick}});
}

/** A status badge whose color is always paired with its text. */
export function badge(label, tone = "neutral") {
  return el("span", {className: "badge", text: label, data: {tone}});
}

/** A definition list of non-empty label/value pairs. */
export function facts(pairs) {
  const list = el("dl", {className: "facts"});
  for (const [label, value] of pairs) {
    if (value === null || value === undefined || value === "") continue;
    list.append(el("dt", {text: label}), el("dd", {text: value}));
  }
  return list;
}

export function heading(level, text, key) {
  return el(`h${level}`, {text, attrs: {tabindex: -1}, data: key ? {key} : {}});
}

export function note(text, className = "note") {
  return el("p", {className, text});
}

export function paragraphs(text, className = "prose") {
  return el("div", {className}, ...String(text).split(/\n{2,}/).map(part => el("p", {text: part})));
}

/** A button disclosure with aria-expanded and a controlled region. */
export function disclosure({label, key, expanded, onToggle, content, extra}) {
  const id = `region-${++uniqueId}`;
  const toggle = el("button", {
    className: "disclosure",
    attrs: {type: "button", "aria-expanded": expanded ? "true" : "false", "aria-controls": id},
    data: {key},
    on: {click: () => onToggle(key, !expanded)},
  }, el("span", {className: "chevron", attrs: {"aria-hidden": "true"}}), el("span", {text: label}), extra);
  const region = el("div", {className: "region", attrs: {id, hidden: !expanded}});
  if (expanded) region.append(...[content()].flat().filter(Boolean));
  return el("div", {className: "disclosure-group"}, toggle, region);
}

function scrollParent(node) {
  return node.closest(".pane") ?? document.scrollingElement;
}

/** Remember focus (by data-key) and scroll positions before a passive re-render. */
function capture(container) {
  const active = document.activeElement;
  const keyed = container.contains(active) ? active?.closest("[data-key]") : null;
  const keys = [...container.querySelectorAll("[data-key]")].map(node => node.dataset.key);
  return {
    key: keyed?.dataset.key ?? null,
    index: keyed ? keys.indexOf(keyed.dataset.key) : -1,
    pane: scrollParent(container).scrollTop,
    page: window.scrollY,
  };
}

/** Restore focus and scroll; announce when the focused row disappeared. */
function restore(container, saved, announce, scroll = false) {
  if (!scroll) {
    scrollParent(container).scrollTop = saved.pane;
    window.scrollTo({top: saved.page});
  }
  if (!saved.key) return;
  const rows = [...container.querySelectorAll("[data-key]")];
  const same = rows.find(node => node.dataset.key === saved.key);
  if (same) {
    same.focus({preventScroll: true});
    return;
  }
  if (scroll) return;
  const nearest = rows[Math.min(saved.index, rows.length - 1)] ?? container.querySelector("h2, h3");
  nearest?.focus({preventScroll: true});
  announce("The focused item is no longer listed. Focus moved to the nearest remaining item.");
}

/** Replace a container's content while keeping focus, scroll and selection by stable key. `placed()` runs in between. */
export function replace(container, nodes, {passive, announce, scroll = false, placed}) {
  const saved = passive ? capture(container) : null;
  container.replaceChildren(...nodes.filter(Boolean));
  placed?.();
  if (saved) restore(container, saved, announce, scroll);
}

export function released(node) {
  return node.dataset.released === "true";
}

/** Stop and blank one media element so no protected bytes stay painted or loading. */
export function blankMedia(node) {
  node.dataset.released = "true";
  if (typeof node.pause === "function") node.pause();
  node.removeAttribute("src");
  if (typeof node.load === "function") node.load();
}

/** Release every image, video and audio element under `root`. */
export function releaseMedia(root) {
  for (const node of root?.querySelectorAll?.("img, video, audio") ?? []) blankMedia(node);
}
