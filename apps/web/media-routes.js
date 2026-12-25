/* The seven reads of the Media review page, and the limits of their addresses (docs/server/shared-ui-design.md, "Read contract"). */
import {base64url, projectPath, query, segment} from "./routes.js";

/** The JSON of a filter. Edge, gateway and server let 16,384 bytes of path and query through, and with this every next page fits too. */
export const filterBytes = 8_192;
const matchBytes = 2_048;
const encoder = new TextEncoder();
const rowLimit = "50";
/** One read asks for four examples. The page reads on until it has some to show. */
const exampleLimit = "4";

/** The settings of a list are too long for one address. */
export class TooManySettings extends Error {
  constructor() { super("Too many columns for this list. Remove one first."); }
}

const isEmpty = value => value === null || value === undefined || value === false || value === "" || (Array.isArray(value) && !value.length);

function packed(value, limit) {
  const bytes = encoder.encode(JSON.stringify(value));
  if (bytes.byteLength > limit) throw new TooManySettings();
  return base64url(bytes);
}

/** The closed filter record of a list, without the names that say nothing. Null for a list without any settings. */
export function encodeView(view) {
  const used = Object.fromEntries(Object.entries(view ?? {}).filter(([, value]) => !isEmpty(value)));
  return Object.keys(used).length ? packed(used, filterBytes) : null;
}

const media = (project, rest) => projectPath(project, `/media${rest}`);
const inRound = (project, round, rest = "") => media(project, `/rounds/${segment(round)}${rest}`);

export const mediaReads = {
  types: (project, cursor) => media(project, `/types${query({limit: rowLimit, cursor})}`),
  rounds: (project, {type = null, state = "live"}, cursor) => media(project, `/rounds${query({type_id: type, state, limit: rowLimit, cursor})}`),
  /** `part` continues one of the two lists of the header: {name: "directions" or "tickets", cursor}. */
  round: (project, round, part = null) => inRound(project, round, query(part ? {[part.name]: part.cursor} : {})),
  items: (project, round, view, cursor) => inRound(project, round, `/items${query({filter: encodeView(view), limit: rowLimit, cursor})}`),
  counts: (project, round, view, item) => inRound(project, round, `/counts${query({filter: encodeView(view), item_id: item})}`),
  item: (project, round, item) => inRound(project, round, `/items/${segment(item)}`),
  examples: (project, round, item, match, cursor) => inRound(project, round,
    `/items/${segment(item)}/examples${query({match: match?.length ? packed(match, matchBytes) : null, limit: exampleLimit, cursor})}`),
};
