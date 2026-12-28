import assert from "node:assert/strict";
import {test} from "node:test";
import {R, skip, useRounds, wait} from "./testing/round-page.js";
import {agrees, ask, look, openBesideStrip, players, wheel} from "./testing/strip.js";

/* CL-1023: scrolls, presses, keys, decisions, live changes, refreshes and a strip that changes its height, in a random order. At no moment may a press on
 * the strip decide a take that is not on the screen, and after each rest all three names are the same. */
let page, tab, clip;
useRounds(made => { ({page, tab} = made); clip = made.bytes("take.mp4"); });

/** A small generator, so that a failed order can be run again by its number: SIGHT_SEED=7 node --test sight-random-browser.test.js */
function dice(seed) {
  let state = seed;
  return limit => {
    state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
    return ((state ^ (state >>> 13)) >>> 0) % limit;
  };
}

/** Looks at each frame, as a press could come at any time. The guard of the app takes one only after 400 calm milliseconds, so the look waits as long. */
function witness() {
  window.wrong = [];
  let calm = 0, before = null;
  const frame = () => {
    const {strip} = window, decides = strip?.selected && [strip.selected, undefined].includes(strip.sight) ? strip.selected.split(",")[0] : null;
    if (decides !== before) [calm, before] = [performance.now(), decides];
    const node = decides && document.querySelector(`[data-item="${decides}"]:is(.card, tr)`), box = node?.querySelector(".body > .main")?.getBoundingClientRect();
    if (decides && performance.now() - calm > 400) {
      const top = document.querySelector(".list-pane > .pane-head").getBoundingClientRect().bottom, seen = box ? Math.min(box.bottom, innerHeight) - Math.max(box.top, top) : 0;
      if (seen < .28 * Math.min(box?.height ?? 1, innerHeight - top) || window.wrong.length > 9) window.wrong.push(`${decides} at ${Math.round(seen)}`);
    }
    requestAnimationFrame(frame);
  };
  window.addEventListener("wheel", () => { calm = performance.now(); }, {capture: true, passive: true});
  frame();
}

/** A press on Accept, when the strip takes one: the take is decided, the page goes on and reads again, as `StripSession.recorded` does. */
async function decide(round) {
  const {decides} = await look(tab), at = round.items.findIndex(({id}) => id === decides);
  if (at < 0) return "nothing to decide";
  Object.assign(round.items[at], {disposition: "accepted", advice: [], decision: {disposition: "accepted", candidate: 1, note: "", decided_at: R.time(), current: true}, revision: 2});
  await tab.run(() => window.__checklistPage.move(1));
  page.change();
  return `decided ${decides}`;
}

const seen = selector => tab.run(wanted => {
  const node = [...document.querySelectorAll(wanted)].find(one => { const {top, bottom} = one.getBoundingClientRect(); return top > 160 && bottom < innerHeight; });
  node?.click();
  return `${wanted} of ${node?.closest(".card").dataset.item}`;
}, selector);

const steps = (round, roll) => ({
  scroll: () => { const way = (roll(2) ? 1 : -1) * (60 + roll(1_400)); return wheel(tab, way, {rest: roll(3) * 120}).then(() => `scrolled ${way}`); },
  press: () => seen([".card .take-toggle", ".card header", ".card .take-screen", ".card [data-key^='examples:']"][roll(4)]),
  key: () => { const key = ["ArrowDown", "ArrowUp", "PageDown"][roll(3)]; return page.key(key).then(() => key); },
  decide: () => decide(round),
  change: () => { round.items[roll(round.items.length)].hint = `Look at it ${roll(99)} ${"again ".repeat(roll(40))}`; page.change(); return "a live change"; },
  insert: () => { round.items.unshift(players(clip, 1).items.map(item => ({...item, id: `n${round.items.length}`, title: `New ${round.items.length}`}))[0]); page.change(); return "a new take at the top"; },
  refresh: () => tab.run(() => { window.__checklistPage.refresh(); return "a refresh"; }),
  strip: async () => { const height = 560 + roll(4) * 60; await tab.send("Emulation.setDeviceMetricsOverride", {width: 1100, height, deviceScaleFactor: 1, mobile: false}); return `a height of ${height}`; },
  show: () => ask(tab, "show").then(() => "Show"),
});

for (const seed of process.env.SIGHT_SEED ? [Number(process.env.SIGHT_SEED)] : [3, 11]) {
  test(`in a random order the strip never decides a take that is somewhere else (order ${seed})`, {skip}, async () => {
    const round = players(clip, 10), roll = dice(seed), done = [], all = steps(round, roll), names = ["scroll", "scroll", "scroll", ...Object.keys(all)];
    await openBesideStrip(page, round, {width: 1100, height: 700});
    await tab.run(witness);
    for (let turn = 0; turn < Number(process.env.SIGHT_TURNS ?? 30); turn += 1) {
      done.push(await all[names[roll(names.length)]]());
      if (roll(2)) continue;
      await wait(650);
      const now = await look(tab), words = `${done.slice(-8).join(", ")}: ${JSON.stringify(now)}`;
      assert.deepEqual([now.ribbon, now.selected], [now.marked, now.marked], words);
      assert.deepEqual(await tab.run(() => window.wrong), [], words);
    }
    // Whatever came before, the next scroll of the owner puts all three together.
    await tab.send("Emulation.setDeviceMetricsOverride", {width: 1100, height: 700, deviceScaleFactor: 1, mobile: false});
    await wheel(tab, 500, {rest: 700});
    await wheel(tab, -200, {rest: 700});
    await agrees(tab, done.slice(-8).join(", "));
    assert.deepEqual(await tab.run(() => window.wrong), []);
  });
}
