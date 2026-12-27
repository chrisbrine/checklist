/* Test-only DOM stand-ins for the text-only renderers; never part of the web release inventory. */

/** Just enough of the DOM for the text-only renderers and the page wipe. */
export class FakeNode {
  childNodes = [];
  parentNode = null;
  dataset = {};
  attributes = new Map();
  classes = new Set();
  listeners = new Map();
  #value = "";
  nodeType = 1;
  text = "";
  hidden = false;
  scrollTop = 0;
  scrollHeight = 0;
  clientHeight = 0;
  style = {setProperty() {}};
  offsetHeight = 0;
  classList = {toggle: (name, on) => (on ? this.classes.add(name) : this.classes.delete(name))};
  constructor(tag) { this.tagName = tag.toUpperCase(); }
  get value() { return this.#value; }
  set value(value) { this.#value = String(value); }
  set className(value) { this.classes = new Set(String(value).split(/\s+/).filter(Boolean)); }
  get className() { return [...this.classes].join(" "); }
  get firstChild() { return this.childNodes[0] ?? null; }
  get nextSibling() { const list = this.parentNode?.childNodes; const at = list ? list.indexOf(this) : -1; return at >= 0 ? (list[at + 1] ?? null) : null; }
  get textContent() { return this.text + this.childNodes.map(node => node.textContent).join(""); }
  set textContent(value) { this.replaceChildren(); this.text = String(value); }
  get isConnected() { return true; }
  setAttribute(name, value) { this.attributes.set(name, value); }
  getAttribute(name) { return this.attributes.get(name) ?? null; }
  hasAttribute(name) { return this.attributes.has(name); }
  removeAttribute(name) { this.attributes.delete(name); }
  removeEventListener() {}
  addEventListener(type, listener) { this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]); }
  append(...nodes) {
    for (const raw of nodes) {
      const node = typeof raw === "string" || typeof raw === "number" ? Object.assign(new FakeNode("#text"), {nodeType: 3, text: String(raw)}) : raw;
      node.remove(); node.parentNode = this; this.childNodes.push(node);
    }
  }
  getBoundingClientRect() { return {top: 0, bottom: 0, left: 0, right: 0, width: 0, height: 0}; }
  insertBefore(node, before) {
    node.remove(); node.parentNode = this;
    const at = before ? this.childNodes.indexOf(before) : -1;
    if (at < 0) this.childNodes.push(node); else this.childNodes.splice(at, 0, node);
    return node;
  }
  replaceWith(node) { if (this.parentNode) { this.parentNode.insertBefore(node, this); this.remove(); } }
  cloneNode(deep = false) {
    const copy = new FakeNode(this.tagName.toLowerCase());
    copy.nodeType = this.nodeType; copy.classes = new Set(this.classes); copy.attributes = new Map(this.attributes); copy.dataset = {...this.dataset}; copy.text = this.text;
    if (deep) for (const child of this.childNodes) copy.append(child.cloneNode(true));
    return copy;
  }
  isEqualNode(other) {
    if (!other || other.nodeType !== this.nodeType || other.tagName !== this.tagName || other.text !== this.text || other.className !== this.className) return false;
    if (JSON.stringify(other.dataset) !== JSON.stringify(this.dataset) || other.attributes.size !== this.attributes.size) return false;
    for (const [k, v] of this.attributes) if (other.attributes.get(k) !== v) return false;
    return other.childNodes.length === this.childNodes.length && this.childNodes.every((c, i) => c.isEqualNode(other.childNodes[i]));
  }
  matches(selector) {
    if (this.nodeType !== 1) return false;
    const kv = /^\[data-(key|item)=["'](.*)["']\]$/.exec(selector);
    if (kv) return this.dataset[kv[1]] === kv[2];
    return selector.split(",").map(s => s.trim()).some(part => {
      if (part.startsWith(".")) return this.classes.has(part.slice(1));
      if (part === "[data-key]") return Boolean(this.dataset.key);
      if (part === "[data-item]") return Boolean(this.dataset.item);
      if (part === "[aria-current]") return this.attributes.has("aria-current");
      const av = /^\[([a-z-]+)=["'](.*)["']\]$/.exec(part);
      if (av) return this.attributes.get(av[1]) === av[2];
      return part.toUpperCase() === this.tagName;
    });
  }
  replaceChildren(...nodes) { for (const node of [...this.childNodes]) node.remove(); this.text = ""; this.append(...nodes); }
  remove() { this.parentNode?.childNodes.splice(this.parentNode.childNodes.indexOf(this), 1); this.parentNode = null; }
  focus() { globalThis.document.activeElement = this; }
  closest(selector) {
    for (let node = this; node; node = node.parentNode) if (node.matches(selector)) return node;
    return null;
  }
  contains(node) { return node === this || this.childNodes.some(child => child.contains(node)); }
  querySelectorAll(selector) {
    const all = this.childNodes.flatMap(node => [node, ...node.querySelectorAll("*")]);
    if (selector === "*") return all;
    if (!selector.startsWith("[") && !selector.includes(",") && selector.includes(" ")) {
      const [parent, child] = selector.split(" ").filter(Boolean);
      return all.filter(node => node.matches(child) && Boolean(node.parentNode?.closest(parent)));
    }
    return all.filter(node => node.matches(selector));
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
}

/** Install a document, window and CSS stand-in on `globalThis` before the page modules load. */
export function installDom() {
  const elements = new Map();
  globalThis.document = {
    activeElement: null, scrollingElement: {scrollTop: 0}, createElement: tag => new FakeNode(tag), createElementNS: (_space, tag) => new FakeNode(tag), documentElement: new FakeNode("html"), body: new FakeNode("body"),
    getElementById: id => elements.get(id) ?? elements.set(id, new FakeNode("div")).get(id),
    addEventListener() {}, removeEventListener() {},
  };
  globalThis.window = {matchMedia: () => ({matches: false}), requestAnimationFrame: run => run(), scrollTo() {}, scrollY: 0, innerHeight: 800, innerWidth: 1280};
  globalThis.CSS = {escape: value => value};
  globalThis.Node ??= {ELEMENT_NODE: 1};
  globalThis.IntersectionObserver ??= class { observe() {} disconnect() {} };
  globalThis.getComputedStyle ??= box => ({overflowY: (box?.scrollHeight ?? 0) > (box?.clientHeight ?? 0) ? "auto" : "visible", fontSize: "15px"});
}
