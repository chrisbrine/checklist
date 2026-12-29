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
/** By keyboard the title has the focus. `isByKey` false is a press by script, so nothing has it. */
const openQuick = async (item, isByKey = true) => {
  await tab.run((id, hasFocus) => {
    const title = document.querySelector(`.card[data-item="${id}"] .quick-title`);
    if (hasFocus) title.focus({preventScroll: true});
    title.click();
  }, item, isByKey);
  await wait(350);
  const {isOpen} = await quick();
  assert.ok(isOpen, "the press on the title opens the small window");
};
/** A real key press, with the text that presses a button. */
const press = async key => {
  await page.key(key, key === "Enter" ? {text: "\r"} : {});
  await wait(400);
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
      assert.deepEqual([now.isOpen, now.focus], [false, `card:${marked}`], "the focus goes along to the heading of the next take");
      await wait(400);
      assert.equal((await quick()).page, now.page, "nothing moves afterwards");
      // The keys that press a button: they must not bring the old take back.
      for (const key of ["Enter", " "]) {
        await press(key);
        const after = await quick();
        assert.deepEqual([after.isOpen, after.focus, after.page], [false, `card:${marked}`, now.page], `after "${key}"`);
        await agrees(`after "${key}"`, marked);
      }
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

test("on the way back up the focus goes to a heading above the window, and the page stays where it is", {skip}, async () => {
  await open(players(clip, 9));
  await wheel(tab, await until("t05", 1.02, "in"));
  await openQuick("t05");
  const {page: from} = await quick(), way = await until("t04", .35, "out");
  assert.ok(way < 0, String(way));
  await wheel(tab, way, aside);
  await agrees("the one before", "t04");
  const now = await quick(), heading = await tab.run(() => document.activeElement.getBoundingClientRect().bottom);
  assert.deepEqual([now.isOpen, now.focus], [false, "card:t04"]);
  assert.ok(heading < 0, `the heading is above the window, ${heading}`);
  assert.ok(Math.abs(now.page - from - way) <= 2, `${from} by ${way} is ${now.page}`);
});

test("Quick details closes also while the app keeps the take for a note, and nothing else is chosen", {skip}, async () => {
  await open(players(clip, 9));
  await openQuick("t00");
  await tab.run(() => { window.strip.follow = "no"; });
  await wheel(tab, 2_000, aside);
  const seen = await look(tab), {isOpen, focus} = await quick();
  assert.deepEqual([isOpen, seen.marked, seen.decides], [false, "t00", null]);
  assert.match(focus, /^card:(?!t00)/, "the take on the screen");
  await press("Enter");
  assert.deepEqual([(await quick()).isOpen, (await look(tab)).marked], [false, "t00"]);
});

test("after a click with the mouse the focus goes along too", {skip}, async () => {
  await open(players(clip, 9));
  await page.hit('.card[data-item="t00"] .quick-title');
  await wait(350);
  assert.equal((await quick()).isOpen, true);
  await wheel(tab, 1_000, aside);
  await agrees("passed after a click");
  const {isOpen, focus} = await quick();
  assert.deepEqual([isOpen, focus], [false, `card:${(await look(tab)).marked}`]);
});

test("without a focus before, no take gets it, and without a take on the screen there is none for it", {skip}, async () => {
  await open(players(clip, 9));
  await openQuick("t00", false);
  await wheel(tab, 1_000, aside);
  await agrees("passed after a press by script");
  assert.deepEqual([(await quick()).isOpen, (await quick()).focus], [false, "body"]);
  // Large text in a small window: only the words of a take are on the screen, between its pictures and those of the next one.
  await open(players(clip, 4, () => ({hint: long})), {width: 640, height: 290});
  await tab.run(() => window.__checklistPage.setTextScale(1.8));
  await wait(300);
  await openQuick("t00");
  // The head of the page goes away with the scroll in this layout.
  const head = await tab.run(() => Math.max(0, document.querySelector(".list-pane > .pane-head").getBoundingClientRect().bottom));
  await wheel(tab, await until("t00", 1, "out") + head + 20, {x: 4, y: 280});
  const {all, marked, decides} = await look(tab);
  assert.deepEqual([all.map(({item}) => item), marked, decides], [[], "t00", null]);
  assert.deepEqual([(await quick()).isOpen, (await quick()).focus], [false, "body"]);
});
