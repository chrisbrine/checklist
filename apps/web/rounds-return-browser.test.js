import assert from "node:assert/strict";
import {test} from "node:test";
import {crc32, deflateSync} from "node:zlib";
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
