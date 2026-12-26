/* Test-only: a desktop app that closes the page and builds it again (CL-896). The new page has an empty storage and gets only what the old one told the app
 * about its place. */
import assert from "node:assert/strict";
import {crc32, deflateSync} from "node:zlib";
import {R, useRounds, wait} from "./round-page.js";

function png(width, height) {
  const part = (type, bytes) => {
    const body = Buffer.concat([Buffer.from(type), bytes]), size = Buffer.alloc(4), sum = Buffer.alloc(4);
    size.writeUInt32BE(bytes.length);
    sum.writeUInt32BE(crc32(body));
    return Buffer.concat([size, body, sum]);
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width);
  head.writeUInt32BE(height, 4);
  head.set([8, 0], 8);
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), part("IHDR", head), part("IDAT", deflateSync(Buffer.alloc((width + 1) * height, 90))), part("IEND", Buffer.alloc(0))]);
}
export let page, tab, state, bytes;
/** One page for all tests of a file. */
export const useReturns = () => useRounds(made => { ({page, tab, state, bytes} = made); }, () => ({"tall.png": png(200, 400), "wide.png": png(400, 200)}));

const shapes = ["tall.png", "wide.png", "sheet.png"];
export const can = ["strip", "place"];
/** Cards of three heights. Three pictures share the width of a card, so it gets its height only when they are there. */
export const look = (at, disposition = "pending", more = {}) => R.item(`i${at}`, {title: `Card ${String(at).padStart(3, "0")}`, disposition, candidates: 3,
  files: [1, 2, 3].map(candidate => R.file(shapes[at % 3], bytes(shapes[at % 3]), {id: `f${at}-${candidate}`, file: {candidate}})), ...more});
export const looks = (count = 24, more = {}) => R.round("looks", {title: "Looks", type: R.stillType, items: Array.from({length: count}, (_, at) => look(at, at % 4 ? "pending" : "accepted")), ...more});
export const newer = () => R.round("newer", {title: "Newer", type: R.stillType, items: [look(200), look(201)]});
export const until = async (what, done) => { for (const start = Date.now(); !await done(); await wait(20)) assert.ok(Date.now() - start < 20_000, what); };
export const shown = () => tab.run(() => [...document.querySelectorAll(":is(.card, tr)[data-item]")].map(node => node.dataset.item));
export const place = item => tab.run(id => document.querySelector(`:is(.card, tr)[data-item="${id}"]`)?.getBoundingClientRect().top ?? null, item);
export const told = () => tab.run(() => window.asked.filter(([kind]) => kind === "place").at(-1)?.[1] ?? null);
export const now = async () => ({title: await page.texts("#main-heading"), pill: await page.texts(".pill[aria-pressed=true]"), item: await page.current(), notices: await page.texts(".notice p")});
/** Every picture on the screen has its own shape. The page loads one when a fifth of it is in view. */
export const settled = () => tab.until("the pictures on the screen", () => [...document.querySelectorAll(".card .take-stage")].every(stage => {
  const {top, bottom, height} = stage.getBoundingClientRect(), pane = document.querySelector("#main").getBoundingClientRect();
  return Math.min(bottom, pane.bottom) - Math.max(top, pane.top) < height / 4 || [...stage.querySelectorAll("img")].every(image => image.naturalWidth > 0);
}));
export const scrollTo = async (item, top) => {
  await tab.run((id, wanted) => { document.querySelector("#main").scrollTop += document.querySelector(`[data-item="${id}"]`).getBoundingClientRect().top - wanted; }, item, top);
  await settled();
  await tab.run((id, wanted) => { document.querySelector("#main").scrollTop += document.querySelector(`[data-item="${id}"]`).getBoundingClientRect().top - wanted; }, item, top);
  await until("the told place", async () => JSON.parse((await told())?.place ?? "{}").anchors?.some(one => Math.abs(one.top - top) <= 1));
};
/** What the app does after a dropped connection: a new page, an empty storage, and the note of the page before. */
export const comeBack = async (rounds, options = {}) => {
  const note = await told();
  assert.equal(note.project_id, "project-one");
  await page.openRounds(rounds, {...options, host: {capabilities: can, place: note.place}});
  return note.place;
};
export const openLooks = async (rounds, options = {}) => {
  await page.openRounds(rounds, {...options, host: {capabilities: can}});
  assert.deepEqual((await now()).title, ["Newer"], "the newest round that waits opens first");
  await page.tap("[data-key='round:choose']");
  await page.tap(".pop.rounds [data-key='round:looks']");
  await tab.until("the round", () => document.querySelector("#main-heading").textContent === "Looks");
};
export const near = async (item, before, what) => { const after = await place(item); assert.ok(after !== null && Math.abs(after - before) <= 1.5, `${what}: ${item} stood at ${before} and stands at ${after}`); };
export const compass = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
/** A take of a direction group. */
export const step = (id, action, direction, take = 1, disposition = "pending") => R.item(id, {title: id, disposition, facts: {character: "Bram", animation_label: action, direction, take},
  files: [R.file("sheet.png", bytes("sheet.png"), {id: `file-${id}`})]});
export const steps = (...items) => [newer(), R.round("looks", {title: "Looks", items})];
export const choose = title => tab.run(name => {
  const pick = document.querySelector("[data-key='round:group']");
  pick.value = [...pick.options].find(one => one.textContent === name).value;
  pick.dispatchEvent(new Event("change"));
}, title);
export const inDirections = async () => {
  await page.press(".segments button", "Directions");
  await tab.until("the compass", () => document.querySelector(".compass"));
};
/** What the compass shows: its name, the choices of groups, the chosen one, and the take of each direction. */
export const compassNow = () => tab.run(() => {
  const pick = document.querySelector("[data-key='round:group']");
  return {title: document.querySelector(".hub h2")?.textContent ?? null, groups: [...pick?.options ?? []].map(one => one.textContent), chosen: pick?.selectedOptions[0]?.textContent ?? null,
    takes: [...document.querySelectorAll(".cell-press")].map(node => node.dataset.item), dim: [...document.querySelectorAll(".cell.dim .cell-press")].map(node => node.dataset.item)};
});
export const proposals = () => tab.run(() => window.asked.filter(([kind]) => kind === "selection").map(([, args]) => args.item_id));
