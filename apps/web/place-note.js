/* The note about the place of the Media review page: what a page tells the desktop app around it, and what the next page takes from it after a
 * dropped connection. It holds IDs, states, options and distances. The next page trusts none of it: a part that is no such thing is left out, and
 * without a round the note counts as none. Names and rows come from the server again. */
import {clockwise} from "./direction-groups.js";
import {isIdentifier} from "./routes.js";

/** The app keeps no longer note (`KeptPlace.limit` in the Mac app). */
export const noteBytes = 8_000;
/** The note names so many parts of the screen. When the first one left the list, the next one counts. */
export const anchorCount = 4;

const encoder = new TextEncoder();
const fits = text => typeof text === "string" && encoder.encode(text).byteLength <= noteBytes;
const identifier = value => (isIdentifier(value) ? value : null);

/** The place of the open round, or null when it is too long for a note. For the compass it names a take beside the current item, which can be gone later. */
export function noteOf({roundId, currentId, view, options, setAside, group, compass, pickedTakes, catalog}, anchors) {
  const text = JSON.stringify({round: roundId, item: currentId, view, options, setAside, group: group && {key: group.key, item: group.item},
    compass: view === "directions" ? compass?.rows.find(({id}) => id !== currentId)?.id ?? null : null, picks: Object.fromEntries(pickedTakes), groups: catalog.size, anchors});
  return fits(text) ? text : null;
}

/** An item of a list by its ID, or a direction of the compass, with its distance from the top of the window. */
function anchorIn({item, place, top}) {
  if (!Number.isFinite(top)) return null;
  if (clockwise.includes(place)) return {place, top};
  return isIdentifier(item) ? {item, top} : null;
}

/** The usable parts of a note, or null. The options are checked against the fields of the review type when its round is here. */
export function readNote(text) {
  let note = null;
  try { note = fits(text) ? JSON.parse(text) : null; } catch { return null; }
  if (!isIdentifier(note?.round)) return null;
  const {round, item, view, options, setAside, group, compass, picks, groups, anchors} = note;
  return {
    round, item: identifier(item), view, options, setAside: typeof setAside === "object" ? setAside : null,
    group: typeof group?.key === "string" && isIdentifier(group.item) ? {key: group.key, item: group.item} : null, compass: identifier(compass),
    picks: new Map(clockwise.filter(code => isIdentifier(picks?.[code])).map(code => [code, picks[code]])),
    groups: Number.isInteger(groups) ? groups : 0,
    anchors: (Array.isArray(anchors) ? anchors : []).slice(0, anchorCount).map(one => anchorIn(one ?? {})).filter(Boolean),
  };
}
