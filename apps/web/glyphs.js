/* The drawn signs of the shared pages, and the one table of review states. A state is always a shape, a word and a color together. */
import {el} from "./dom.js";

const svgSpace = "http://www.w3.org/2000/svg";
const circle = (r, more = {}) => ["circle", {cx: 8, cy: 8, r, ...more}];
const path = (d, more = {}) => ["path", {d, ...more}];
const solid = {fill: "currentColor", stroke: "none"}, cut = {class: "cut"};

const shapes = {
  wait: [circle(5.6)],
  accept: [circle(6.6, solid), path("M5 8.3l2.1 2.1L11.2 6", cut)],
  change: [path("M8 1.6 14.4 8 8 14.4 1.6 8z", solid), path("M8 5v3.4M8 10.9v.1", cut)],
  look: [path("M1.4 8S3.8 3.6 8 3.6 14.6 8 14.6 8 12.2 12.4 8 12.4 1.4 8 1.4 8z"), circle(2, solid)],
  stale: [circle(5.8, {"stroke-dasharray": "2.6 2.4"}), path("M8 5.2v3.2M8 10.8v.1")],
  draft: [circle(5.8, {"stroke-dasharray": "2.6 2.4"})],
  out: [circle(5.8), path("M5.2 8h5.6")],
  advice: [path("M2 3.4h12v7.4H7.6L4.6 13.6v-2.8H2z"), path("M5 6.2h6M5 8.2h3.6")],
  down: [path("M3.5 6 8 10.5 12.5 6")],
  play: [path("M5 3.2v9.6L12.6 8z", {fill: "currentColor"})],
  pause: [path("M5.4 3.4v9.2M10.6 3.4v9.2", {"stroke-width": 2.2})],
  more: [path("M3.4 8h.1M8 8h.1M12.6 8h.1", {"stroke-width": 2.6})],
  search: [["circle", {cx: 6.8, cy: 6.8, r: 4.7}], path("m10.2 10.2 3.6 3.6")],
  add: [path("M8 2.6v10.8M2.6 8h10.8")],
  switch: [path("m4 6 4-4 4 4M4 10l4 4 4-4")],
  settings: [path("M2 5h4m3 0h5M2 11h6m3 0h3"), ["circle", {cx:7.5, cy:5, r:1.5}], ["circle", {cx:9.5, cy:11, r:1.5}]],
  filter: [path("M1.7 3.5h12.6M4 8h8M6.5 12.5h3")],
  view: [["rect", {x:2, y:2.5, width:12, height:11, rx:2}], path("M2 6h12M6 6v7.5")],
  select: [["rect", {x:2, y:2, width:12, height:12, rx:2}], path("m5 8 2 2 4-4")],
  triage: [path("M3 2v9a2 2 0 0 0 2 2h4M3 5h3M11 3v6M8 6h6")],
  menu: [path("M2.5 4.5h11M2.5 8h11M2.5 11.5h11")],
  lock: [["rect", {x: 3.4, y: 7, width: 9.2, height: 6.4, rx: 1.4}], path("M5.4 7V5a2.6 2.6 0 0 1 5.2 0v2")],
  refresh: [path("M13 8a5 5 0 1 1-1.5-3.6M13 2.4v2.9h-2.9")],
  list: [path("M2.6 4h.1M2.6 8h.1M2.6 12h.1M5.6 4h8M5.6 8h8M5.6 12h8")],
  bell: [path("M4 11V7.4a4 4 0 0 1 8 0V11l1.2 1.4H2.8zM6.8 14h2.4")],
  people: [["circle", {cx: 6, cy: 5.4, r: 2.4}], path("M1.8 13c.3-2.8 2-4.2 4.2-4.2s3.9 1.4 4.2 4.2M10.8 3.4a2.3 2.3 0 0 1 0 4.2M12 9.2c1.3.5 2.1 1.8 2.3 3.8")],
  overview: [["rect", {x: 2.4, y: 2.6, width: 4.8, height: 4.8, rx: 1}], ["rect", {x: 8.8, y: 2.6, width: 4.8, height: 4.8, rx: 1}], ["rect", {x: 2.4, y: 8.8, width: 11.2, height: 4.6, rx: 1}]],
  activity: [path("M2 8.4h2.8l1.9-4.4 2.6 8 1.9-3.6H14")],
  active: [circle(5.8), path("M8 2.2a5.8 5.8 0 0 0 0 11.6z", solid)],
  ready: [circle(5.8), circle(2.2, solid)],
  parked: [path("M5.6 3.6v8.8M10.4 3.6v8.8", {"stroke-width": 2.2})],
  check: [path("M3.4 8.4l2.8 2.8 6.4-6.6")],
};

/** Build one decorative 16x16 SVG glyph from shape tuples. */
export function buildSvgGlyph(parts) {
  const make = (tag, attrs) => {
    const node = document.createElementNS(svgSpace, tag);
    for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, String(value));
    return node;
  };
  const sign = make("svg", {class: "glyph", viewBox: "0 0 16 16", "aria-hidden": "true"});
  sign.append(...parts.map(([tag, attrs]) => make(tag, attrs)));
  return sign;
}

/** One sign, hidden from screen readers. The words beside it say the same. */
export const glyph = name => buildSvgGlyph(shapes[name]);

/** The six states of an item on the server, in the order of the filters. */
export const states = {
  pending: {word: "Waiting", sign: "wait", count: "pending"},
  accepted: {word: "Accepted", sign: "accept", count: "accepted"},
  changes_requested: {word: "Changes requested", sign: "change", count: "changes_requested"},
  needs_look: {word: "Needs look", sign: "look", count: "needs_look"},
  stale: {word: "Out of date", sign: "stale", count: "stale"},
  excluded: {word: "Excluded", sign: "out", count: "excluded"},
};

export const isWaiting = disposition => disposition === "pending" || disposition === "stale";

/** A state with its shape and word, and what belongs to it, such as the choice and the date. */
export function stateMark(disposition, more = "") {
  const {word, sign} = states[disposition];
  return el("span", {className: `state ${sign}`}, glyph(sign), el("span", {text: `${word}${more}`}));
}

/** What an agent suggests. Plum is for advice only, so that it cannot pass for a decision. */
export function adviceMark(text) {
  return el("span", {className: "state advice"}, glyph("advice"), el("span", {text}));
}

/** What a suggestion asks for, as a choice of the owner. */
export const choiceWord = disposition => ({accepted: "Accept", excluded: "Exclude"})[disposition] ?? states[disposition].word;

/** The nine ticket states with their shapes and color tokens (shared-tickets-design.md). Done stays gray on purpose. */
export const ticketStates = Object.freeze({
  active: {word: "Active", sign: "active", tone: "accept"},
  review: {word: "Review", sign: "look", tone: "look"},
  ready: {word: "Ready", sign: "ready", tone: "accept"},
  queued: {word: "Queued", sign: "wait", tone: "wait"},
  blocked: {word: "Blocked", sign: "change", tone: "change"},
  parked: {word: "Parked", sign: "parked", tone: "stale"},
  draft: {word: "Draft", sign: "draft", tone: "wait"},
  done: {word: "Done", sign: "accept", tone: "wait"},
  canceled: {word: "Canceled", sign: "out", tone: "out"},
});

/** Ticket state sign and word paired together for rows and detail fact lines. */
export function ticketStateMark(state, label = null) {
  const spec = ticketStates[state] ?? ticketStates.queued;
  return el("span", {className: `state ${spec.tone}`}, glyph(spec.sign), el("span", {text: label || spec.word}));
}
