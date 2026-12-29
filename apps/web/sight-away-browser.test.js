import assert from "node:assert/strict";
import {test} from "node:test";
import {skip, wait} from "./testing/round-page.js";
import {ask, look, players, stripHost, useStrip, wheel} from "./testing/strip.js";

/* CL-1023: a take that is not on the screen cannot be decided, and the page knows the way back to it. */
let page, tab, clip, open, agrees;
useStrip(made => { ({page, tab, clip, open, agrees} = made); });
const until = (what, work, ...args) => tab.until(what, work, ...args);

test("while the page moves, or the app keeps its take for a note, nothing can be decided, and Show brings the take back", {skip}, async () => {
  await open();
  await tab.run(() => { window.strip.follow = "no"; });
  await wheel(tab, 240, {rest: 0});
  assert.equal((await look(tab)).decides, null, "the page moves");
  await wheel(tab, 2_500);
  const away = await look(tab);
  assert.deepEqual([away.marked, away.selected, away.decides], ["t00", "t00", null], "the take of the note stays, and it is not on the screen");
  await ask(tab, "show");
  await wait(300);
  await agrees("after Show", "t00");
  // The end of a note without any words of the owner: the app lets go, and the page looks again.
  await wheel(tab, 2_500);
  assert.equal((await look(tab)).decides, null);
  await tab.run(() => { window.strip.follow = "yes"; });
  await wait(400);
  assert.equal((await look(tab)).marked, "t00", "nothing moves before the app lets go");
  await ask(tab, "again");
  await wait(500);
  const {marked: next} = await agrees("after the note");
  assert.notEqual(next, "t00");
  await wheel(tab, -9_000, {step: 600});
  await agrees("back at the start", "t00");
  // A note with words of the owner: the app says nothing, and a menu that opens and closes is no scroll.
  await tab.run(() => { window.strip.follow = "no"; });
  await wheel(tab, 2_500);
  await tab.run(() => { window.strip.follow = "yes"; });
  // Quick details, and the menu of the round.
  for (const key of ["d", "o"]) {
    await page.key(key);
    assert.ok(await tab.run(() => Boolean(document.querySelector(":popover-open"))), key);
    await wait(200);
    await page.key("Escape");
    await wait(500);
    assert.equal((await look(tab)).marked, "t00", `the end of ${key}`);
  }
  await wheel(tab, 60);
  assert.notEqual((await agrees("the next scroll")).marked, "t00");
  await wheel(tab, -9_000, {step: 600});
  await agrees("at the start again", "t00");
  // A decision is on its way. The page asks again until the app has sent it.
  await tab.run(() => { window.strip.follow = "later"; });
  await wheel(tab, 2_500);
  assert.equal((await look(tab)).decides, null);
  await tab.run(() => { window.strip.follow = "yes"; });
  await wait(500);
  const {marked} = await agrees("after the decision was sent");
  assert.notEqual(marked, "t00");
});

test("menus, dialogs and Details of the owner keep the take, and the strip decides only what they show", {skip}, async () => {
  await open();
  await page.key("?");
  await until("the list of keys", () => document.querySelector("dialog[open]"));
  await tab.run(() => { document.getElementById("main").scrollTop += 1_500; });
  await wait(500);
  let seen = await look(tab);
  assert.deepEqual([seen.marked, seen.decides], ["t00", null], "behind a dialog nothing is chosen");
  await page.key("Escape");
  await wait(700);
  const {marked} = await agrees("the end of the dialog, without another scroll");
  await tab.run(id => document.querySelector(`[data-key="item:${id}"]`).click(), marked);
  await until("Details", () => document.getElementById("shell").dataset.view === "detail");
  await tab.run(() => { document.getElementById("main").style.display = "none"; });
  await wait(300);
  assert.equal((await look(tab)).decides, marked, "Details show the take itself");
  await tab.run(() => window.__checklistPage.move(1));
  await wait(300);
  seen = await look(tab);
  assert.notEqual(seen.selected, marked);
  assert.equal(seen.decides, null, "Details of another take");
  await tab.run(() => { document.getElementById("main").style.display = ""; });
  await ask(tab, "show");
  await wait(400);
  await agrees("after Show from Details", seen.selected);
});

test("a page that comes back to a kept place scrolls by itself, and that chooses nothing", {skip}, async () => {
  const place = JSON.stringify({round: "players", item: "t02", view: "cards", options: {}, anchors: [{item: "t08", top: 180}]});
  await open(players(clip), {host: {...stripHost, place}});
  await wait(700);
  const seen = await look(tab);
  assert.deepEqual([seen.marked, seen.selected, seen.decides], ["t02", "t02", null], "the owner's take, which is somewhere else");
  assert.ok(seen.all.some(({item}) => item === "t08"), JSON.stringify(seen));
  await wheel(tab, 60);
  const {marked} = await agrees("the first scroll of the owner");
  assert.ok(["t07", "t08"].includes(marked), marked);
});
