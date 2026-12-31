import assert from "node:assert/strict";
import {after, before, beforeEach, test} from "node:test";
import {wait} from "./testing/browser.js";
import {TakePage, earlier, review, skip} from "./testing/take-page.js";
import {makeStills, row} from "./testing/take-server.js";

/* CL-877: a round of still pictures like "Card fronts: pick a look" of 24 December 2026, at the size of a phone. The server refuses what the web edge
 * refuses, and a third picture at a time as the gateway does. */
const phone = {width: 390, height: 844, isPhone: true}, looks = ["Old master oils.png", "Painted theater.png", "Storybook watercolor.png"];
const approved = {name: "Approved picture.png", reference: {place: 1, label: "Approved image"}};
const manyLooks = ["Ash", "Birch", "Cedar", "Elm", "Fir", "Oak"].map((name, at) => ({name: `${name} look.png`, candidate: at + 1}));
let page, tab, state, clips;

before(async () => {
  if (skip) return;
  const high = [...manyLooks.map(look => look.name), "Approved card.png"];
  page = await TakePage.start(Object.fromEntries([...makeStills([...looks, approved.name]), ...makeStills(high, "1024x1536")]));
  ({tab, state, clips} = page);
});
after(() => page?.stop());
beforeEach(() => { page?.calm(); if (state) state.limit = 2; });

const note = {frame_rate: null, suggestion: null, round_title: "Card fronts: pick a look"};
/** An item with its looks in the order that the server gives: by the ID of the candidate, which says nothing. */
function card(title, order, round_id = "round") {
  const files = order.map((look, at) => ({name: looks[look], candidate: at + 1}));
  return row(title.replaceAll(" ", "-"), [...files, approved], clips, {title, round_id, review: {...note, candidates: order.length}});
}
const cards = () => [card("Sphere", [2, 0, 1]), card("Fire", [1, 0]), card("Goblin", [0, 1, 2]), card("Imp", [1, 2, 0]), card("Ogre", [2, 1, 0]), card("Hobnail", [0, 2, 1])];
const drawn = count => tab.until(`${count} drawn pictures`, wanted => [...document.querySelectorAll(".take-card img")]
  .filter(image => image.complete && image.naturalWidth === 1024).length >= wanted, count);

test("an open round of still pictures shows each item with all looks and the approved picture, without a press", {skip}, async () => {
  await page.open(cards(), phone);
  await drawn(3);
  assert.deepEqual(await page.texts(".take-card .title"), ["Fire", "Goblin", "Hobnail", "Imp", "Ogre", "Sphere"]);
  assert.deepEqual(await page.texts(".round > h3"), ["Card fronts: pick a look"]);
  const labels = await tab.run(() => [...document.querySelectorAll(".take-card")].map(one => [...one.querySelectorAll(".take-label")].map(label => label.textContent)));
  const all = ["Old master oils", "Painted theater", "Storybook watercolor", "Approved image"];
  assert.deepEqual(labels, [["Old master oils", "Painted theater", "Approved image"], all, all, all, all, all]);
  assert.deepEqual(await page.texts("#tabs button"), ["Tickets", "Epics", "Media review (1)", "Info"]);
  assert.deepEqual(await page.texts("#status"), ["1 review · 6 items"]);
  assert.deepEqual(await page.texts("#list > .hint"), ["To decide, open Media review in the Checklist Mac app."]);
  assert.deepEqual(await page.texts("#toolbar button, .take-card .link:not(.title):not([hidden])"), [], "still pictures have nothing to play or pause");
  assert.deepEqual([state.refused, tab.problems], [[], []]);
});

test("a phone shows the pictures of an item in two columns and never scrolls sideways", {skip}, async () => {
  await page.open(cards(), phone);
  await drawn(3);
  const seen = await tab.run(() => ({wide: document.documentElement.scrollWidth, boxes: [...document.querySelectorAll(".take-card:nth-child(2) .take-screen")]
    .map(node => { const {left, top, width, height} = node.getBoundingClientRect(); return [left, top, width, height].map(Math.round); })}));
  assert.ok(seen.wide <= 390, `${seen.wide} px wide`);
  const [first, second, third, fourth] = seen.boxes;
  assert.ok(first[1] === second[1] && third[1] === fourth[1] && first[1] < third[1], `two rows: ${JSON.stringify(seen.boxes)}`);
  assert.ok(first[0] === third[0] && second[0] === fourth[0] && seen.boxes.every(([, , width, height]) => width >= 150 && width === height), JSON.stringify(seen.boxes));
});

