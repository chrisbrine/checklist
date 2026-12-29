/* Test-only: the decision strip of the desktop app beside the Media review page, as far as the page can see it. It keeps the rule of
 * StripSession.swift: a press decides the selected take, and only while the page says that exactly this take is on the screen. A page that never says
 * anything about the screen is one from before CL-1023. The strip of that time decided the selected take, wherever it was. */
import assert from "node:assert/strict";
import {R, useRounds, wait} from "./round-page.js";

const answer = `if (["version", "view", "number", "operation"].some(name => name in args)) throw Error("These names belong to the messages of the app");
  const {strip} = window, exact = [args.item_id, args.target_id].join();
  if (kind === "selection") strip.selected = exact;
  if (kind === "deselect") strip.selected = null;
  if (kind === "sight") {
    strip.sight = args.next || args.state !== "shown" ? null : exact;
    strip.state = args.next ? "moving" : args.state;
    strip.heard = args.heard ?? null;
    if (args.next) return {follow: strip.follow};
  }`;

/** Each input in the page makes its last word old, and 200 ms later the app asks. Only an answer to the newest number counts. */
const script = `window.strip = {selected: null, sight: undefined, state: null, follow: "yes", inputs: 0, heard: "0", timer: 0};
  window.strip.ask = ask => window.dispatchEvent(new CustomEvent("checklistSight", {detail: {ask, number: window.strip.inputs}}));
  window.strip.decides = () => {
    const {selected, sight, heard, inputs} = window.strip, isFresh = sight === undefined || heard === null || Number(heard) === inputs;
    return selected && isFresh && [selected, undefined].includes(sight) ? selected.split(",")[0] : null;
  };
  window.strip.rests = () => window.strip.sight === undefined || !["moving", "leaving"].includes(window.strip.state) && (window.strip.heard === null || Number(window.strip.heard) === window.strip.inputs);
  // One scroll is many steps, and a machine under load pauses between them. That is no rest of the owner, so the timer of sight.js (150 ms) waits for the last step.
  const later = window.setTimeout.bind(window);
  window.setTimeout = (work, delay, ...more) => {
    const rest = () => (window.strip.isScrolling ? later(rest, 20) : work(...more));
    return delay === 150 ? later(rest, delay) : later(work, delay, ...more);
  };
  for (const type of ["wheel", "pointerdown", "pointerup", "keydown"]) window.addEventListener(type, () => {
    window.strip.inputs += 1;
    clearTimeout(window.strip.timer);
    window.strip.timer = setTimeout(() => window.strip.ask("look"), 200);
  }, {capture: true, passive: true});`;

export const stripHost = {capabilities: ["chrome", "open_ticket", "frames", "round_sheets", "closer_look", "strip", "sight", "place"], answer};

/** A round of `count` looping takes with one picture each, as the owner's round of fourteen players. Each has a suggestion of its own. */
export function players(clip, count = 14, more = () => ({})) {
  const name = at => String(at).padStart(2, "0");
  return R.round("players", {title: "Fourteen players", items: Array.from({length: count}, (_, at) => R.item(`t${name(at)}`, {title: `Player ${name(at)}`,
    files: [R.file("take.mp4", clip, {id: `f${name(at)}`})], advice: [R.suggest(`a${name(at)}`, "accepted", `Because of ${at}`)], ...more(at)}))});
}

