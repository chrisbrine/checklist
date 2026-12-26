import assert from "node:assert/strict";
import {test} from "node:test";
import {crc32, deflateSync} from "node:zlib";
import {noteBytes, noteOf, readNote} from "./place-note.js";
import {R, skip, useRounds, wait} from "./testing/round-page.js";

/* CL-896: a desktop app builds the page again when its dropped connection comes back. The new page has an empty storage and gets only what the old
 * one told the app about its place. The owner must find the round, the filter, the item and the place on the screen as they were. */
function png(width, height) {
  const part = (type, bytes) => {
    const body = Buffer.concat([Buffer.from(type), bytes]), size = Buffer.alloc(4), sum = Buffer.alloc(4);
    size.writeUInt32BE(bytes.length);
    sum.writeUInt32BE(crc32(body));
    return Buffer.concat([size, body, sum]);
  };
  const head = Buffer.alloc(13);
  head.writeUInt32BE(width);
  head.writeUInt32BE(height, 4);
  head.set([8, 0], 8);
  return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), part("IHDR", head), part("IDAT", deflateSync(Buffer.alloc((width + 1) * height, 90))), part("IEND", Buffer.alloc(0))]);
}
let page, tab, state, bytes;
useRounds(made => { ({page, tab, state, bytes} = made); }, () => ({"tall.png": png(200, 400), "wide.png": png(400, 200)}));

const shapes = ["tall.png", "wide.png", "sheet.png"], can = ["strip", "place"];
/** Cards of three heights. Three pictures share the width of a card, so it gets its height only when they are there. */
const look = (at, disposition = "pending", more = {}) => R.item(`i${at}`, {title: `Card ${String(at).padStart(3, "0")}`, disposition, candidates: 3,
  files: [1, 2, 3].map(candidate => R.file(shapes[at % 3], bytes(shapes[at % 3]), {id: `f${at}-${candidate}`, file: {candidate}})), ...more});
const looks = (count = 24, more = {}) => R.round("looks", {title: "Looks", type: R.stillType, items: Array.from({length: count}, (_, at) => look(at, at % 4 ? "pending" : "accepted")), ...more});
const newer = () => R.round("newer", {title: "Newer", type: R.stillType, items: [look(200), look(201)]});
const until = async (what, done) => { for (const start = Date.now(); !await done(); await wait(20)) assert.ok(Date.now() - start < 8_000, what); };
const shown = () => tab.run(() => [...document.querySelectorAll(":is(.card, tr)[data-item]")].map(node => node.dataset.item));
const place = item => tab.run(id => document.querySelector(`:is(.card, tr)[data-item="${id}"]`)?.getBoundingClientRect().top ?? null, item);
const told = () => tab.run(() => window.asked.filter(([kind]) => kind === "place").at(-1)?.[1] ?? null);
const now = async () => ({title: await page.texts("#main-heading"), pill: await page.texts(".pill[aria-pressed=true]"), item: await page.current(), notices: await page.texts(".notice p")});
/** Every picture on the screen has its own shape. The page loads one when a fifth of it is in view. */
const settled = () => tab.until("the pictures on the screen", () => [...document.querySelectorAll(".card .take-stage")].every(stage => {
  const {top, bottom, height} = stage.getBoundingClientRect(), pane = document.querySelector("#main").getBoundingClientRect();
  return Math.min(bottom, pane.bottom) - Math.max(top, pane.top) < height / 4 || [...stage.querySelectorAll("img")].every(image => image.naturalWidth > 0);
}));
const scrollTo = async (item, top) => {
  await tab.run((id, wanted) => { document.querySelector("#main").scrollTop += document.querySelector(`[data-item="${id}"]`).getBoundingClientRect().top - wanted; }, item, top);
  await settled();
  await tab.run((id, wanted) => { document.querySelector("#main").scrollTop += document.querySelector(`[data-item="${id}"]`).getBoundingClientRect().top - wanted; }, item, top);
  await until("the told place", async () => JSON.parse((await told())?.place ?? "{}").anchors?.some(one => Math.abs(one.top - top) <= 1));
};
/** What the app does after a dropped connection: a new page, an empty storage, and the note of the page before. */
const comeBack = async (rounds, options = {}) => {
  const note = await told();
  assert.equal(note.project_id, "project-one");
  await page.openRounds(rounds, {...options, host: {capabilities: can, place: note.place}});
  return note.place;
};
const openLooks = async (rounds, options = {}) => {
  await page.openRounds(rounds, {...options, host: {capabilities: can}});
  assert.deepEqual((await now()).title, ["Newer"], "the newest round that waits opens first");
  await page.tap("[data-key='round:choose']");
  await page.tap(".pop.rounds [data-key='round:looks']");
  await tab.until("the round", () => document.querySelector("#main-heading").textContent === "Looks");
};
const near = async (item, before, what) => { const after = await place(item); assert.ok(after !== null && Math.abs(after - before) <= 1.5, `${what}: ${item} stood at ${before} and stands at ${after}`); };