test("a wide window shows all pictures of an item in one row", {skip}, async () => {
  await page.open(cards(), {width: 1600, height: 1100});
  await drawn(4);
  const tops = await tab.run(() => [...document.querySelectorAll(".take-card")].map(one => new Set([...one.querySelectorAll(".take-screen")]
    .map(node => Math.round(node.getBoundingClientRect().top))).size));
  assert.deepEqual(tops, [1, 1, 1, 1, 1, 1]);
});

test("every picture of the round loads while the owner scrolls, two at a time at most", {skip}, async () => {
  state.delay = 40;
  await page.open(cards(), phone);
  for (let at = 1; at <= 6; at += 1) {
    await tab.run(place => document.querySelector(`.take-card:nth-child(${place})`).scrollIntoView({block: "center"}), at);
    await tab.until(`the pictures of item ${at}`, place => [...document.querySelectorAll(`.take-card:nth-child(${place}) img`)]
      .every(image => image.complete && image.naturalWidth === 1024), at);
  }
  assert.equal(new Set(state.media).size, 23);
  assert.ok(state.most <= 2 && state.full === 0, `${state.most} at a time, ${state.full} refused`);
});

test("a card that is much higher than the window loads its pictures", {skip}, async () => {
  const files = [...manyLooks, {...approved, name: "Approved card.png"}];
  await page.open([row("high", files, clips, {title: "High", review: {...note, candidates: 6}})], {width: 844, height: 340, isPhone: true});
  const middle = () => tab.run(() => { document.querySelector(".take-stage").scrollIntoView({block: "center"}); });
  const loaded = count => tab.until(`${count} pictures`, wanted => [...document.querySelectorAll(".take-card img")].filter(image => image.naturalHeight === 1536).length >= wanted, count);
  await middle();
  await loaded(1);
  await tab.until("a card of more than five windows", () => document.querySelector(".take-stage").offsetHeight > innerHeight * 5);
  await middle();
  await loaded(7);
});

test("on a phone held sideways the first item loads without a scroll, and the next ones wait for one", {skip}, async () => {
  await page.open(cards(), {width: 844, height: 270, isPhone: true});
  const [seen, height] = await tab.run(() => { const {top, height} = document.querySelector(".take-stage").getBoundingClientRect(); return [innerHeight - top, height]; });
  assert.ok(seen > 0 && seen < height * 0.2 && seen < 270 * 0.4, `${seen} of ${height} px are in view`);
  await drawn(3);
  assert.deepEqual([...new Set(state.media.map(id => id.split("-")[0]))], ["Fire"]);
});

test("items stand in the order of the Mac app, whose server sorts titles by their bytes", {skip}, async () => {
  await page.open(["apple", "Card 2", "Éclair", "Banana", "Card 10"].map(title => card(title, [0, 1])), phone);
  assert.deepEqual(await page.texts(".take-card .title"), ["Banana", "Card 10", "Card 2", "apple", "Éclair"]);
  // Items with one title stand by their ID.
  await page.open(["b", "C", "a"].map(id => ({...card("Goblin", [0, 1]), id})), phone);
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll(".take-card .title")].map(node => JSON.parse(node.dataset.key.slice(8))[1])), ["C", "a", "b"]);
});

