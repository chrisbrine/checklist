/* The fields of the Needs You page. `redraw` gives a field that stays the text of the field with the same number in the fresh drawing. When a field comes or goes
 * before it, that is the text of another question. So these fields take their words only from here: from the draft, for their own question. */
import {el} from "./dom.js";

const settlers = new WeakMap();

/** Lets nobody but the reader and `settleFields` change what stands in a field. */
function guarded(node, settle) {
  const {get} = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(node), "value");
  Object.defineProperty(node, "value", {get: () => get.call(node), set() {}, configurable: true});
  settlers.set(node, settle);
  return node;
}

/** A field for a text. `read` gives the text that belongs there, also later. */
export function textField(tag, options, read) {
  const node = el(tag, options), {get, set} = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(node), "value");
  const settle = () => { if (get.call(node) !== read()) set.call(node, read()); };
  settle();
  return guarded(node, settle);
}

/** A circle or a box. It shows what was chosen, also when the page itself took the choice back. */
export function choiceField(options) {
  const node = el("input", options);
  return guarded(node, () => { node.checked = node.hasAttribute("checked"); });
}

export function settleField(node) { settlers.get(node)?.(); }

/** After each drawing. */
export function settleFields(root) { for (const node of root.querySelectorAll("textarea, input")) settleField(node); }