test("after a dropped connection the page has the same round, filter, item and place, also when its pictures come late", {skip}, async () => {
  const rounds = [newer(), looks()];
  await openLooks(rounds);
  await page.tap("[data-key='filter:pending']");
  await until("the filtered list", async () => (await shown()).length === 18);
  await tab.run(() => { document.querySelector(".card[data-item=i13] header").click(); });
  await scrollTo("i14", -90);
  const before = await now(), places = await Promise.all(["i13", "i14", "i15"].map(place));
  assert.deepEqual(before, {title: ["Looks"], pill: ["Waiting18"], item: "i13", notices: []});
  await comeBack(rounds, {state: {delay: 250}});
  assert.deepEqual(await now(), before);
  await settled();
  await wait(100);
  for (const [at, item] of ["i13", "i14", "i15"].entries()) await near(item, places[at], "after the pictures came");
  // The app has the place again, so another drop right now loses nothing either.
  assert.deepEqual(JSON.parse((await told()).place).round, "looks");
  // The filter was saved by its review type. The other round of the type starts with it, as before the drop.
  assert.equal(await tab.run(() => JSON.parse(localStorage.getItem("checklist.media.lists.v1"))['["project-one","looks"]'].disposition), "pending");
});

test("the end of a long list, a wheel and a second drop keep their place", {skip}, async () => {
  const rounds = [newer(), looks(130)];
  await openLooks(rounds);
  for (const count of [100, 130]) {
    await page.scroll(1);
    await until(`${count} items`, async () => (await shown()).length >= count);
  }
  await tab.run(() => { document.querySelector("#main").scrollTop = 1e7; });
  await settled();
  await tab.run(() => { document.querySelector("#main").scrollTop = 1e7; });
  await wait(300);
  const before = await place("i129"), item = await page.current();
  await comeBack(rounds, {state: {delay: 150}});
  await settled();
  await until("the last card", async () => Math.abs(await place("i129") - before) <= 1.5);
  assert.deepEqual([await page.current(), await page.texts(".notice")], [item, []]);
  await comeBack(rounds);
  await settled();
  await until("the last card again", async () => Math.abs(await place("i129") - before) <= 1.5);
  // Now the owner scrolls. The page never pulls back to the old place, also not when a picture changes its height.
  await tab.send("Input.dispatchMouseEvent", {type: "mouseWheel", x: 600, y: 500, deltaX: 0, deltaY: -900});
  await until("the scroll", async () => await place("i129") - before > 700);
  await settled();
  await wait(200);
  assert.ok(await place("i129") - before > 600, "the owner's own scroll counts");
});