test("a list that is refused when the owner presses the tab is read again by itself, and the tab drops its old number", {skip}, async () => {
  await page.open(cards(), phone);
  await page.press("#tabs button", "Epics");
  await tab.until("the other page", () => /No Epics yet/.test(document.querySelector("#list").textContent));
  state.isListRefused = true;
  await page.press("#tabs button", "Media review (1)");
  await tab.until("the refusal", () => /The server refused this list/.test(document.querySelector("#list").textContent));
  assert.deepEqual(await page.texts("#tabs button"), ["Tickets", "Epics", "Media review", "Info"]);
  await tab.until("the words above the tabs", () => document.querySelector("#status").textContent === "The server refused this list. Trying again…");
  state.isListRefused = false;
  await drawn(3);
  assert.deepEqual([await page.texts("#tabs button"), await page.texts("#status")], [["Tickets", "Epics", "Media review (1)", "Info"], ["1 review · 6 items"]]);
});

test("a list that is refused while another page is still on the screen never leaves that page under its heading", {skip}, async () => {
  await page.open(cards(), phone);
  await page.press("#tabs button", "Epics");
  await tab.until("the other page", () => /No Epics yet/.test(document.querySelector("#list").textContent));
  const held = async count => { for (let tries = 0; state.held.length < count; tries += 1) { assert.ok(tries < 500, `${state.held.length} reads`); await wait(10); } };
  state.held = [];
  await page.press("#tabs button", "Media review (1)");
  await held(1); // The read of the press.
  state.change();
  await held(2); // The page reads again by itself, which ends the first read. Epics is still on the screen.
  assert.match((await page.texts("#list"))[0], /No Epics yet/);
  const answers = state.held;
  Object.assign(state, {held: null, isListRefused: true});
  answers.forEach(answer => answer());
  await tab.until("the words above the tabs", () => document.querySelector("#status").textContent === "The server refused this list. Trying again…");
  assert.equal((await page.texts("#list"))[0], "The server refused this list, so this page cannot show what waits. Try Refresh.");
  assert.deepEqual([await page.texts("#main-heading"), await page.texts("#tabs button")], [["Project one · Media review"], ["Tickets", "Epics", "Media review", "Info"]]);
  state.isListRefused = false;
  await drawn(3);
});

test("the owner far down in a long list stays there when an Epic comes and another one goes", {skip}, async () => {
  state.epics = Array.from({length: 320}, (_, at) => `Epic ${at + 1}`);
  await page.open([], phone);
  await page.press("#tabs button", "Epics");
  for (const count of [50, 100, 150, 200]) {
    await tab.until(`${count} Epics`, wanted => document.querySelectorAll(".row.epic-row").length >= wanted, count);
    await tab.run(() => window.scrollTo(0, document.documentElement.scrollHeight));
  }
  const top = () => tab.run(() => { const row = [...document.querySelectorAll(".row.epic-row")].find(one => one.getBoundingClientRect().top > 100); return [row.querySelector(".epic-title").textContent, Math.round(row.getBoundingClientRect().top)]; });
  await tab.run(() => [...document.querySelectorAll(".row.epic-row")][170].scrollIntoView({block: "center"}));
  const before = await top(), count = await tab.run(() => document.querySelectorAll(".row.epic-row").length);
  state.epics = ["Epic new", ...state.epics.filter(title => title !== "Epic 9")];
  state.version += 1;
  state.change("epics");
  await tab.until("the new Epic", () => document.querySelector(".row.epic-row .epic-title").textContent === "Epic new");
  assert.deepEqual(await top(), before, "the same row at the same height");
  assert.equal(await tab.run(() => document.querySelectorAll(".row.epic-row").length), count);
  assert.ok(!(await page.texts(".row.epic-row .epic-title")).includes("Epic 9"));
});

test("the details of an item say when its round was canceled", {skip}, async () => {
  await page.open(cards(), {width: 1600, height: 1100});
  await page.press(".take-card .title", "Goblin");
  const says = wanted => tab.until(wanted, words => document.querySelector("#detail-body").textContent.includes(words), wanted);
  await says("Statusopen");
  state.rows = [];
  state.change();
  await says("Statusno longer waits");
});

