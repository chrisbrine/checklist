/* The words, times, signs and folds that the Agents and the Activity page share. A state is always a shape, a word and a color together. */
import {el} from "./dom.js";
import {glyph} from "./glyphs.js";

const minute = 60_000, hour = 60 * minute, day = 24 * hour;

/** "review_ready" as a reader says it: "Review ready". */
export function words(name) {
  const text = String(name ?? "").replaceAll("_", " ").trim();
  return text.charAt(0).toUpperCase() + text.slice(1);
}

export const counted = (count, one, many = `${one}s`) => `${BigInt(count).toLocaleString()} ${BigInt(count) === 1n ? one : many}`;

const dayOf = time => new Date(time).setHours(0, 0, 0, 0);
const dated = (time, now, options) => new Date(time).toLocaleDateString(undefined, {...options, ...(new Date(time).getFullYear() === new Date(now).getFullYear() ? {} : {year: "numeric"})});

/** How long ago something was. A time that is no time gives null, and one that lies ahead is written out. */
export function ago(value, now = Date.now()) {
  const time = Date.parse(value ?? ""), past = now - time;
  if (Number.isNaN(time)) return null;
  if (past < -minute) return exactTime(value);
  if (past < minute) return "Just now";
  if (past < hour) return `${Math.floor(past / minute)} min ago`;
  if (past < day) return `${Math.floor(past / hour)} h ago`;
  if (past < 7 * day) return `${counted(Math.floor(past / day), "day")} ago`;
  return dated(time, now, {day: "numeric", month: "short"});
}

/** The day of a time, for the headings of a timeline. */
export function dayName(value, now = Date.now()) {
  const time = Date.parse(value), days = Math.round((dayOf(now) - dayOf(time)) / day);
  return days === 0 ? "Today" : days === 1 ? "Yesterday" : dated(time, now, {weekday: "long", day: "numeric", month: "long"});
}

/** The exact time where the reader is, with its zone. */
export function exactTime(value) {
  const time = Date.parse(value ?? "");
  return Number.isNaN(time) ? null : new Date(time).toLocaleString(undefined, {dateStyle: "full", timeStyle: "long"});
}

/** A time as one says it. `isClock` writes the time of the day, for a list that names the day above it. The full one is there for a pointer that rests on it. */
export function timeMark(value, isClock = false) {
  const exact = exactTime(value);
  return exact && el("time", {
    className: "when",
    text: isClock ? new Date(value).toLocaleTimeString(undefined, {timeStyle: "long"}) : ago(value),
    attrs: {datetime: value, title: exact},
    data: isClock ? {} : {relativeTime: "1"},
  });
}

/** The last time that the server saw a session. A pointer finds the exact time, and a screen reader hears what it is. */
export function contactMark(value) {
  const time = timeMark(value);
  time?.prepend(el("span", {className: "visually-hidden", text: "Last contact "}));
  return time;
}

/** Calls `draw` each minute, so that "5 min ago" stays true while nothing happens. Returns what ends it. */
export function everyMinute(draw) {
  const clock = setInterval(() => { if (!document.hidden) draw(); }, minute);
  clock.unref?.();
  return () => clearInterval(clock);
}

/** A sign with its word. `more` says what it means, for a pointer that rests on it. */
export function mark({sign, word, tone, more}) {
  return el("span", {className: `state ${tone ?? sign}`, attrs: {title: more}}, glyph(sign), el("span", {text: word}));
}

