import assert from "node:assert/strict";
import {test} from "node:test";
import {can, choose, comeBack, compass, compassNow, inDirections, near, openLooks, page, place, proposals, shown, state, step, steps, tab, told, until, useReturns} from "./testing/return-page.js";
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
const comeBackWith = (rounds, place) => page.openRounds(rounds, {ready: "#list", host: {capabilities: can, place}});
const isLooking = () => tab.until("the search", words => document.querySelector("#list").textContent === words, lookingFor);
/** The pages of items that were asked for without a pause of more than half a second, for the whole time of `act`. A page waits one second between two parts. */
const partsOf = async act => {
  const parts = [];
  let {reads} = state, seen = cursors().length, last = 0;
  const look = () => {
    if (reads !== state.reads) [reads, seen] = [state.reads, 0]; // Another page was opened.
    const now = cursors().length;
    if (now === seen) return;
    if (performance.now() - last > 500) parts.push(0);
    parts[parts.length - 1] += now - seen;
    [seen, last] = [now, performance.now()];
  }, timer = setInterval(look, 5);
  try { await act(); } finally { clearInterval(timer); }
  look();
  return parts;
};
const picker = "[data-key='round:group']";
/** The choices of groups, and whether the choice has the focus. */
const choices = () => tab.run(where => { const pick = document.querySelector(where); return {names: [...pick?.options ?? []].map(one => one.textContent), hasFocus: Boolean(pick) && document.activeElement === pick}; }, picker);
/** A round with a last group behind page 33, and the page's own note after it learned all groups in the list view. */
const learned = async () => {
  const rounds = longRound(1_660, {});
  rounds[1].items.push(step("s1", "Soar", "N"));
  await openLooks(rounds);
  await page.press(".segments button", "List");
  await page.hit(picker);
  await until("all groups", async () => (await choices()).names.length === 210);
  await page.key("Escape");
  await until("the note", async () => JSON.parse((await told()).place).groups === 209);
  return {rounds, names: (await choices()).names};
};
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
  for (const row of [1_450, 1_451, 1_500, 1_501, 3_100]) {
    test(`a chosen group is found at row ${row} of a round${filter ? ", also when the filter hides all takes" : ""}`, {skip}, async () => {
      const rounds = longRound(row - 1, {w1: 1, w2: 2, w3: 3, w4: row + 2});
      await leaveWalk(rounds, filter);
      rounds[1].items.splice(1, 3);
      assert.equal(rounds[1].items.findIndex(({id}) => id === "w4") + 1, row);
      const parts = await partsOf(async () => {
        await comeBack(rounds);
        await until("the group", async () => (await compassNow()).title !== null);
      });
      assert.ok(Math.max(...parts) <= 30, `${parts} pages without a pause`);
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
  await comeBackWith(rounds, place);
  await isLooking();
  assert.deepEqual([await proposals(), await told(), await page.texts(".notice"), await page.texts("#main-heading"), await page.texts(".compass")], [[], null, [], ["Looks"], []]);
  assert.equal(Math.max(...cursors()), 1_400, "one part has 30 requests, and the last one is kept for a refused cursor");
  await until("the answer", async () => (await page.texts(".notice p")).length === 1);
  assert.deepEqual([await page.texts(".notice p"), Math.max(...cursors())], [["That group is no longer there. This is the current list."], 1_600]);
  assert.deepEqual([(await compassNow()).title, await page.current(), await proposals()], ["Bram · Run0", "r0", ["r0"]]);
});

test("a search goes on after a failed read and starts again after a change, and the owner can end it", {skip}, async () => {
  const rounds = longRound(1_620, {w1: 1, w2: 2, w3: 3, w4: 1_600});
  await leaveWalk(rounds);
  rounds[1].items.splice(1, 3);
  const {place} = await told();
  await comeBackWith(rounds, place);
  await isLooking();
  // The cursor of the next part is refused, and the read after it fails once.
  state.version += 1;
  state.failsOnce = "/items";
  await until("the group", async () => (await compassNow()).title === "Bram · Walk");
  assert.deepEqual([(await compassNow()).takes, await page.current(), await proposals(), await page.texts(".notice")], [["w4"], "w4", ["w4"], []]);
  // The same search again. This time the owner goes on with a filter.
  await comeBackWith(rounds, place);
  await isLooking();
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
    await comeBackWith(rounds, place);
    await isLooking();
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

for (const [view, first] of [["Cards", "r99"], ["List", "r85"]]) {
  test(`one part of the search has 30 pages for the item and the screen together, and proposes nothing, in ${view}`, {skip}, async () => {
    const rounds = longRound(100, {}), items = rounds[1].items, more = (count, name) => Array.from({length: count}, (_, at) => step(`${name}${at}`, `New${name}${Math.floor(at / 8)}`, compass[at % 8]));
    await openLooks(rounds);
    await page.press(".segments button", view);
    await until("the first item", async () => await page.current() === "r0");
    await tab.run(() => document.querySelector("[data-item=r5] [data-key='item:r5'], [data-item=r5]").click());
    await until("the chosen item", async () => await page.current() === "r5");
    await page.scroll(1);
    await until("the whole list", async () => (await shown()).length === 100);
    await page.scroll(1);
    await until("the note", async () => { const {item, anchors} = JSON.parse((await told()).place); return item === "r5" && Number(anchors[0]?.item.slice(1)) > 60; });
    const {anchors: [{item, top}]} = JSON.parse((await told()).place), early = [];
    assert.ok(await place(first) !== null);
    // The item is now 29 pages behind the start, and the screen 62 pages.
    items.splice(20, 0, ...more(1_650, "a"));
    items.unshift(...more(1_450, "b"));
    const parts = await partsOf(async () => {
      const {place: note} = await told();
      await page.openRounds(rounds, {ready: "#list", host: {capabilities: can, place: note}});
      await until("the screen", async () => {
        const now = await tab.run(words => ({isLooking: document.querySelector("#list").textContent === words, isEmpty: !document.querySelector("#list [data-item]"), asked: window.asked.filter(([kind]) => kind !== "place").map(([kind]) => kind)}), lookingFor);
        if (now.isEmpty) early.push(...now.asked);
        return !now.isEmpty;
      });
      await near(item, top, "the first item of the screen");
      // The groups come afterwards, with their own pauses.
      await until("all groups", async () => (await choices()).names.length > 13);
    });
    await wait(300);
    assert.deepEqual({early, item: await page.current(), proposals: await proposals(), tooLong: parts.filter(pages => pages > 30)}, {early: [], item: "r5", proposals: ["r5"], tooLong: []});
    assert.ok(parts.length >= 3, `${parts} pages`);
  });
}

test("the choice of groups gets the late ones while it is open, and keeps its order", {skip}, async () => {
  const {rounds, names} = await learned();
  await comeBack(rounds);
  await until("one part", async () => (await choices()).names.length > 150);
  const before = (await choices()).names;
  assert.ok(before.length < 210, "the last part is still to come");
  await page.hit(picker);
  assert.ok((await choices()).hasFocus);
  await until("the late groups", async () => (await choices()).names.length === 210);
  assert.deepEqual([(await choices()).names.slice(0, before.length), (await choices()).hasFocus], [before, true], "an open choice keeps its lines");
  await page.key("Escape");
  await page.hit("#main-heading");
  assert.deepEqual(await choices(), {names, hasFocus: false});
  await page.hit(picker);
  assert.deepEqual(await choices(), {names, hasFocus: true});
  await page.key("Escape");
  await choose("Bram · Soar");
  await until("the late group", async () => (await shown()).join() === "s1");
  // The last group is known from the start now. Those between come later, and stand behind it as long as the choice is open.
  await until("the note", async () => JSON.parse((await told()).place).group?.isChosen);
  await comeBack(rounds);
  await until("one part", async () => (await choices()).names.length > 150);
  await page.hit(picker);
  await until("the late groups", async () => (await choices()).names.length === 210);
  assert.notDeepEqual((await choices()).names, names);
  await page.key("Escape");
  await page.hit("#main-heading");
  assert.deepEqual([(await choices()).names, (await compassNow()).chosen, await shown()], [names, "Bram · Soar", ["s1"]]);
});

test("a press on the choice during the search or after a few known groups still brings all groups", {skip}, async () => {
  const {rounds, names} = await learned(), {place: own} = await told(), few = JSON.stringify({...JSON.parse(own), groups: 7});
  await comeBackWith(rounds, few);
  await until("the list", async () => (await choices()).names.length >= 8);
  await wait(1_200);
  assert.ok((await choices()).names.length < 20, "the page needs no more by itself");
  // A read that fails once goes on after a pause, also with the choice open.
  state.failsOnce = "/items";
  await page.hit(picker);
  await until("all groups", async () => (await choices()).names.length === 210);
  // The page still looks for the item. The groups wait, because both would read the same round on.
  const parts = await partsOf(async () => {
    await comeBackWith(rounds, JSON.stringify({...JSON.parse(own), item: "r1640", anchors: []}));
    await isLooking();
    await page.hit(picker);
    await until("all groups", async () => (await choices()).names.length === 210);
  });
  assert.ok(Math.max(...parts) <= 30, `${parts} pages without a pause`);
  assert.deepEqual([await proposals(), await page.texts(".notice")], [["r1640"], []]);
  await page.key("Escape");
  await page.hit("#main-heading");
  assert.deepEqual((await choices()).names, names);
});

test("the groups take only the room that the search left, and a press meanwhile asks for all of them", {skip}, async () => {
  const {rounds, names: [, ...names]} = await learned(), {place: own} = await told();
  const parts = await partsOf(async () => {
    // The item is on page 25. The page needs 195 groups, and those are behind page 30. Directions draws no long list, which would look like a pause.
    await comeBackWith(rounds, JSON.stringify({...JSON.parse(own), view: "directions", item: "r1200", anchors: [], groups: 195}));
    await until("the first groups", async () => (await choices()).names.length > 100);
    assert.ok((await choices()).names.length < 195);
    await page.hit(picker);
    await until("all groups", async () => (await choices()).names.length === 209);
  });
  assert.deepEqual([parts.filter(pages => pages > 30), await page.current(), await proposals()], [[], "r1200", ["r1200"]], `${parts} pages`);
  await page.key("Escape");
  await page.hit("#main-heading");
  assert.deepEqual((await choices()).names, names);
});

test("an item that the owner chooses during the search ends it", {skip}, async () => {
  const rounds = longRound(1_800, {});
  await comeBackWith(rounds, JSON.stringify({round: "looks", item: "r1640", view: "list", options: {}, setAside: null, group: null, picks: {}, groups: 0, anchors: []}));
  await isLooking();
  const isShown = await tab.run(() => {
    document.dispatchEvent(new KeyboardEvent("keydown", {key: "ArrowDown", bubbles: true}));
    return Boolean(document.querySelector("#list [data-item]"));
  });
  assert.ok(isShown, "the list is there at once");
  assert.deepEqual([await page.current(), await proposals()], ["r0", ["r0"]]);
  await wait(1_300);
  assert.deepEqual([await page.current(), await proposals(), await page.texts(".notice")], ["r0", ["r0"], []]);
});

test("a mark that no page can write starts no look through the round", {skip}, async () => {
  const rounds = longRound(1_620, {w1: 1, w2: 2, w3: 3});
  await leaveWalk(rounds);
  rounds[1].items.splice(1, 3);
  const {place} = await told(), note = JSON.parse(place), marked = mark => JSON.stringify({...note, group: {...note.group, mark}});
  for (const mark of ["invented", "1.1.1", "1.1.6", "zzzzzzz.zzzzzzz.0", "1z141z4.1.9", "01.1.9", "1.1.09", "1.1.786440"]) {
    await page.openRounds(rounds, {host: {capabilities: can, place: marked(mark)}});
    await until("the compass", async () => (await compassNow()).title === "Bram · Run0");
    assert.deepEqual([Math.max(...cursors()), await page.texts(".notice")], [0, []], mark);
  }
  // One that a page can write stands for a group that is gone. Only the end of the round tells that.
  await comeBackWith(rounds, marked("1z141z3.1z141z3.7"));
  await until("the answer", async () => (await page.texts(".notice p")).length === 1);
  assert.equal(Math.max(...cursors()), 1_600);
});

test("the choice of groups names those behind page 30 too", {skip}, async () => {
  const rounds = longRound(1_620, {w1: 1, w4: 1_610});
  await openLooks(rounds);
  await page.hit(picker);
  await until("one part", async () => (await compassNow()).groups.length > 150);
  assert.equal(Math.max(...cursors()), 1_400);
  await until("all groups", async () => (await compassNow()).groups.length === 1 + 1 + Math.ceil(1_620 / 8));
  await page.key("Escape");
  await page.hit("#main-heading");
  assert.deepEqual((await compassNow()).groups.slice(0, 4), ["Current list", "Bram · Run0", "Bram · Walk", "Bram · Run1"]);
});
