/* Test-only: the decision strip of the desktop app beside the Media review page, as far as the page can see it. It keeps the rule of
 * StripSession.swift: a press decides the selected take, and only while the page says that exactly this take is on the screen. A page that never says
 * anything about the screen is one from before CL-1023. The strip of that time decided the selected take, wherever it was. */
import assert from "node:assert/strict";
import {R, useRounds, wait} from "./round-page.js";

const answer = `window.strip ??= {selected: null, sight: undefined, state: null, follow: "yes", log: []};
  const {strip} = window, exact = [args.item_id, args.target_id].join();
  if (kind === "selection") { strip.selected = exact; strip.log.push(["selected", args.item_id]); }
  if (kind === "deselect") strip.selected = null;
  if (kind === "sight") {
    strip.sight = args.next || args.state !== "shown" ? null : exact;
    strip.state = args.next ? "moving" : args.state;
    strip.log.push([args.state, args.item_id, args.next]);
    if (args.next) return {follow: strip.follow};
  }`;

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
  return {all: all.filter(({share}) => share > 0), most: Math.max(0, ...all.map(({share}) => share)), marked, ribbon, selected, decides: strip?.selected && [strip.selected, undefined].includes(strip.sight) ? selected : null};
});

/** The card, the ribbon and the strip name one take, it shows as much as any other, and only this one can be decided. */
export async function agrees(tab, what, wanted) {
  const seen = await look(tab), own = seen.all.find(({item}) => item === seen.marked), words = `${what}: ${JSON.stringify(seen)}`;
  assert.deepEqual([seen.ribbon ?? seen.marked, seen.selected, seen.decides], [seen.marked, seen.marked, seen.marked], words);
  assert.ok(own && own.share >= seen.most - .1, words);
  if (wanted) assert.equal(seen.marked, wanted, words);
  return seen;
}

/** Opens one round in a window of the Mac app, as large as the app leaves it above its strip. */
export const openBesideStrip = (page, round, options = {}) => page.openRounds([round], {width: 1280, height: 780, host: stripHost, ...options}).then(() => wait(300));

/** One page beside a strip for all tests of a file. `ready` gets the page, its tab, a clip, and `open` and `agrees` for them. */
export function useStrip(ready) {
  useRounds(({page, tab, bytes}) => {
    const clip = bytes("take.mp4");
    ready({page, tab, clip, open: (round = players(clip), options = {}) => openBesideStrip(page, round, options), agrees: (what, wanted) => agrees(tab, what, wanted)});
  });
}

/** What the app asks of the page: to look again at what is on the screen, or to show the take of the strip. */
export const ask = (tab, what) => tab.run(detail => { window.dispatchEvent(new CustomEvent("checklistSight", {detail})); }, what);

/** Real steps of a wheel over the page, and then a rest that is long enough for the page to choose. */
export async function wheel(tab, distance, {step = 120, rest = 450, x = 400, y = 400} = {}) {
  const steps = Math.max(1, Math.round(Math.abs(distance) / step));
  for (let at = 0; at < steps; at += 1) {
    await tab.send("Input.dispatchMouseEvent", {type: "mouseWheel", x, y, deltaX: 0, deltaY: distance / steps});
    await wait(16);
  }
  await wait(rest);
  // WebKit goes on for a while after the last step. A rest of nothing looks at the page while it moves.
  if (rest) await tab.until("a page at rest", () => window.strip?.state !== "moving" || window.strip.follow !== "yes");
}
