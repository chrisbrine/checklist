/* Which takes belong together, and where each one stands on the compass. */
import {scopedKey} from "./routes.js";

/** One group has one character and one action, as in the Mac app. */
export const directionFields = ["character", "animation_label"];
const needed = [...directionFields, "direction"];
/** The places of the compass from top left to bottom right. The middle belongs to the group. */
export const compassPlaces = ["NW", "N", "NE", "W", null, "E", "SW", "S", "SE"];
export const clockwise = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
export const directionNames = {
  N: "North", NE: "North-east", E: "East", SE: "South-east", S: "South", SW: "South-west", W: "West", NW: "North-west",
};
const byName = new Map(Object.entries(directionNames).flatMap(([code, name]) => [[code, code], [name.toUpperCase().replace("-", ""), code]]));

export const hasDirections = ({layout, fields}) => layout.loops && needed.every(id => fields.some(field => field.id === id));

export const factsOf = row => Object.fromEntries((row?.metadata ?? []).map(({field_id: id, value}) => [id, value]));

const words = value => {
  const text = String(value ?? "").replaceAll("_", " ").replace(/\s+/g, " ").trim();
  return text ? text[0].toUpperCase() + text.slice(1) : "";
};

/** The place that a direction names, in letters or in words. */
export const directionCode = value => byName.get(String(value ?? "").toUpperCase().replace(/[^A-Z]/g, "")) ?? null;

/** The group of a take: its key, its name, and the item that stands for it in a read. */
export function groupOf(row) {
  const [character, action] = directionFields.map(field => factsOf(row)[field]);
  if (character === undefined || action === undefined) return null;
  return {key: scopedKey(String(character), String(action)), title: `${words(character)} · ${words(action)}`, item: row.id};
}

const takeNumber = row => Number(/\d+/.exec(String(factsOf(row).take ?? ""))?.[0] ?? 0);

/** The takes of a group by direction, the newest first. Takes without a known direction stand apart, so that none is lost. */
export function compassOf(rows) {
  const places = new Map(), others = [];
  for (const row of rows) {
    const code = directionCode(factsOf(row).direction);
    if (code) places.set(code, [...(places.get(code) ?? []), row]);
    else others.push(row);
  }
  for (const takes of places.values()) takes.reverse().sort((a, b) => takeNumber(b) - takeNumber(a));
  return {places, others};
}
