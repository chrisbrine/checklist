import assert from "node:assert/strict";
import {test} from "node:test";
import {R, skip, wait} from "./testing/round-page.js";
import {endScroll, look, players, useStrip, wheel} from "./testing/strip.js";

/* CL-1023: the choice of a scroll moves nothing on the page, and what the owner chose stays. */
let page, tab, clip, open, agrees;
useStrip(made => { ({page, tab, clip, open, agrees} = made); });
const positions = () => tab.run(() => [...document.querySelectorAll(".card")].map(card => [card.dataset.item, Math.round(card.getBoundingClientRect().top), Math.round(card.querySelector(".take-screen").getBoundingClientRect().width)]));
/** The page stands still, and the rest is too short yet for a choice. */
const still = () => tab.run(async () => {
  const main = document.getElementById("main"), frame = () => new Promise(done => requestAnimationFrame(done));
  for (let same = 0, top = main.scrollTop; same < 4; top = main.scrollTop) {
    await frame();
    same = main.scrollTop === top ? same + 1 : 0;
  }
});

test("the rule moves nothing: the cards on the screen stay where they are and as large as they were", {skip}, async () => {
  const two = at => ({files: [R.file("take.mp4", clip, {id: `f${at}`}), R.reference("earlier.mp4", clip, 2, "Earlier take", `r${at}`)]});
  await open(players(clip, 8, two), {width: 1100});
  await wheel(tab, 1_500, {rest: 0});
  await tab.until("the page moves", () => window.strip.sight === null || window.strip.sight === undefined);
  await still();
  const before = await positions(), {marked} = await look(tab);
  await endScroll(tab);
  assert.notEqual((await agrees("after the rest")).marked, marked);
  assert.deepEqual(await positions(), before);
});

test("a choice of the owner stays: by a key, the ribbon, a picture and every control of a card", {skip}, async () => {
  await open(players(clip, 8), {width: 1500, height: 2_000});
  await page.key("ArrowDown");
  await wait(300);
  await agrees("the arrow key", "t01");
  await wheel(tab, 24);
  await agrees("a nudge after the key", "t01");
  await tab.run(() => document.querySelector("[data-key='mark:t05']").click());
  await wait(300);
  await agrees("the ribbon", "t05");
  await wheel(tab, -24);
  await agrees("a nudge after the ribbon", "t05");
  const press = (item, selector) => tab.run((id, wanted) => document.querySelector(`.card[data-item="${id}"] ${wanted}`).click(), item, selector);
  for (const [selector, item] of [[".take-screen", "t06"], [".take-toggle", "t05"], ["[data-key^='examples:']", "t06"], ["[data-key^='look:']", "t05"], ["header", "t06"]]) {
    await press(item, selector);
    await wait(250);
    await agrees(`a press on ${selector}`, item);
  }
  const asked = await tab.run(() => window.asked.filter(([kind]) => ["selection", "closer_look"].includes(kind)).slice(-7).map(([kind, args]) => `${kind} ${args.item_id}`));
  assert.deepEqual(asked, ["selection t06", "closer_look t06", "selection t05", "selection t06", "selection t05", "closer_look t05", "selection t06"], "the app knows the take before it opens the closer look");
});

test("a window that changes its height keeps the take where it is, as when the strip grows by a line", {skip}, async () => {
  await open(players(clip, 14), {width: 1000, height: 620});
  await wheel(tab, 4_200);
  const before = await agrees("before the strip grows"), top = id => tab.run(item => Math.round(document.querySelector(`.card[data-item="${item}"]`).getBoundingClientRect().top), id), start = await top(before.marked);
  for (const height of [540, 660, 500, 620]) {
    await tab.send("Emulation.setDeviceMetricsOverride", {width: 1000, height, deviceScaleFactor: 1, mobile: false});
    await wait(250);
    assert.ok(Math.abs(await top(before.marked) - start) <= 2, `${height}: ${await top(before.marked)} instead of ${start}`);
    // The strip changes this height itself. So a height never chooses a take: that could go round in circles.
    const seen = await look(tab);
    assert.deepEqual([seen.marked, seen.selected, seen.decides], Array(3).fill(before.marked), JSON.stringify(seen));
  }
});

test("a browser and an app without this reading keep the page as it was", {skip}, async () => {
  for (const host of [null, {capabilities: ["chrome", "place"]}]) {
    await open(players(clip), {host});
    await wheel(tab, 3_000);
    assert.equal(await page.current(), "t00");
    await tab.run(() => document.querySelector(".card[data-item='t05'] .take-toggle").click());
    await wait(200);
    assert.equal(await page.current(), "t00", "a control of a card is only a control");
    assert.deepEqual(await tab.run(() => (window.asked ?? []).filter(([kind]) => kind === "sight" || kind === "selection")), []);
  }
});
