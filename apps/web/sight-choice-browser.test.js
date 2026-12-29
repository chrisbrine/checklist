import assert from "node:assert/strict";
import {test} from "node:test";
import {skip, wait} from "./testing/round-page.js";
import {look, players, useStrip, wheel} from "./testing/strip.js";

/* CL-1023: an own choice counts until the owner has scrolled on. After that the take that shows the most of itself is the one that the strip decides. */
let tab, clip, open, agrees;
useStrip(made => { ({tab, clip, open, agrees} = made); });

const pressed = [".quick-title", ".take-screen", ".take-toggle", "header"], ways = ["slowly", "in one go", "in one jump"];
const press = (item, selector) => tab.run((id, wanted) => {
  document.querySelector(`.card[data-item="${id}"]`).querySelector(wanted).click();
  for (const menu of document.querySelectorAll(":popover-open")) menu.hidePopover();
}, item, selector).then(() => wait(300));
/** So far the page has to go until `part` of the pictures of a take stands above the lower edge, or is gone above the upper one. */
const until = (item, part, edge) => tab.run((id, wanted, isLower) => {
  const {top, height} = document.querySelector(`.card[data-item="${id}"] .body > .main`).getBoundingClientRect(), head = document.querySelector(".list-pane > .pane-head").getBoundingClientRect().bottom;
  return Math.round(top + height * wanted - (isLower ? innerHeight : Math.max(0, head)));
}, item, part, edge === "in");

for (const [turn, [width, height]] of [[1280, 780], [1700, 1000], [1500, 1500], [900, 500]].entries()) {
  test(`a take that was pressed while it was partly in view gives way when the owner has passed it (${width} × ${height})`, {skip}, async () => {
    // Slowly with a rest while it is whole, in one go, and in one single jump as with the scroll bar.
    for (const at of [2 * turn, 2 * turn + 1]) {
      const selector = pressed[at % 4], way = ways[at % 3];
      await open(players(clip, 9), {width, height});
      await wheel(tab, await until("t05", .25, "in"));
      await press("t05", selector);
      assert.equal((await look(tab)).marked, "t05", "the press chooses it");
      if (way === "slowly") {
        await wheel(tab, await until("t05", 1.05, "in"));
        await agrees(`${selector}, whole`);
      }
      const far = await until("t05", .58, "out");
      await wheel(tab, far, {step: way === "in one jump" ? far : 120});
      const seen = await agrees(`${selector}, passed ${way}`);
      assert.notEqual(seen.marked, "t05", JSON.stringify(seen));
    }
  });
}

test("a pressed take that never gets whole counts as soon as it shows the most, and not before", {skip}, async () => {
  await open();
  await wheel(tab, await until("t03", .25, "in"));
  await press("t03", "header");
  await wheel(tab, await until("t03", .4, "in"));
  await agrees("less than its neighbor", "t02");
  await wheel(tab, await until("t03", .7, "in"));
  await agrees("more than its neighbor", "t03");
});

test("of two whole takes the pressed one stays while it is whole, and a way back chooses as any other scroll", {skip}, async () => {
  await open(players(clip, 9), {width: 1500, height: 1500});
  await wheel(tab, await until("t04", -.1, "out"));
  const {all} = await look(tab), both = all.filter(({share}) => share >= .95).map(({item}) => item);
  assert.deepEqual(both, ["t04", "t05"]);
  for (const item of both) {
    await press(item, "header");
    for (const step of [30, -30]) {
      await wheel(tab, step);
      await agrees(`a nudge after a press on ${item}`, item);
    }
  }
  await press("t04", "header");
  await wheel(tab, await until("t04", .3, "out"));
  await agrees("the pressed one is cut", "t05");
  await wheel(tab, await until("t04", -.1, "out"));
  const {marked} = await agrees("the way back");
  assert.ok(both.includes(marked), marked);
  await wheel(tab, await until("t02", -.1, "out"));
  const {marked: earlier} = await agrees("further back");
  assert.ok(["t02", "t03"].includes(earlier), earlier);
});
