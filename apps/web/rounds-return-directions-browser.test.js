import assert from "node:assert/strict";
import {test} from "node:test";
import {can, choose, comeBack, compass, compassNow, inDirections, now, openLooks, page, place, proposals, shown, state, step, steps, tab, told, until, useReturns} from "./testing/return-page.js";
import {skip, wait} from "./testing/round-page.js";

/* CL-896: the same for Directions and the choice of a direction group. */
useReturns();

test("Directions come back with the chosen take that the filter only dims, and with the takes that the owner picked", {skip}, async () => {
  const rounds = steps(step("run", "Run", "N"), step("old", "Walk", "N", 1, "accepted"), step("new", "Walk", "N", 2), step("south-1", "Walk", "S", 1), step("south-2", "Walk", "S", 2));
  await openLooks(rounds);
  await page.tap("[data-key='filter:pending']");
  await until("the filter", async () => (await shown()).length === 4);
  await tab.run(() => { document.querySelector(".card[data-item=new] header").click(); });
  await inDirections();
  await page.tap("[data-key='take:south-1']");
  await page.tap("[data-key='take:old']");
  await until("the choice", async () => await page.current() === "old");
  const before = await compassNow();
  assert.deepEqual([before.title, before.takes, before.dim], ["Bram · Walk", ["old", "south-1"], ["old"]]);
  await comeBack(rounds);
  assert.deepEqual([await compassNow(), await page.current(), await page.texts(".notice"), await page.texts(".pill[aria-pressed=true]")], [before, "old", [], ["Waiting4"]]);
  assert.deepEqual(await proposals(), ["old"], "the strip gets the chosen take");
  // The current take is gone after the next drop. The compass keeps its group, and another take of it is the current one.
  const [walk] = rounds[1].items.splice(1, 1);
  await comeBack(rounds);
  assert.deepEqual([(await compassNow()).title, (await compassNow()).takes, await page.current()], ["Bram · Walk", ["new", "south-1"], "new"]);
  rounds[1].items.splice(1, 0, walk);
  // A filter that nothing matches leaves no current item. The compass still has a group, and nothing in it is chosen.
  await openLooks(rounds);
  await page.tap("[data-key='filter:needs_look']");
  await until("the empty list", async () => (await page.texts(".empty")).length === 1);
  await inDirections();
  for (const what of ["before", "after"]) {
    assert.deepEqual([(await compassNow()).title, (await compassNow()).takes, await page.current()], ["Bram · Run", ["run"], null], what);
    if (what === "before") await comeBack(rounds);
  }
});

test("a compass in a low window keeps its place on the screen", {skip}, async () => {
  const rounds = steps(...compass.map(direction => step(direction, "Walk", direction))), small = {width: 640, height: 440};
  await openLooks(rounds, small);
  await inDirections();
  await tab.run(() => { for (const node of [document.scrollingElement, document.querySelector("#main")]) node.scrollTop = 1e4; });
  await tab.run(() => { document.querySelector(".cell-press[data-item=S]").click(); });
  const south = () => tab.run(() => document.querySelector(".cell[data-place=S]").getBoundingClientRect().top), top = await south();
  await until("the note", async () => { const {item, anchors} = JSON.parse((await told()).place); return item === "S" && anchors.length > 0; });
  assert.ok(await tab.run(() => Math.max(document.scrollingElement.scrollTop, document.querySelector("#main").scrollTop)) > 100, "the window is low enough to scroll");
  await comeBack(rounds, small);
  await until("the place of South", async () => Math.abs(await south() - top) <= 1.5);
  assert.equal(await page.current(), "S");
  // Newer takes make the row above the window higher, where the chosen take is now. What the owner sees stays.
  await tab.run(() => { window.dispatchEvent(new Event("pointerdown")); document.querySelector(".cell-press[data-item=N]").click(); }); // A real press ends the hold.
  await until("the note of North", async () => JSON.parse((await told()).place).item === "N");
  assert.ok(await tab.run(() => document.querySelector(".cell[data-place=N]").getBoundingClientRect().bottom) < 0, "North is above the window");
  rounds[1].items.push(step("S-new", "Walk", "S", 2), step("N-new", "Walk", "N", 2));
  await comeBack(rounds, small);
  await until("the place again", async () => Math.abs(await south() - top) <= 1.5);
  assert.deepEqual([await page.current(), (await compassNow()).takes.filter(item => /^[NS](-|$)/.test(item))], ["N", ["N", "S-new"]]);
});