test("the tab counts reviews, not items, and is there only in a project with review types", {skip}, async () => {
  await page.open([...cards(), card("Wizard", [0, 1], "second")], phone);
  assert.deepEqual(await page.texts(".round > h3"), ["Card fronts: pick a look", "Card fronts: pick a look"]);
  await page.press("#tabs button", "Epics");
  await tab.until("the other page", () => /No Epics yet/.test(document.querySelector("#list").textContent));
  assert.deepEqual(await page.texts("#tabs button"), ["Tickets", "Epics", "Media review (2)", "Info"]);
  await page.open([], phone);
  assert.deepEqual([await page.texts("#list"), await page.texts("#status")], [["No review waits for your decision."], [""]]);
  assert.deepEqual(await page.texts("#tabs button"), ["Tickets", "Epics", "Media review", "Info"]);
  state.types = "0";
  await page.press("#tabs button", "Epics");
  await tab.until("no tab", () => ![...document.querySelectorAll("#tabs button")].some(node => node.textContent.startsWith("Media review")));
});

test("the tab follows a round that is published or decided while another tab is open", {skip}, async () => {
  await page.open([], phone);
  await page.press("#tabs button", "Epics");
  await tab.until("the other page", () => /No Epics yet/.test(document.querySelector("#list").textContent));
  const shows = (what, label) => tab.until(what, wanted => [...document.querySelectorAll("#tabs button")].some(node => node.textContent === wanted), label);
  state.rows = cards();
  state.change();
  await shows("the count", "Media review (1)");
  state.rows = [];
  state.change();
  await shows("no count", "Media review");
});

test("an older server that does not count reviews still gives the tab and its number", {skip}, async () => {
  state.types = null;
  await page.open([...cards(), card("Wizard", [0, 1], "second")], phone);
  assert.deepEqual([await page.texts("#tabs button"), await page.texts("#status")], [["Tickets", "Epics", "Media review (2)", "Info"], ["2 reviews · 7 items"]]);
});

test("the tabs of a project are gone in the general places", {skip}, async () => {
  await page.open(cards(), phone);
  assert.deepEqual(await page.texts("#workspace-nav button"), ["Overview", "Agents", "Needs You", "Activity", "All Tickets"]);
  await page.press("#workspace-nav button", "Needs You");
  await tab.until("Needs You", () => /Nothing needs you/.test(document.querySelector("#list").textContent));
  assert.equal(await tab.run(() => document.querySelector("#tabs").offsetHeight), 0, "a tab here would ask for a project named null");
});

test("a refused list and a refused picture say so and never look empty", {skip}, async () => {
  state.isListRefused = true;
  await page.open(cards(), phone);
  assert.match((await page.texts("#list"))[0], /The server refused this list, so this page cannot show what waits\./);
  await tab.until("the words above the tabs", () => document.querySelector("#status").textContent === "The server refused this list. Trying again…");
  assert.doesNotMatch((await page.texts("body"))[0], /No review waits|no longer available/);
  state.isListRefused = false;
  await drawn(3); // Without a press.
  state.isListRefused = true;
  await page.press("#tabs button", "Epics");
  await tab.until("the other page", () => /No Epics yet/.test(document.querySelector("#list").textContent));
  assert.deepEqual(await page.texts("#tabs button"), ["Tickets", "Epics", "Media review", "Info"], "the tab stays, without a count");
  page.calm();
  state.refuse = id => (id === "Fire-0" ? 403 : null);
  await page.open(cards(), {...phone, patience: {again: [50]}});
  await tab.until("the words", () => /The server did not send this picture\./.test(document.querySelector(".take-card").textContent));
  await tab.until("the others", () => [...document.querySelectorAll(".take-card:first-child img")].filter(image => image.naturalWidth === 1024).length === 2);
  state.refuse = () => null;
  await page.press(".take-card:first-child button", "Retry");
  await tab.until("all", () => [...document.querySelectorAll(".take-card:first-child img")].filter(image => image.naturalWidth === 1024).length === 3);
});

test("a round of clips beside a round of stills plays as before", {skip}, async () => {
  await page.open([row("1", [{name: "take.mp4"}, earlier], clips, {review, round_id: "clips"}), ...cards()], {width: 1280, height: 1200});
  await page.playing(2);
  await drawn(1);
  assert.deepEqual(await page.texts("#toolbar button"), ["Pause all takes"]);
  assert.deepEqual((await page.texts(".take-label")).slice(0, 2), ["New take", "Earlier take"]);
});