const quiet = {tone: "wait"}, trouble = {sign: "change"}, doubt = {sign: "stale"};
const deliveries = {
  saved: {...quiet, sign: "draft", word: "Saved for pickup", more: "It waits in Checklist until the agent picks it up."},
  queued: {...quiet, sign: "wait", word: "Queued", more: "It waits for this session to pick it up."},
  held: {...quiet, sign: "pause", word: "Held", more: "The computer of the agent holds it back for now."},
  relayed: {tone: "relayed", sign: "check", word: "Relayed", more: "It was handed to the agent’s app. The agent has not confirmed it."},
  acknowledged: {sign: "accept", word: "Acknowledged", more: "The agent confirmed that it has this note."},
  addressed: {sign: "accept", word: "Addressed", more: "The agent confirmed this note and dealt with it."},
  failed: {...trouble, word: "Failed", more: "It did not reach this session."},
  refused: {...trouble, word: "Refused", more: "The agent’s app did not take it."},
  expired: {...trouble, word: "Expired", more: "Its time ran out before the session took it."},
  fenced: {sign: "lock", tone: "out", word: "Fenced", more: "It belongs to an earlier connection of this session and cannot be delivered any more."},
  uncertain: {...doubt, word: "Uncertain", more: "Checklist cannot tell whether it arrived."},
};
const deliveryNames = {
  saved_for_pickup: "saved", pickup_pending: "saved", delivered: "relayed", received: "acknowledged", not_delivered_binding_stale: "failed", definitively_refused: "refused",
  quarantined: "fenced", delivery_uncertain: "uncertain", unknown: "uncertain",
};

/** What the server recorded about one copy of a note. Only a recorded time of the acknowledgment counts as one. */
export function deliveryOf({delivery_state: state, acknowledged_at: acknowledged}) {
  const name = deliveryNames[state] ?? state;
  if ((name === "acknowledged" || name === "addressed") && !acknowledged) return {...doubt, word: "Acknowledgment not recorded", more: "The server has no time for it."};
  return Object.hasOwn(deliveries, name) ? deliveries[name] : {...quiet, sign: "wait", word: words(state) || "Unknown"};
}

/** A part that a button opens and closes. The arrow keys do the same: right opens, left closes. Its id comes from `key`, so that an unchanged part stays the same. */
export function fold({key, name, isOpen, onToggle, content, level = null, className = ""}) {
  const id = `part-${encodeURIComponent(key)}`;
  const press = event => {
    const wish = {ArrowRight: "false", ArrowLeft: "true"}[event.key];
    if (wish !== event.currentTarget.getAttribute("aria-expanded")) return;
    event.preventDefault();
    onToggle();
  };
  const toggle = el("button", {className: "fold-press", attrs: {type: "button", "aria-expanded": String(isOpen), "aria-controls": id}, data: {key}, on: {click: () => onToggle(), keydown: press}},
    glyph("down"), ...[name].flat());
  const part = el("div", {className: "fold-part", attrs: {id, hidden: !isOpen}});
  if (isOpen) part.append(...[content()].flat(2).filter(Boolean));
  return el("div", {className: `fold ${className}`.trim()}, level ? el(`h${level}`, {}, toggle) : toggle, part);
}

/** The choice between all projects and one of them. */
export function projectPick(projects, chosen, onChoose) {
  const options = [["", "All projects"], ...projects.map(({id, name}) => [id, name])];
  return el("select", {className: "pick", attrs: {"aria-label": "Project"}, data: {key: "scope:project"}, on: {change: event => onChoose(event.currentTarget.value || null)}},
    ...options.map(([value, text]) => el("option", {text, attrs: {value, selected: value === (chosen ?? "")}})));
}

/** A switch with its name. */
export function toggle(key, name, isOn, onPress) {
  return el("button", {className: "quiet-button", attrs: {type: "button", role: "switch", "aria-checked": String(isOn)}, data: {key}, on: {click: onPress}},
    el("span", {text: name}), el("span", {className: "switch"}));
}

/** What went wrong with a read, in its place, and one press to try again. While it is tried, the button says so. */
export function failed(text, key, onRetry, isTrying = false) {
  return el("div", {className: "trouble"}, el("p", {text}), el("button", {text: isTrying ? "Retrying…" : "Retry", attrs: {type: "button"}, data: {key}, on: {click: onRetry}}));
}
