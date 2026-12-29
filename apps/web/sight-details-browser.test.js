import assert from "node:assert/strict";
import {test} from "node:test";
import {R, skip, wait} from "./testing/round-page.js";
import {ask, endScroll, fromEdge, look, players, useStrip, wheel} from "./testing/strip.js";

/* CL-1023: the strip decides the current take, and the owner reads about one in Details. Both are always the same one. In a small window Details stands in the place
 * of the takes, from 720 px on over them, and from 1,100 px on beside them. */
let page, tab, clip, open, agrees;
useStrip(made => { ({page, tab, clip, open, agrees} = made); });
const widths = [700, 1000, 1280, 1700];
/** Over the takes, beside the small window and Details. */
const over = {x: 300, y: 420};
const details = () => tab.run(() => (document.getElementById("detail").checkVisibility() ? document.getElementById("detail-heading").textContent.trim() : null));
const nameOf = item => `Player ${item.slice(1)}`;
const showDetails = async item => {
  await tab.run(id => document.querySelector(`[data-key="item:${id}"]`).click(), item);
  await tab.until("Details", name => document.getElementById("detail-heading").textContent.trim() === name && document.getElementById("shell").dataset.view === "detail", nameOf(item));
  await wait(400);
};
/** The strip and Details name `item`, and nothing else can be decided. */
const together = async (what, item, name = nameOf(item)) => {
  const {marked, selected, decides} = await look(tab), words = `${what}: ${JSON.stringify({marked, selected, decides})}`;
  assert.deepEqual([marked, selected, await details()], [item, item, name], words);
  assert.ok([null, item].includes(decides), words);
  return decides;
};
/** Details went away, and the page shows the take that the strip decides. */
const alone = async (what, item) => {
  await wait(600);
  assert.equal(await details(), null, what);
  await agrees(what, item);
};
/** The takes with t03 on the screen as the current one, and its Details. */
const start = async (width, round = players(clip, 9)) => {
  await open(round, {width, height: 800});
  await wheel(tab, await fromEdge(tab, "t03", 1.03, "in"), {...over, rest: 500});
  await agrees("before Details", "t03");
  await showDetails("t03");
  assert.equal(await together("Details", "t03"), "t03", "the take of Details can be decided");
  return round;
};

for (const width of widths) {
  test(`a scroll of the takes chooses none while Details is open, and Back leads to the one of the strip (${width} px)`, {skip}, async () => {
    await start(width);
    if (width > 720) {
      for (const way of [500, 700, 900]) {
        await wheel(tab, way, over);
        await wait(300);
        await together(`on by ${way}`, "t03");
      }
      assert.equal((await look(tab)).decides, null, "its pictures have left the screen");
    }
    await tab.run(() => document.getElementById("back").click());
    await alone("after Back", "t03");
    await wheel(tab, 900, over);
    assert.notEqual((await agrees("the next scroll chooses again")).marked, "t03");
  });

  test(`Show, a key, the ribbon and a decision never leave Details of one take beside the strip of another (${width} px)`, {skip}, async () => {
    const round = await start(width);
    if (width > 720) await wheel(tab, 1_600, over);
    await ask(tab, "show");
    await alone("after Show", "t03");
    await showDetails("t03");
    await page.key("ArrowDown");
    await alone("after the arrow key", "t04");
    assert.equal(await tab.run(() => document.activeElement?.dataset?.key), "card:t04", "Space or Return does not bring the old take back");
    await showDetails("t04");
    if (width > 720) await tab.run(() => document.querySelector('[data-key="mark:t06"]').click());
    else await tab.run(() => { for (let step = 0; step < 2; step += 1) window.__checklistPage.move(1); });
    await alone("after the ribbon", "t06");
    await showDetails("t06");
    Object.assign(round.items[6], {disposition: "accepted", advice: [], decision: {disposition: "accepted", candidate: 1, note: "", decided_at: R.time(), current: true}, revision: 2});
    await tab.run(() => window.__checklistPage.move(1));
    page.change();
    await alone("after a decision", "t07");
  });

  test(`a live change keeps Details of its take, and when the take leaves the round nothing can be decided beside it (${width} px)`, {skip}, async () => {
    const round = await start(width);
    round.items[3].hint = "Look at the left hand.";
    page.change();
    await wait(700);
    await together("a change of the take itself", "t03");
    round.items.splice(3, 1);
    page.change();
    await tab.until("the round without the take", () => !document.querySelector('.card[data-item="t03"]'));
    await wait(900);
    const {marked, selected, decides} = await look(tab);
    assert.deepEqual([marked, selected, decides], [null, null, null]);
    await tab.run(() => document.getElementById("back").click());
    await wheel(tab, 700, over);
    await agrees("the next scroll chooses again");
  });
}

