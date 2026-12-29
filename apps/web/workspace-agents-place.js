/* Draws a part of a page again without moving what the reader looks at. What did not change stays the same node: a text selection, the focus, an open menu and
 * a half written note survive a live update, while `el()`-registered listeners are synced in place so reused controls invoke the latest render's handlers. */
import {el, syncListeners} from "./dom.js";

const gone = "The focused item is no longer listed. Focus moved to the nearest remaining item.";
const keyOf = node => node.dataset?.key ?? node.dataset?.item ?? null;

function sameAttrs(a, b) {
  if (a.attributes instanceof Map) {
    if (a.className !== b.className || a.attributes.size !== b.attributes.size) return false;
    for (const [k, v] of a.attributes) if (b.attributes.get(k) !== v) return false;
    const ak = Object.keys(a.dataset), bk = Object.keys(b.dataset);
    return ak.length === bk.length && ak.every(k => a.dataset[k] === b.dataset[k]);
  }
  if (a.attributes.length !== b.attributes.length) return false;
  for (let i = 0; i < a.attributes.length; i += 1) {
    const {name, value} = a.attributes[i];
    if (b.getAttribute(name) !== value) return false;
  }
  return true;
}

function syncTextNode(old, fresh) {
  if ("nodeValue" in old && "nodeValue" in fresh) {
    if (old.nodeValue !== fresh.nodeValue) old.nodeValue = fresh.nodeValue;
  } else if (old.text !== fresh.text) {
    old.text = fresh.text;
  }
  return true;
}

const isEditable = node => node.tagName === "INPUT" || node.tagName === "TEXTAREA";

/** Whether `old` can stay in the place of `fresh`, avoiding deep isEqualNode and cloneNode(false) allocations. */
function settle(old, fresh) {
  if (old.nodeType === 3 && fresh.nodeType === 3) return syncTextNode(old, fresh);
  if (old.nodeType !== Node.ELEMENT_NODE || fresh.nodeType !== Node.ELEMENT_NODE) return false;
  if (old.tagName !== fresh.tagName || old.tagName === "SELECT" || !sameAttrs(old, fresh)) return false;
  syncListeners(old, fresh);
  patch(old, fresh);
  if (isEditable(old) && old.value !== fresh.value) old.value = fresh.value;
  return true;
}

function drop(node) {
  const next = node.nextSibling;
  node.remove();
  return next;
}

/** The part of `old` that `node` can be drawn into: by its key wherever it stands, and without a key only the one that stands here. */
const partnerOf = (node, known, at) => (keyOf(node) !== null ? known.get(keyOf(node)) : at && keyOf(at) === null ? at : null) ?? null;

function dropGone(old, fresh) {
  const keys = new Set([...fresh.childNodes].map(keyOf));
  for (const node of [...old.childNodes]) if (keyOf(node) !== null && !keys.has(keyOf(node))) node.remove();
}

/** Puts `node`, or its partner when that can stay, before `at`. Gives the place for the next one. */
function put(old, node, partner, at) {
  const stays = partner !== null && settle(partner, node), kept = stays ? partner : node;
  if (partner && !stays) partner.replaceWith(node);
  if (partner && at === partner) return kept.nextSibling;
  if (kept !== at) old.insertBefore(kept, at);
  return kept === at ? at.nextSibling : at;
}

/** Makes the parts of `old` like those of `fresh`. */
function patch(old, fresh) {
  dropGone(old, fresh);
  const known = new Map([...old.childNodes].map(node => [keyOf(node), node]));
  let at = old.firstChild;
  for (const node of [...fresh.childNodes]) {
    while (keyOf(node) !== null && at && keyOf(at) === null) at = drop(at);
    at = put(old, node, partnerOf(node, known, at), at);
  }
  while (at) at = drop(at);
}

/** The part that scrolls: the pane, or in the narrow layout the window. */
export function scrollerOf(node) {
  const pane = node.closest(".pane");
  return pane && ["auto", "scroll"].includes(getComputedStyle(pane).overflowY) ? pane : document.scrollingElement;
}

const placesIn = container => [...container.querySelectorAll("[data-item]")];

/** The items on the screen with their places, first the one that begins highest on it. At the very top nothing is held, so that what is new shows. */
function look(container) {
  const scroller = scrollerOf(container), keyed = document.activeElement?.closest?.("[data-key]");
  const start = scroller === document.scrollingElement ? 0 : scroller.getBoundingClientRect().top, away = ({top}) => (top >= start ? top - start : window.innerHeight + start - top);
  const seen = scroller.scrollTop <= 0 ? [] : placesIn(container).map(node => ({item: node.dataset.item, top: node.getBoundingClientRect().top, end: node.getBoundingClientRect().bottom}));
  return {scroller, focus: keyed && container.contains(keyed) ? keyed.dataset.key : null, keys: [...container.querySelectorAll("[data-key]")].map(node => node.dataset.key),
    anchors: seen.filter(({end, top}) => end > start && top < window.innerHeight).sort((a, b) => away(a) - away(b))};
}

function stay(container, {scroller, anchors}) {
  const now = new Map(placesIn(container).map(node => [node.dataset.item, node])), anchor = anchors.find(({item}) => now.has(item));
  if (anchor) scroller.scrollTop += now.get(anchor.item).getBoundingClientRect().top - anchor.top;
}

/** The focus stays with its item. When that is gone, it goes to the nearest one that is left, and else to a heading. */
function refocus(container, {focus, keys}, announce) {
  if (focus === null || document.activeElement?.closest?.("[data-key]")?.dataset.key === focus) return;
  const now = new Map([...container.querySelectorAll("[data-key]")].map(node => [node.dataset.key, node])), from = keys.indexOf(focus);
  const left = keys.map((key, at) => ({key, away: Math.abs(at - from) - (at > from ? 0.5 : 0)})).filter(({key}) => now.has(key)).sort((a, b) => a.away - b.away);
  const next = now.get(focus) ?? now.get(left[0]?.key) ?? container.querySelector("[tabindex='-1']") ?? container.closest(".pane")?.querySelector("[tabindex='-1']");
  next?.focus({preventScroll: true});
  if (!now.has(focus)) announce(gone);
}

/** Draws `nodes` in `container`. A `passive` drawing is one that the reader did not ask for. */
export function redraw(container, nodes, {isPassive, announce}) {
  const fresh = el("div", {}, ...nodes.flat(2));
  if (!isPassive) return container.replaceChildren(...fresh.childNodes);
  const before = look(container);
  patch(container, fresh);
  stay(container, before);
  return refocus(container, before, announce);
}