/** What stands on the screen, in the ribbon and in the strip. `decides` is the take that a press on Accept decides now. */
export const look = tab => tab.run(() => {
  const {strip} = window, head = document.querySelector(".list-pane > .pane-head").getBoundingClientRect(), top = Math.max(0, head.bottom), bottom = innerHeight;
  const all = [...document.querySelectorAll(":is(.card, tr)[data-item], .cell[data-place]")].filter(node => node.getClientRects().length).map(node => {
    const box = (node.querySelector(".body > .main") ?? node).getBoundingClientRect(), seen = Math.max(0, Math.min(box.bottom, bottom) - Math.max(box.top, top));
    return {item: node.dataset.item ?? node.querySelector(".cell-press")?.dataset.item, share: Math.round(100 * seen / Math.min(box.height, bottom - top)) / 100, top: Math.round(node.getBoundingClientRect().top)};
  });
  const marked = document.querySelector(".card[aria-current=true], tr[aria-selected=true]")?.dataset.item ?? document.querySelector(".cell-press[aria-pressed=true]")?.dataset.item ?? null;
  const ribbon = document.querySelector(".ribbon [aria-current=true]")?.dataset.key?.slice(5) ?? null, selected = strip?.selected?.split(",")[0] ?? null;
  return {all: all.filter(({share}) => share > 0), most: Math.max(0, ...all.map(({share}) => share)), marked, ribbon, selected, decides: strip?.decides() ?? null};
});

/** With nine tenths of its pictures a take is whole. */
const fullness = share => Math.min(1, share / .9);

/** The card, the ribbon and the strip name one take, no other shows clearly more of itself (2 percent, and the numbers here are rounded), and only this one can be decided. */
export async function agrees(tab, what, wanted) {
  const seen = await look(tab), own = seen.all.find(({item}) => item === seen.marked), words = `${what}: ${JSON.stringify(seen)}`;
  assert.deepEqual([seen.ribbon ?? seen.marked, seen.selected, seen.decides], [seen.marked, seen.marked, seen.marked], words);
  assert.ok(own && fullness(own.share) >= fullness(seen.most) - .035, words);
  if (wanted) assert.equal(seen.marked, wanted, words);
  return seen;
}

/** Opens one round in a window of the Mac app, as large as the app leaves it above its strip. */
export const openBesideStrip = (page, round, options = {}) => page.openRounds([round].flat(), {width: 1280, height: 780, host: stripHost, script, ...options}).then(() => wait(300));

/** One page beside a strip for all tests of a file. `ready` gets the page, its tab, a clip, and `open` and `agrees` for them. */
export function useStrip(ready) {
  useRounds(({page, tab, bytes}) => {
    const clip = bytes("take.mp4");
    ready({page, tab, clip, open: (round = players(clip), options = {}) => openBesideStrip(page, round, options), agrees: (what, wanted) => agrees(tab, what, wanted)});
  });
}

/** So far the page has to go until `part` of the pictures of a take stands above the lower edge ("in"), or is gone above the upper one ("out"). */
export const fromEdge = (tab, item, part, edge) => tab.run((id, wanted, isLower) => {
  const {top, height} = document.querySelector(`.card[data-item="${id}"] .body > .main`).getBoundingClientRect(), head = document.querySelector(".list-pane > .pane-head").getBoundingClientRect().bottom;
  return Math.round(top + height * wanted - (isLower ? innerHeight : Math.max(0, head)));
}, item, part, edge === "in");

/** What the app asks of the page: to "look" again at what is on the screen, to "show" the take of the strip, or to choose "again" after a note. */
export const ask = (tab, what) => tab.run(wanted => window.strip.ask(wanted), what);

const scrolls = (tab, isOn) => tab.run(on => { if (window.strip) window.strip.isScrolling = on; }, isOn);

/** The last step of a scroll was made. The rest is long enough for the page to choose. */
export async function endScroll(tab, rest = 450) {
  await scrolls(tab, false);
  await wait(rest);
  // WebKit goes on for a while after the last step.
  await tab.until("a page at rest", () => !window.strip || window.strip.rests() || window.strip.follow !== "yes");
}

/** Real steps of a wheel over the page, and then the rest. With a rest of 0 the scroll stays open, so a test can look at a page that moves, until `endScroll` or the next scroll. */
export async function wheel(tab, distance, {step = 120, rest = 450, x = 400, y = 400} = {}) {
  const steps = Math.max(1, Math.round(Math.abs(distance) / step));
  await scrolls(tab, true);
  for (let at = 0; at < steps; at += 1) {
    await tab.send("Input.dispatchMouseEvent", {type: "mouseWheel", x, y, deltaX: 0, deltaY: distance / steps});
    await wait(16);
  }
  if (rest) await endScroll(tab, rest);
}