test("what changed during the drop moves neither the owner's item nor the filter, and a round that is gone gives way", {skip}, async () => {
  const round = looks(), rounds = [newer(), round];
  await openLooks(rounds);
  await page.tap("[data-key='filter:pending']");
  await until("the filtered list", async () => (await shown()).length === 18);
  await tab.run(() => { document.querySelector(".card[data-item=i13] header").click(); });
  await scrollTo("i13", 260);
  const above = await place("i11");
  // The item itself was decided somewhere else. The one above it keeps its place, as after a live change.
  round.items[13].disposition = "accepted";
  round.items[2].disposition = "accepted";
  const note = await comeBack(rounds);
  await until("the shorter list", async () => (await shown()).length === 16);
  await settled();
  await near("i11", above, "the item above");
  assert.deepEqual(await now(), {title: ["Looks"], pill: ["Waiting16"], item: null, notices: []});
  assert.equal(await tab.run(() => window.asked.some(([kind]) => kind === "selection")), false, "nothing is proposed for an item that the list does not show");
  await page.tap("[data-key='filter:pending']");
  await until("all items", async () => (await shown()).length === 24);
  assert.equal(await page.current(), "i13", "it is still the owner's item");
  // The item is deleted during the next drop. The first one of the screen takes its place, and nothing on the screen moves.
  await until("the note", async () => JSON.parse((await told()).place).item === "i13");
  await scrollTo("i12", 200);
  const [{item: first, top}] = JSON.parse((await told()).place).anchors.filter(({item}) => item !== "i13");
  round.items.splice(13, 1);
  await comeBack(rounds);
  await settled();
  assert.deepEqual([await page.current(), await page.texts(".notice")], [first, []]);
  await near(first, top, "the first item of the screen");
  await page.openRounds([newer()], {host: {capabilities: can, place: note}});
  assert.deepEqual(await now(), {title: ["Newer"], pill: ["All2"], item: "i200", notices: ["The round that you had open is no longer available. This is the next one."]});
});

test("a first read that fails after the drop is made up by itself at the same place", {skip}, async () => {
  const rounds = [newer(), looks()];
  await openLooks(rounds);
  await page.tap("[data-key='filter:pending']");
  await until("the filtered list", async () => (await shown()).length === 18);
  await scrollTo("i14", -40);
  const before = await now(), top = await place("i14"), note = (await told()).place;
  await page.openRounds(rounds, {ready: "#list .warning", state: {failsReads: 503}, host: {capabilities: can, place: note}});
  assert.equal(await told(), null, "a page without a round has no place to tell, so the app keeps the old one");
  state.failsReads = null;
  await until("the round", async () => (await shown()).length === 18);
  await settled();
  assert.deepEqual(await now(), before);
  await near("i14", top, "after the failed read");
  // Another round that cannot be read is not where the owner is. The page still shows this one.
  state.failsReads = 503;
  await page.tap("[data-key='round:choose']");
  await page.tap(".pop.rounds [data-key='round:newer']");
  await tab.until("the failed read", () => /unavailable/.test(document.querySelector("#status").textContent));
  await page.scroll(0);
  await wait(300);
  assert.equal(JSON.parse((await told()).place).round, "looks");
});

