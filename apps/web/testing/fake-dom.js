/* Test-only DOM stand-ins for the text-only renderers; never part of the web release inventory. */

/** Just enough of the DOM for the text-only renderers and the page wipe. */
export class FakeNode {
  childNodes = [];
  parentNode = null;
  dataset = {};
  attributes = new Map();
  classes = new Set();
  listeners = new Map();
  text = "";
  hidden = false;
  style = {setProperty() {}};
  offsetHeight = 0;
  classList = {toggle: (name, on) => (on ? this.classes.add(name) : this.classes.delete(name))};
  constructor(tag) { this.tagName = tag.toUpperCase(); }
  set className(value) { this.classes = new Set(value.split(" ")); }
  get textContent() { return this.text + this.childNodes.map(node => node.textContent).join(""); }
  set textContent(value) { this.replaceChildren(); this.text = String(value); }
  get isConnected() { return true; }
  setAttribute(name, value) { this.attributes.set(name, value); }
  getAttribute(name) { return this.attributes.get(name) ?? null; }
  removeAttribute(name) { this.attributes.delete(name); }
  removeEventListener() {}
  addEventListener(type, listener) { this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]); }
  append(...nodes) { for (const node of nodes) { node.remove(); node.parentNode = this; this.childNodes.push(node); } }
  replaceChildren(...nodes) { for (const node of [...this.childNodes]) node.remove(); this.text = ""; this.append(...nodes); }
  remove() { this.parentNode?.childNodes.splice(this.parentNode.childNodes.indexOf(this), 1); this.parentNode = null; }
  focus() { globalThis.document.activeElement = this; }
  closest(selector) {
    if (selector === "[data-key]") {
      for (let node = this; node; node = node.parentNode) if (node.dataset.key) return node;
    }
    return null;
  }
  contains(node) { return node === this || this.childNodes.some(child => child.contains(node)); }
  querySelectorAll(selector) {
    const all = this.childNodes.flatMap(node => [node, ...node.querySelectorAll("*")]);
    const keyed = /^\[data-key="(.*)"\]$/.exec(selector)?.[1];
    if (selector === "*") return all;
    if (selector === "[data-key]") return all.filter(node => Boolean(node.dataset.key));
    if (keyed !== undefined) return all.filter(node => node.dataset.key === keyed);
    return all.filter(node => selector.toUpperCase().split(", ").includes(node.tagName));
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
}

/** Install a document, window and CSS stand-in on `globalThis` before the page modules load. */
export function installDom() {
  const elements = new Map();
  globalThis.document = {
    activeElement: null, scrollingElement: {scrollTop: 0}, createElement: tag => new FakeNode(tag), createElementNS: (_space, tag) => new FakeNode(tag), documentElement: new FakeNode("html"), body: new FakeNode("body"),
    getElementById: id => elements.get(id) ?? elements.set(id, new FakeNode("div")).get(id),
  };
  globalThis.window = {matchMedia: () => ({matches: false}), requestAnimationFrame: run => run(), scrollTo() {}, scrollY: 0};
  globalThis.CSS = {escape: value => value};
}
