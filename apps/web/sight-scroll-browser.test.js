import assert from "node:assert/strict";
import {test} from "node:test";
import {R, skip, wait} from "./testing/round-page.js";
import {players, useStrip, wheel} from "./testing/strip.js";

/* CL-1023: beside the strip of the desktop app the current take is the one on the screen, wherever a scroll rests. */
let page, tab, clip, open, agrees;
useStrip(made => { ({page, tab, clip, open, agrees} = made); });

test("when a scroll rests, the take on the screen is the one that the strip decides", {skip}, async () => {
  await open();
  await agrees("opened", "t00");
  await wheel(tab, 3_000);
  const {marked} = await agrees("after the wheel");
  assert.ok(Number(marked.slice(1)) >= 3, marked);
  await wheel(tab, 20_000, {step: 600});
  await agrees("at the end", "t13");
  await wheel(tab, -20_000, {step: 600});
  await agrees("at the start", "t00");
  await page.key("PageDown");
  await wait(900);
  await agrees("after a key of the browser");
  // Neither a live change nor a refresh of the app brings another take back.
  await wheel(tab, 2_000);
  const before = await agrees("before a change");
  page.change();
  await wait(700);
  await agrees("after a live change", before.marked);
  await tab.run(() => window.__checklistPage.refresh());
  await wait(700);
  await agrees("after a refresh", before.marked);
  assert.deepEqual(tab.problems, []);
});

test("every place of a scroll names the take that shows the most, also in a small and in a very large window", {skip}, async () => {
  for (const [width, height] of [[900, 500], [1280, 780], [1500, 2000]]) {
    await open(players(clip, 8), {width, height});
    await agrees(`opened at ${width} × ${height}`, "t00");
    for (let at = 0; at < 9; at += 1) {
      await wheel(tab, 170 + at * 55, {rest: 260});
      await agrees(`step ${at} at ${width} × ${height}`);
    }
  }
});

test("a take that is taller than the window, and rows of the list and directions, follow the same rule", {skip}, async () => {
  const texts = [...Array(60)].map((_, at) => `Line ${at} of a long text to judge.`).join("\n\n"), text = {candidate: 1, reference: null, label: "Text", text: texts, truncated: false, size: "999"};
  await open(R.round("tall", {title: "Tall", type: R.typeOf("text_compare", {}), items: ["a", "b", "c"].map(id => R.item(id, {title: `Text ${id}`, texts: [text]}))}), {height: 500});
  await agrees("the start of a tall one", "a");
  await wheel(tab, 900);
  await agrees("inside a tall one", "a");
  await wheel(tab, 2_400);
  await agrees("inside the next one", "b");
  await open(players(clip, 40), {hash: "&view=list"});
  await agrees("the list", "t00");
  await wheel(tab, 900);
  const {marked} = await agrees("the list after a scroll");
  assert.notEqual(marked, "t00");
  const facing = players(clip, 8, at => ({facts: {character: "Juniper", animation_label: "Jump", direction: ["N", "NE", "E", "SE", "S", "SW", "W", "NW"][at], take: 1}}));
  await open(facing, {hash: "&view=directions", width: 900, height: 320});
  await agrees("the directions", "t00");
  await wheel(tab, 900, {y: 250});
  const below = await agrees("the directions after a scroll");
  assert.ok(["t03", "t04", "t05"].includes(below.marked), JSON.stringify(below));
});
