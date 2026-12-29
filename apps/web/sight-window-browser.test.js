import assert from "node:assert/strict";
import {test} from "node:test";
import {skip, wait} from "./testing/round-page.js";
import {fromEdge, look, players, useStrip, wheel} from "./testing/strip.js";

/* CL-1023: the small window with Quick details belongs to one take. It goes away with it, so it never holds the strip on a take that the owner has passed. */
let page, tab, clip, open, agrees;
useStrip(made => { ({page, tab, clip, open, agrees} = made); });

const long = Array.from({length: 60}, (_, at) => `Line ${at} of a long hint about this take.`).join("\n");
const until = (item, part, edge) => fromEdge(tab, item, part, edge);
/** Beside the small window, which stands at the left. */
const aside = {x: 1_180, y: 420};
const openQuick = async item => {
  await tab.run(id => {
    const title = document.querySelector(`.card[data-item="${id}"] .quick-title`);
    title.focus({preventScroll: true});
    title.click();
  }, item);
  await wait(350);
  const {isOpen} = await quick();
  assert.ok(isOpen, "the press on the title opens the small window");
};
const quick = () => tab.run(() => {
  const node = document.querySelector(".media-summary:popover-open"), {activeElement} = document;
  return {isOpen: Boolean(node), top: Math.round(node?.scrollTop ?? 0), focus: activeElement?.dataset?.key ?? activeElement?.localName ?? null,
    page: Math.round(document.getElementById("main").scrollTop + document.scrollingElement.scrollTop)};
});

for (const [width, height] of [[1280, 780], [1700, 1000], [1500, 1500]]) {
  test(`Quick details goes away with its take, and then the next one is chosen (${width} × ${height})`, {skip}, async () => {
    for (const step of [60, 9_999]) {
      await open(players(clip, 9), {width, height});
      await wheel(tab, await until("t05", .25, "in"));
      await openQuick("t05");
      await wheel(tab, await until("t05", 1.02, "in"), {...aside, step});
      for (const nudge of [24, -24]) {
        await agrees("whole, with the window", "t05");
        assert.ok((await quick()).isOpen, "it stays while its take shows the most");
        await wheel(tab, nudge, aside);
      }
      await wheel(tab, await until("t05", .55, "out"), {...aside, step});
      const {marked} = await agrees("passed"), now = await quick();
      assert.notEqual(marked, "t05");
      assert.deepEqual([now.isOpen, now.focus], [false, "quick:t05"], "the focus is where it was before the window, as after Escape");
      await wait(400);
      assert.equal((await quick()).page, now.page, "nothing moves afterwards");
    }
  });
}

test("Quick details of a take that shows less than its neighbor goes away with the first scroll, as any other press", {skip}, async () => {
  await open(players(clip, 9));
  await wheel(tab, await until("t05", .25, "in"));
  await openQuick("t05");
  assert.equal((await look(tab)).marked, "t05", "until then the press counts");
  await wheel(tab, 24, aside);
  await agrees("the neighbor shows more", "t04");
  assert.equal((await quick()).isOpen, false);
});

// In the narrow layout the whole document scrolls, and it would take over what is left of a scroll in the window.
for (const width of [1280, 640]) {
  test(`a scroll inside Quick details moves only the window (${width} wide)`, {skip}, async () => {
    await open(players(clip, 6, () => ({hint: long})), {width, height: 780});
    await openQuick("t00");
    const before = await quick(), {x, y} = await tab.run(() => {
      const {left, top, width: across, height} = document.querySelector(".media-summary").getBoundingClientRect();
      return {x: Math.round(left + across / 2), y: Math.round(top + height / 2)};
    });
    await wheel(tab, 300, {x, y});
    const inside = await quick();
    assert.ok(inside.top > 100, JSON.stringify(inside));
    for (const way of [6_000, 600]) await wheel(tab, way, {x, y, step: 300});
    const after = await quick();
    assert.deepEqual([after.isOpen, after.page], [true, before.page], "also at the end of its text");
    const {marked, decides} = await look(tab);
    assert.deepEqual([marked, decides], ["t00", "t00"]);
  });
}

test("the keyboard: the page keys rest behind Quick details, Escape gives them back, and the focus is never pulled out of the page", {skip}, async () => {
  await open(players(clip, 9));
  await openQuick("t00");
  assert.equal((await quick()).focus, "quick-close");
  await page.key("ArrowDown");
  await wait(300);
  assert.deepEqual([(await quick()).isOpen, (await look(tab)).marked], [true, "t00"]);
  await page.key("Escape");
  await wait(300);
  assert.deepEqual([(await quick()).isOpen, (await quick()).focus], [false, "quick:t00"]);
  await page.key("ArrowDown");
  await wait(500);
  await agrees("the arrow after Escape", "t01");
  // The owner went on with Tab, out of the window and to another take. The window closes, and the focus stays there.
  await openQuick("t01");
  await tab.run(() => document.querySelector('[data-key="look:t02"]').focus({preventScroll: true}));
  await wheel(tab, await until("t01", .7, "out"), aside);
  await agrees("passed with the focus on another take");
  assert.deepEqual([(await quick()).isOpen, (await quick()).focus], [false, "look:t02"]);
});

test("Quick details closes also while the app keeps the take for a note, and nothing else is chosen", {skip}, async () => {
  await open(players(clip, 9));
  await openQuick("t00");
  await tab.run(() => { window.strip.follow = "no"; });
  await wheel(tab, 2_000, aside);
  const seen = await look(tab);
  assert.deepEqual([(await quick()).isOpen, seen.marked, seen.decides], [false, "t00", null]);
});