test("the list view, a direction group and a filter that rests come back too", {skip}, async () => {
  const walk = (at, action) => R.item(`w${at}`, {title: `Take ${at}`, disposition: at % 3 ? "pending" : "accepted", facts: {character: "Bram", animation_label: action, direction: "N", take: at + 1}, files: [R.file("sheet.png", bytes("sheet.png"), {id: `w${at}`})]});
  const rounds = [newer(), R.round("looks", {title: "Looks", items: Array.from({length: 30}, (_, at) => walk(at, at < 20 ? "Walk" : "Run"))})];
  await openLooks(rounds);
  await page.press(".segments button", "List");
  await tab.run(() => { const pick = document.querySelector("[data-key='round:group']"); pick.value = [...pick.options].find(one => one.textContent === "Bram · Walk").value; pick.dispatchEvent(new Event("change")); });
  await until("the group", async () => (await shown()).length === 20);
  await tab.run(() => { document.querySelector("tr[data-item=w11]").click(); });
  await until("the choice", async () => await page.current() === "w11");
  const group = () => tab.run(() => document.querySelector("[data-key='round:group']").selectedOptions[0].textContent), top = await place("w11");
  await comeBack(rounds);
  assert.deepEqual([await shown(), await page.current(), await group(), await page.texts(".notice")], [Array.from({length: 20}, (_, at) => `w${at}`), "w11", "Bram · Walk", []]);
  await near("w11", top, "the row");
  // A saved filter rests, because a link asked for an item that it hides. After the drop it still rests and is still saved.
  await page.openRounds(rounds, {saved: {'["project-one","takes"]': {disposition: "accepted"}}, hash: "&round=looks&item=w1", host: {capabilities: can}});
  const resting = await now();
  assert.deepEqual([resting.item, await page.texts(".notice button")], ["w1", ["Use saved filter"]]);
  await comeBack(rounds);
  assert.deepEqual(await now(), resting);
  await page.press(".notice button", "Use saved filter");
  await until("the saved filter", async () => (await shown()).length === 10);
});

test("details leave the place alone, a note that no page wrote counts as none, and a browser tells nothing", {skip}, async () => {
  const rounds = [newer(), looks()];
  await openLooks(rounds);
  await scrollTo("i9", 120);
  await tab.run(() => { document.querySelector(".card[data-item=i9] [data-key='item:i9']").click(); });
  await until("the item in the note", async () => JSON.parse((await told()).place).item === "i9");
  assert.ok(JSON.parse((await told()).place).anchors.length > 0);
  for (const place of ["", "{", "null", "[]", '{"round":7}', '{"round":""}']) {
    await page.openRounds(rounds, {host: {capabilities: can, place}});
    assert.deepEqual([(await now()).title, await page.current()], [["Newer"], "i200"], place);
  }
  const odd = {round: "looks", item: 5, view: "wall", options: {disposition: "every", columns: "x"}, setAside: 3, group: {key: 1}, anchors: [{item: "i7", top: "low"}, null, {item: "gone", top: 4}]};
  await page.openRounds(rounds, {host: {capabilities: can, place: JSON.stringify(odd)}});
  assert.deepEqual(await now(), {title: ["Looks"], pill: ["All24"], item: "i1", notices: []});
  await page.openRounds(rounds, {host: {capabilities: ["strip"]}});
  assert.equal(await told(), null, "an app that does not keep places is not asked to");
  assert.deepEqual(tab.problems, []);
});

const walkers = ["Bram", "Posy"], compass = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
/** A take of a direction group. */
const step = (id, action, direction, take = 1, disposition = "pending") => R.item(id, {title: id, disposition, facts: {character: walkers[0], animation_label: action, direction, take},
  files: [R.file("sheet.png", bytes("sheet.png"), {id: `file-${id}`})]});
const steps = (...items) => [newer(), R.round("looks", {title: "Looks", items})];
const choose = title => tab.run(name => {
  const pick = document.querySelector("[data-key='round:group']");
  pick.value = [...pick.options].find(one => one.textContent === name).value;
  pick.dispatchEvent(new Event("change"));
}, title);
const inDirections = async () => {
  await page.press(".segments button", "Directions");
  await tab.until("the compass", () => document.querySelector(".compass"));
};
/** What the compass shows: its name, the choices of groups, the chosen one, and the take of each direction. */
const compassNow = () => tab.run(() => {
  const pick = document.querySelector("[data-key='round:group']");
  return {title: document.querySelector(".hub h2")?.textContent ?? null, groups: [...pick?.options ?? []].map(one => one.textContent), chosen: pick?.selectedOptions[0]?.textContent ?? null,
    takes: [...document.querySelectorAll(".cell-press")].map(node => node.dataset.item), dim: [...document.querySelectorAll(".cell.dim .cell-press")].map(node => node.dataset.item)};
});
const proposals = () => tab.run(() => window.asked.filter(([kind]) => kind === "selection").map(([, args]) => args.item_id));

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

