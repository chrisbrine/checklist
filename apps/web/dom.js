/* Text-only DOM construction. User content is assigned with textContent and never parsed. */

let uniqueId = 0;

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
  for (const [name, listener] of Object.entries(options.on ?? {})) node.addEventListener(name, listener);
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

/** Replace a container's content while keeping focus, scroll and selection by stable key. */
export function replace(container, nodes, {passive, announce, scroll = false}) {
  const saved = passive ? capture(container) : null;
  container.replaceChildren(...nodes.filter(Boolean));
  if (saved) restore(container, saved, announce, scroll);
}

const shelfLimit = 64;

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

/** Page-memory thumbnails and icons: one reusable element per stable key and one passive load at a time. */
export class MediaShelf {
  #nodes = new Map();
  #waiting = [];
  #active = null;
  #onError;

  /** `onError()` runs after any refused or failed load, so the page can recheck its session. */
  constructor(onError = () => {}) {
    this.#onError = onError;
  }

  get size() { return this.#nodes.size; }

  /** A wrapper that shows the image at `src`, or `fallback()` when the load fails. */
  image(key, src, attrs, fallback) {
    const known = this.#nodes.get(key);
    if (known) return this.#revisit(key, known);
    const {className, ...rest} = attrs;
    const image = el("img", {className, attrs: {...rest, decoding: "async"}});
    image.addEventListener("load", () => this.#done(image));
    image.addEventListener("error", () => {
      this.#done(image);
      if (released(image)) return;
      image.replaceWith(fallback());
      this.#onError();
    });
    const slot = el("span", {className: "media-slot"}, image);
    this.#nodes.set(key, slot);
    this.#evict();
    this.#queue(image, src);
    return slot;
  }

  #revisit(key, slot) {
    this.#nodes.delete(key);
    this.#nodes.set(key, slot);
    const image = slot.querySelector("img[data-pending]");
    if (image) this.#queue(image, image.dataset.pending);
    return slot;
  }

  #queue(image, src) {
    image.dataset.pending = src;
    this.#waiting.push(image);
    queueMicrotask(() => this.#next());
  }

  #next() {
    while (!this.#active && this.#waiting.length) {
      const image = this.#waiting.shift();
      if (released(image) || !image.isConnected || !image.dataset.pending) continue;
      this.#active = image;
      image.setAttribute("src", image.dataset.pending);
      delete image.dataset.pending;
    }
  }

  #done(image) {
    if (this.#active !== image) return;
    this.#active = null;
    this.#next();
  }

  #evict() {
    for (const [key, slot] of this.#nodes) {
      if (this.#nodes.size <= shelfLimit) return;
      this.#drop(key, slot);
    }
  }

  #drop(key, slot) {
    releaseMedia(slot);
    this.#nodes.delete(key);
    for (const image of slot.querySelectorAll("img")) this.#done(image);
  }

  clear() {
    for (const [key, slot] of this.#nodes) this.#drop(key, slot);
    this.#waiting = [];
    this.#active = null;
  }
}