test("all groups can be chosen again, by the names that they have now", {skip}, async () => {
  const items = [step("r", "Run", "N"), step("w1", "Walk", "N"), step("w2", "Walk", "E"), step("f", "Fly", "N", 1, "accepted")], rounds = steps(...items), all = ["Bram · Run", "Bram · Walk", "Bram · Fly"];
  await openLooks(rounds);
  await inDirections();
  await choose("Bram · Walk");
  await until("the group", async () => (await compassNow()).title === "Bram · Walk");
  assert.deepEqual((await compassNow()).groups, all);
  await comeBack(rounds);
  await until("all groups", async () => (await compassNow()).groups.length === 3);
  assert.deepEqual(await compassNow(), {title: "Bram · Walk", groups: all, chosen: "Bram · Walk", takes: ["w1", "w2"], dim: []});
  // The take that stood for the group belongs to another one now. The group of the owner stays.
  await tab.run(() => { document.querySelector(".cell-press[data-item=w2]").click(); });
  await until("the note", async () => { const {item, group} = JSON.parse((await told()).place); return item === "w2" && group.items.includes("w1"); });
  items[1].facts.animation_label = "Run";
  await comeBack(rounds);
  await until("all groups", async () => (await compassNow()).groups.length === 3);
  assert.deepEqual([(await compassNow()).title, (await compassNow()).chosen, (await compassNow()).takes], ["Bram · Walk", "Bram · Walk", ["w2"]]);
  items[1].facts.animation_label = "Walk";
  // During the next drop an agent renames the action.
  for (const one of [items[1], items[2]]) one.facts.animation_label = "Jump";
  await comeBack(rounds);
  await until("the new name", async () => (await compassNow()).groups.length === 3);
  assert.deepEqual(await compassNow(), {title: "Bram · Jump", groups: ["Bram · Run", "Bram · Jump", "Bram · Fly"], chosen: "Bram · Jump", takes: ["w1", "w2"], dim: []});
  // The take that stood for the group is gone. Another one of the group stands for it.
  await tab.run(() => { document.querySelector(".cell-press[data-item=w2]").click(); });
  await until("the note", async () => JSON.parse((await told()).place).item === "w2");
  rounds[1].items.splice(1, 1);
  await comeBack(rounds);
  await until("the groups", async () => (await compassNow()).groups.length === 3);
  assert.deepEqual([(await compassNow()).title, (await compassNow()).takes, await page.current(), await page.texts(".notice")], ["Bram · Jump", ["w2"], "w2", []]);
  // Now the whole group is gone.
  rounds[1].items.splice(1, 1);
  await comeBack(rounds);
  assert.deepEqual(await page.texts(".notice p"), ["That group is no longer there. This is the current list."]);
  assert.deepEqual((await compassNow()).groups, ["Bram · Run", "Bram · Fly"]);
});

test("a group with a name of any length comes back with the chosen take", {skip}, async () => {
  const long = `Walk ${"jump and turn ".repeat(580).trim()}`, rounds = steps(step("r", "Run", "N"), step("w1", long, "N"), step("w2", long, "E"));
  await openLooks(rounds);
  await inDirections();
  await choose(`Bram · ${long}`);
  await until("the group", async () => (await compassNow()).takes.join() === "w1,w2");
  await tab.run(() => { document.querySelector(".cell-press[data-item=w2]").click(); });
  await wait(300);
  const before = await compassNow();
  await comeBack(rounds);
  assert.deepEqual([(await compassNow()).takes, await page.current(), await proposals(), await page.texts(".notice")], [["w1", "w2"], "w2", ["w2"], []]);
  assert.deepEqual(await compassNow(), before);
});

for (const [name, view, filter] of [["in Directions", "Directions", null], ["in Directions under a filter that hides all takes", "Directions", "needs_look"], ["in Cards", "Cards", null]]) {
  test(`a chosen group stays when its current take is gone, ${name}`, {skip}, async () => {
    const walks = ["N", "E", "S", "W", "NE", "SW"].map((direction, at) => step(`w${at + 1}`, "Walk", direction)), rounds = steps(step("r", "Run", "N"), ...walks, step("f", "Fly", "N"));
    await openLooks(rounds);
    if (view === "Directions") await inDirections();
    await choose("Bram · Walk");
    const chosen = async () => (await compassNow()).chosen, takes = async () => (view === "Cards" ? shown() : (await compassNow()).takes.sort());
    await until("the group", async () => (await takes()).join() === "w1,w2,w3,w4,w5,w6");
    if (filter) await page.tap(`[data-key='filter:${filter}']`);
    await until("the first take", async () => await page.current() === "w1");
    await wait(300);
    // First only the current take goes, and then each one that the note can name.
    for (const [gone, left] of [[1, ["w2", "w3", "w4", "w5", "w6"]], [4, ["w6"]]]) {
      rounds[1].items.splice(1, gone);
      await comeBack(rounds);
      assert.deepEqual([await chosen(), await takes(), await page.texts(".notice")], ["Bram · Walk", left, []], `${gone} gone`);
      const now = await page.current();
      assert.ok(left.includes(now), `${now} is current`);
      assert.deepEqual(await proposals(), [now]);
      await until("all groups", async () => (await compassNow()).groups.filter(group => group !== "Current list").join() === "Bram · Run,Bram · Walk,Bram · Fly");
    }
  });
}

test("a filter hides no group from the choice, and a list view of a group keeps the others too", {skip}, async () => {
  const rounds = steps(step("r", "Run", "N"), step("w", "Walk", "N"), step("f", "Fly", "N", 1, "accepted")), all = ["Current list", "Bram · Run", "Bram · Walk", "Bram · Fly"];
  await openLooks(rounds);
  await choose("Bram · Walk");
  await until("the group", async () => (await shown()).join() === "w");
  await page.tap("[data-key='filter:pending']");
  await until("the filter", async () => (await page.texts(".pill[aria-pressed=true]"))[0].startsWith("Waiting"));
  await comeBack(rounds);
  await until("all groups", async () => (await compassNow()).groups.length === 4);
  assert.deepEqual([(await compassNow()).groups, (await compassNow()).chosen, await shown()], [all, "Bram · Walk", ["w"]]);
  // The page before had not seen more groups than this one, so nothing is read for them.
  await choose("Current list");
  await until("the list", async () => (await shown()).length === 2);
  await page.openRounds(rounds, {host: {capabilities: can, place: JSON.stringify({...JSON.parse((await told()).place), groups: 0})}});
  assert.equal(state.views.filter(view => !view.dispositions?.length).length, 0);
});
