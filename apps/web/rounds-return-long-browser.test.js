import assert from "node:assert/strict";
import {test} from "node:test";
import {can, choose, comeBack, compass, compassNow, inDirections, looks, openLooks, page, place, proposals, shown, state, step, steps, tab, told, until, useReturns} from "./testing/return-page.js";
import {skip, wait} from "./testing/round-page.js";

/* CL-896: the same in a round of more than 30 pages, where the page looks in parts. */
useReturns();

/** A round of more than 30 pages: eight unrelated takes for each action, and the Walk takes at the places that `walks` names. */
const longRound = (count, walks) => {
  const items = Array.from({length: count}, (_, at) => step(`r${at}`, `Run${Math.floor(at / 8)}`, compass[at % 8]));
  for (const [id, at] of Object.entries(walks)) items.splice(at, 0, step(id, "Walk", {w1: "N", w2: "E", w3: "S", w4: "W"}[id]));
  return steps(...items);
};
const lookingFor = "Looking for the place that you had open…";
/** The rows from which the whole round was asked for, whatever the list shows. */
const cursors = () => state.reads.filter(read => /^rounds\/looks\/items\?/.test(read)).map(read => Number(/cursor=\d+-(\d+)/.exec(read)?.[1] ?? 0));
const leaveWalk = async (rounds, filter) => {
  await openLooks(rounds);
  await inDirections();
  await choose("Bram · Walk");
  await until("the group", async () => (await compassNow()).title === "Bram · Walk");
  if (filter) await page.tap(`[data-key='filter:${filter}']`);
  await until("the first take", async () => await page.current() === "w1");
  await until("the note", async () => { const {item, group, options} = JSON.parse((await told()).place); return item === "w1" && group?.isChosen && options.disposition === (filter ?? ""); });
};

for (const filter of [null, "needs_look"]) {
  for (const row of [1_500, 1_501, 3_100]) {
    test(`a chosen group is found at row ${row} of a round${filter ? ", also when the filter hides all takes" : ""}`, {skip}, async () => {
      const rounds = longRound(row - 1, {w1: 1, w2: 2, w3: 3, w4: row + 2});
      await leaveWalk(rounds, filter);
      rounds[1].items.splice(1, 3);
      assert.equal(rounds[1].items.findIndex(({id}) => id === "w4") + 1, row);
      await comeBack(rounds);
      await until("the group", async () => (await compassNow()).title !== null);
      assert.deepEqual([(await compassNow()).title, (await compassNow()).chosen, (await compassNow()).takes, (await compassNow()).dim], ["Bram · Walk", "Bram · Walk", ["w4"], filter ? ["w4"] : []]);
      assert.deepEqual([await page.current(), await proposals(), await page.texts(".notice"), await page.texts(".pill[aria-pressed=true]")], ["w4", ["w4"], [], [filter ? "Needs look0" : "All1"]]);
      assert.equal(Math.max(...cursors()), Math.floor((row - 1) / 50) * 50, "nothing is read behind the take");
    });
  }
}

test("a group is only gone when the whole round was read, and until then the page claims nothing", {skip}, async () => {
  const rounds = longRound(1_620, {w1: 1, w2: 2, w3: 3});
  await leaveWalk(rounds);
  rounds[1].items.splice(1, 3);
  const {place} = await told();
  await page.openRounds(rounds, {ready: "#list", host: {capabilities: can, place}});
  await tab.until("the search", words => document.querySelector("#list").textContent === words, lookingFor);
  assert.deepEqual([await proposals(), await told(), await page.texts(".notice"), await page.texts("#main-heading"), await page.texts(".compass")], [[], null, [], ["Looks"], []]);
  assert.equal(Math.max(...cursors()), 1_450, "one part has 30 pages");
  await until("the answer", async () => (await page.texts(".notice p")).length === 1);
  assert.deepEqual([await page.texts(".notice p"), Math.max(...cursors())], [["That group is no longer there. This is the current list."], 1_600]);
  assert.deepEqual([(await compassNow()).title, await page.current(), await proposals()], ["Bram · Run0", "r0", ["r0"]]);
});

test("a search goes on after a failed read and starts again after a change, and the owner can end it", {skip}, async () => {
  const rounds = longRound(1_620, {w1: 1, w2: 2, w3: 3, w4: 1_600});
  await leaveWalk(rounds);
  rounds[1].items.splice(1, 3);
  const {place} = await told(), looking = () => tab.until("the search", words => document.querySelector("#list").textContent === words, lookingFor);
  await page.openRounds(rounds, {ready: "#list", host: {capabilities: can, place}});
  await looking();
  // The cursor of the next part is refused, and the read after it fails once.
  state.version += 1;
  state.failsOnce = "/items";
  await until("the group", async () => (await compassNow()).title === "Bram · Walk");
  assert.deepEqual([(await compassNow()).takes, await page.current(), await proposals(), await page.texts(".notice")], [["w4"], "w4", ["w4"], []]);
  // The same search again. This time the owner goes on with a filter.
  await page.openRounds(rounds, {ready: "#list", host: {capabilities: can, place}});
  await looking();
  await page.press(".segments button", "Cards");
  await page.tap("[data-key='round:options']");
  await tab.run(() => { const sort = document.querySelector("[data-key='option:sort']"); sort.value = "-title"; sort.dispatchEvent(new Event("change")); });
  await until("the list", async () => (await shown()).length === 50);
  const reads = state.reads.length;
  await wait(1_300);
  assert.deepEqual([(await shown())[0], await page.texts(".notice"), state.reads.length], ["w4", [], reads], "the search does not come back");
});

test("an item and a place far down in a long list come back too", {skip}, async () => {
  // The chosen item and the screen are at two places, and both are further than one part.
  const rounds = longRound(1_800, {}), note = {round: "looks", item: "r1640", view: "list", options: {}, setAside: null, group: null, picks: {}, groups: 0, anchors: [{item: "r1700", top: 300}]};
  const comes = async place => {
    await page.openRounds(rounds, {ready: "#list", host: {capabilities: can, place}});
    await tab.until("the search", words => document.querySelector("#list").textContent === words, lookingFor);
    assert.deepEqual([await proposals(), await told()], [[], null]);
    const {anchors} = JSON.parse(place), {item, top} = anchors[0];
    await until("the place", async () => Math.abs(await tab.run(id => document.querySelector(`tr[data-item="${id}"]`)?.getBoundingClientRect().top ?? -1e6, item) - top) <= 1.5);
    assert.deepEqual([await page.current(), await proposals(), await page.texts(".notice")], ["r1640", ["r1640"], []]);
  };
  await comes(JSON.stringify(note));
  await until("the page's own note", async () => await told() !== null);
  const own = (await told()).place;
  assert.deepEqual([JSON.parse(own).item, JSON.parse(own).anchors.map(({item}) => item)], ["r1640", ["r1700"]]);
  await comes(own);
});

test("the choice of groups names those behind page 30 too", {skip}, async () => {
  const rounds = longRound(1_620, {w1: 1, w4: 1_610});
  await openLooks(rounds);
  await tab.run(() => { document.querySelector("[data-key='round:group']").dispatchEvent(new Event("focus")); });
  await until("one part", async () => (await compassNow()).groups.length > 180);
  assert.equal(Math.max(...cursors()), 1_450);
  await until("all groups", async () => (await compassNow()).groups.length === 1 + 1 + Math.ceil(1_620 / 8));
  assert.deepEqual((await compassNow()).groups.slice(0, 4), ["Current list", "Bram · Run0", "Bram · Walk", "Bram · Run1"]);
});
