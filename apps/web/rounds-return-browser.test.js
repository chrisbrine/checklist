import assert from "node:assert/strict";
import {test} from "node:test";
import {groupOf} from "./direction-groups.js";
import {markOf, noteBytes, noteOf, readNote} from "./place-note.js";
import {bytes, can, choose, comeBack, compass, looks, near, newer, now, openLooks, page, place, scrollTo, settled, shown, state, tab, told, until, useReturns} from "./testing/return-page.js";
import {R, skip, wait} from "./testing/round-page.js";

/* CL-896: after a dropped connection the owner must find the round, the filter, the item and the place on the screen as they were. */
useReturns();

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

test("a note takes each mark that a page can write, and no other", () => {
  const group = (character, animation_label) => groupOf({id: "i1", metadata: Object.entries({character, animation_label}).map(([field_id, value]) => ({field_id, value}))});
  const read = mark => readNote(JSON.stringify({round: "r", group: {mark, items: ["i1"], isChosen: true}})).group?.mark ?? null;
  const longest = "\u0001".repeat(65_536), names = ["", "a", "Walk", "Wal\"k", "é", "🐻", 7, true, longest, "x".repeat(65_536)];
  for (const mark of names.flatMap(one => names.map(other => markOf(group(one, other).key)))) assert.equal(read(mark), mark);
  // A hash can be anything from zero to the largest whole number of 32 bits.
  for (const mark of ["0.0.7", "1z141z3.1z141z3.786439"]) assert.equal(read(mark), mark);
  for (const mark of ["1.1.1", "1.1.6", "1.1.786440", "zzzzzzz.zzzzzzz.0", "zzzzzzz.1.9", "1.1z141z4.9", "01.1.9", "1.1.09", "1.1.9e0", "1.1.9.9", "1..9", "-1.1.9", "1.1.-9", "A.1.9", " 1.1.9", "1.1.9\n", "", 7, null, ["1.1.9"], {}]) {
    assert.equal(read(mark), null, JSON.stringify(mark));
  }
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
    group: {mark: "1.1.9", items: ["..", "/", "i3"], isChosen: true, secret: 1}, picks: {N: "..", X: "i1"}, groups: "many", secret: 1}));
  assert.deepEqual([await page.texts("#main-heading"), (await shown()).length], [["Looks"], 18]);
  assert.ok(state.reads.filter(read => read.includes("/counts")).length <= 4, `${state.reads.length} reads`);
  const next = (await told()).place;
  assert.doesNotMatch(next, /secret|gone|\.\./);
  assert.deepEqual([JSON.parse(next).anchors.length <= 4, JSON.parse(next).group, JSON.parse(next).item], [true, null, "i1"]);
  assert.deepEqual(tab.problems, []);
});
