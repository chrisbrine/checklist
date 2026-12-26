/* The note about the place of the Media review page: what a page tells the desktop app around it, and what the next page takes from it after a
 * dropped connection. It holds IDs, states, options and distances. The next page trusts none of it: a part that is no such thing is left out, and
 * without a round the note counts as none. Names and rows come from the server again. */
import {clockwise} from "./direction-groups.js";
import {filtersOf} from "./media-options.js";
import {isIdentifier} from "./routes.js";

/** The app keeps no longer note (`KeptPlace.limit` in the Mac app). */
export const noteBytes = 8_000;
/** The note names so many parts of the screen. When the first one left the list, the next one counts. */
export const anchorCount = 4;
/** Besides the current item so many takes stand for a direction group. */
const groupTakes = 2;

const encoder = new TextEncoder();
const fits = text => typeof text === "string" && encoder.encode(text).byteLength <= noteBytes;
const identifier = value => (isIdentifier(value) ? value : null);
const listOf = value => (Array.isArray(value) ? value : []);

/** A short stand-in for the key of a direction group, whose names can be as long as a text. It only tells the groups of one round apart. */
export function markOf(key) {
  if (typeof key !== "string") return null;
  let first = 0x811c9dc5, second = 0x41c6ce57;
  for (let at = 0; at < key.length; at += 1) {
    first = Math.imul(first ^ key.charCodeAt(at), 0x01000193);
    second = Math.imul(second ^ key.charCodeAt(at), 0x5bd1e995) ^ (first >>> 15);
  }
  return `${(first >>> 0).toString(36)}.${(second >>> 0).toString(36)}.${key.length}`;
}

/** The direction group that the owner chose, else the one of the compass, with some of its takes. */
function groupPart({view, group, compass, rows, currentId}) {
  const isCompass = view === "directions", shown = group ?? (isCompass ? compass?.group : null);
  if (!shown) return null;
  const takes = new Set([shown.item, ...((isCompass ? compass?.rows : rows) ?? []).map(({id}) => id)]);
  return {mark: markOf(shown.key), items: [...takes].filter(id => id !== currentId).slice(0, groupTakes), isChosen: Boolean(group)};
}

/** What a note that is too long gives up, the least first. An ID has at most 512 bytes, so the rest always fits: the round, the item, the filter,
 * the group and the screen. */
const lighter = [note => ({...note, picks: {}}), note => ({...note, options: {...note.options, columns: []}}), note => ({...note, options: filtersOf(note.options)})];

/** The place of the open round, never longer than the app allows. */
export function noteOf(rounds, anchors) {
  const {roundId, currentId, view, options, setAside, pickedTakes, catalog} = rounds;
  let note = {round: roundId, item: currentId, view, options, setAside: setAside && filtersOf(setAside), group: groupPart(rounds), picks: Object.fromEntries(pickedTakes), groups: catalog.size, anchors};
  for (const lighten of lighter) {
    if (fits(JSON.stringify(note))) break;
    note = lighten(note);
  }
  return JSON.stringify(note);
}

/** An item of a list by its ID, or a direction of the compass, with its distance from the top of the window. */
function anchorIn({item, place, top}) {
  if (!Number.isFinite(top)) return null;
  if (clockwise.includes(place)) return {place, top};
  return isIdentifier(item) ? {item, top} : null;
}

/** The key of a group has two names as JSON. The shortest has two empty ones, and the longest two texts of 65,536 characters with six signs for each. */
const keyLengths = {least: 7, most: 786_439};
/** Whether a text is a whole number between two others, written as JavaScript writes it. */
const isBetween = (text, least, most, base = 10) => {
  const number = Number.parseInt(text, base);
  return number >= least && number <= most && number.toString(base) === text;
};

/** Whether `markOf` can write such a mark. An invented one must not start a look through the whole round. */
function isMark(mark) {
  const parts = typeof mark === "string" ? mark.split(".") : [], [first, second, length] = parts;
  return parts.length === 3 && [first, second].every(hash => isBetween(hash, 0, 0xffffffff, 36)) && isBetween(length, keyLengths.least, keyLengths.most);
}

function groupIn(group) {
  if (!isMark(group?.mark)) return null;
  return {mark: group.mark, items: listOf(group.items).slice(0, groupTakes).filter(isIdentifier), isChosen: group.isChosen === true};
}

/** The usable parts of a note, or null. The options are checked against the fields of the review type when its round is here. */
export function readNote(text) {
  let note = null;
  try { note = fits(text) ? JSON.parse(text) : null; } catch { return null; }
  if (!isIdentifier(note?.round)) return null;
  const {round, item, view, options, setAside, group, picks, groups, anchors} = note;
  return {
    round, item: identifier(item), view, options, setAside: typeof setAside === "object" ? setAside : null, group: groupIn(group),
    picks: new Map(clockwise.filter(code => isIdentifier(picks?.[code])).map(code => [code, picks[code]])),
    groups: Number.isInteger(groups) ? groups : 0, anchors: listOf(anchors).slice(0, anchorCount).map(one => anchorIn(one ?? {})).filter(Boolean),
  };
}