test("a note always fits, and what the owner looks at is the last thing to go", () => {
  const id = (name, bytes = 512) => name.padEnd(bytes, "x"), columns = Array.from({length: 8}, (_, at) => id(`column-${at}`)), rows = Array.from({length: 9}, (_, at) => ({id: id(`take-${at}`)}));
  const place = {roundId: id("round"), currentId: id("item"), view: "directions", options: {disposition: "pending", sort: `field:${id("sort")}`, group: id("group"), subgroup: id("subgroup"), suggestions: "has", columns, hasNote: true},
    setAside: null, group: {key: "k".repeat(200_000), title: "t".repeat(200_000), item: rows[0].id}, compass: {rows}, rows: [], pickedTakes: new Map(["N", "NE", "E", "SE", "S", "SW", "W", "NW"].map((code, at) => [code, rows[at].id])), catalog: new Map()};
  const anchors = rows.slice(0, 4).map((row, at) => ({item: row.id, top: at + 0.123456789})), text = noteOf(place, anchors), note = readNote(text);
  assert.ok(new TextEncoder().encode(text).byteLength <= noteBytes);
  assert.deepEqual([note.round, note.item, note.view, note.anchors, note.group.isChosen, note.group.items], [place.roundId, place.currentId, "directions", anchors, true, [rows[0].id, rows[1].id]]);
  assert.deepEqual([note.options.disposition, note.options.suggestions, note.options.hasNote], ["pending", "has", true]);
  // A usual note keeps everything.
  const usual = readNote(noteOf({...place, options: {...place.options, columns: ["mood"], sort: "title", group: "kind", subgroup: ""}, pickedTakes: new Map([["N", "a"]])}, anchors.slice(0, 1)));
  assert.deepEqual([usual.options.columns, [...usual.picks]], [["mood"], [["N", "a"]]]);
});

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

test("a note that is not whole never keeps the page from opening, asks for little and brings nothing unknown along", {skip}, async () => {
  const rounds = [newer(), looks()], good = {round: "looks", item: "i5", view: "cards", options: {disposition: "pending"}, setAside: null, group: null, anchors: []}, open = place => page.openRounds(rounds, {host: {capabilities: can, place}});
  const unusable = [".", "..", "a\u0000b", "a\u007fb", "a/b", "50%", "x".repeat(513), "\ud800"].map(round => JSON.stringify({...good, round}));
  for (const place of [...unusable, JSON.stringify({...good, more: "x".repeat(8_000)}), "7", '"looks"']) {
    await open(place);
    assert.deepEqual([await page.texts("#main-heading"), await page.current(), await page.texts("#list .warning"), await page.texts(".notice")], [["Newer"], "i200", [], []], place.slice(0, 60));
  }
  await page.tap("#refresh");
  await wait(150);
  assert.deepEqual([await page.texts("#main-heading"), await page.texts("#list .warning")], [["Newer"], []]);
  await open(JSON.stringify({...good, item: "..", anchors: Array.from({length: 22}, (_, at) => ({item: `gone-${at}`, top: at})), options: {disposition: "pending", secret: 1}, setAside: {hasNote: true, secret: 1},
    group: {mark: "m", items: ["..", "/", "i3"], isChosen: true, secret: 1}, picks: {N: "..", X: "i1"}, groups: "many", secret: 1}));
  assert.deepEqual([await page.texts("#main-heading"), (await shown()).length], [["Looks"], 18]);
  assert.ok(state.reads.filter(read => read.includes("/counts")).length <= 4, `${state.reads.length} reads`);
  const next = (await told()).place;
  assert.doesNotMatch(next, /secret|gone|\.\./);
  assert.deepEqual([JSON.parse(next).anchors.length <= 4, JSON.parse(next).group, JSON.parse(next).item], [true, null, "i1"]);
  assert.deepEqual(tab.problems, []);
});