test("Details of another take opens in one step, and the takes stay where they are", {skip}, async () => {
  await start(1280);
  const placeOf = item => tab.run(id => Math.round(document.querySelector(`.card[data-item="${id}"]`).getBoundingClientRect().top), item);
  await wheel(tab, 200, over);
  await together("a nudge", "t03");
  const before = await placeOf("t04");
  await showDetails("t04");
  await together("Details of the next one", "t04");
  assert.ok(Math.abs(await placeOf("t04") - before) <= 2);
  await tab.run(() => document.querySelector('.card[data-item="t03"] header').click());
  await wait(500);
  assert.deepEqual([await details(), (await look(tab)).selected], [null, "t03"], "a press on another card");
});

test("Back moves nothing while the take of the strip is still on the screen", {skip}, async () => {
  await start(1280);
  const placeOf = () => tab.run(() => { const card = document.querySelector('.card[data-item="t03"]'), head = document.querySelector(".list-pane > .pane-head").getBoundingClientRect().bottom;
    return [Math.round(card.getBoundingClientRect().top), Math.round(card.querySelector('[data-key="item:t03"]').getBoundingClientRect().bottom - head)]; });
  await wheel(tab, (await placeOf())[1] + 40, {...over, step: 40});
  const [top, button] = await placeOf();
  assert.ok(button < 0, "the button that opened Details is above the window");
  assert.equal(await together("a little further", "t03"), "t03");
  await tab.run(() => document.getElementById("back").click());
  await alone("after Back", "t03");
  assert.ok(Math.abs((await placeOf())[0] - top) <= 2, `${top} became ${(await placeOf())[0]}`);
});

test("Back moves nothing while the take of the strip is still whole, also when another whole one stands nearer to the middle", {skip}, async () => {
  await open(players(clip, 9), {width: 1700, height: 1_700});
  await wheel(tab, 1_500, over);
  const {marked} = await agrees("two whole takes"), placeOf = () => look(tab).then(({all}) => all.find(({item}) => item === marked));
  await tab.run(() => document.querySelector('[data-key="round:about"]').click());
  await tab.until("Details of the round", () => document.getElementById("shell").dataset.view === "detail");
  await wait(400);
  await wheel(tab, (await placeOf()).top - 90, {...over, step: 40});
  const before = await look(tab), {top} = await placeOf();
  assert.ok(before.all.filter(({share}) => share >= .9).length >= 2, `two whole ones: ${JSON.stringify(before)}`);
  assert.deepEqual([before.marked, before.decides], [marked, marked], JSON.stringify(before));
  await tab.run(() => document.getElementById("back").click());
  await alone("after Back", marked);
  assert.ok(Math.abs((await placeOf()).top - top) <= 2, `${top} became ${(await placeOf()).top}`);
});

test("List and Directions follow the same rule", {skip}, async () => {
  const compass = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"], facing = players(clip, 8, at => ({facts: {character: "Juniper", animation_label: "Jump", direction: compass[at], take: 1}}));
  for (const [view, round, next, name] of [["list", players(clip, 40), "t01", "Player 00"], ["directions", facing, "t02", "Juniper · Jump · North · Take 1"]]) {
    await open(round, {hash: `&view=${view}`, width: 1280, height: 420});
    await agrees(`${view} before Details`, "t00");
    await page.key("i");
    await tab.until("Details", () => document.getElementById("shell").dataset.view === "detail");
    await wait(400);
    await together(`Details in ${view}`, "t00", name);
    await wheel(tab, 600, {x: 300, y: 300});
    await together(`${view} scrolled`, "t00", name);
    await tab.run(() => document.getElementById("back").click());
    await alone(`${view} after Back`, "t00");
    await page.key("i");
    await wait(500);
    await tab.run((shown, id) => (shown === "list" ? window.__checklistPage.move(1) : document.querySelector(`.cell-press[data-item="${id}"]`).click()), view, next);
    await alone(`${view}, another take`, next);
  }
});

test("a scroll that waits for the app chooses nothing once Details is open", {skip}, async () => {
  await open(players(clip, 9), {width: 1280, height: 800});
  await tab.run(() => { window.strip.follow = "later"; });
  await wheel(tab, 300, {...over, rest: 0});
  await tab.run(() => { window.strip.isScrolling = false; });
  await wait(300);
  await showDetails("t00");
  await wheel(tab, 900, over);
  await tab.run(() => { window.strip.follow = "yes"; });
  await wait(900);
  await together("the app is free again", "t00");
});

test("a real pause in the middle of a scroll is a rest: the take there counts, and then the next one", {skip}, async () => {
  await open(players(clip, 9), {width: 1280, height: 800});
  const steps = async way => { for (let at = 0; at < 6; at += 1) { await tab.send("Input.dispatchMouseEvent", {type: "mouseWheel", ...over, deltaX: 0, deltaY: way / 6}); await wait(16); } };
  await steps(await fromEdge(tab, "t02", 1.03, "in"));
  await endScroll(tab, 400);
  await agrees("the pause", "t02");
  await steps(await fromEdge(tab, "t04", 1.03, "in"));
  await endScroll(tab, 400);
  await agrees("the end", "t04");
});
