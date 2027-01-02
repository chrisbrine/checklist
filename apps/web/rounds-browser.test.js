import assert from "node:assert/strict";
import {test} from "node:test";
import {R, receiptClock, skip, useRounds, wait} from "./testing/round-page.js";

/* CL-860: a whole review round in a real browser: its rounds, filters, views, suggestions, examples, details and menus. */
let page, tab, state, bytes;
useRounds(made => { ({page, tab, state, bytes} = made); });

const pad = at => String(at).padStart(2, "0"), dispositions = ["pending", "accepted", "changes_requested", "needs_look", "stale"];
const picture = (id, name = "sheet.png") => R.file(name, bytes("sheet.png"), {id});
const still = (at, more = {}) => R.item(`i${pad(at)}`, {title: `Card ${pad(at)}`, facts: {kind: at % 2 ? "Monster" : "Hero", mood: at % 3 ? "Calm" : "Wild"}, files: [picture(`f${at}`)], ...more});
/** Fifty items: ten of each state. The first one that waits is the fourth, whose take changed after its decision. */
const fifty = () => R.round("fifty", {title: "Fifty cards", type: R.stillType, task: R.ticket(9), items: Array.from({length: 50}, (_, at) => still(at, {disposition: dispositions[(at + 1) % 5],
  advice: at % 4 === 0 ? [R.suggest(`a${at}`, "accepted", `Because ${at}`)] : []}))});
const titles = () => page.texts(".card > header :is(h2, h3), .table-frame .item-name"), pressed = () => page.texts(".pill[aria-pressed=true]");
const settled = (what, count) => tab.until(what, wanted => document.querySelectorAll(".card, tbody tr[data-item]").length === wanted, count);

test("a picture round starts at the top with its first waiting item selected and every state counted", {skip}, async () => {
  await page.openRounds([fifty()]);
  assert.equal((await titles()).length, 50);
  assert.equal(await page.current(), "i03");
  assert.deepEqual(await page.texts(".pill"), ["All50", "Waiting10", "Accepted10", "Changes requested10", "Needs look10", "Out of date10"]);
  assert.match((await page.texts(".round-facts"))[0], /^Open30 of 50 decidedLAN-9/);
  const top = await tab.run(() => document.querySelector(".card[data-item=i00]").getBoundingClientRect().top - document.querySelector(".list-pane > .pane-head").getBoundingClientRect().bottom);
  assert.ok(top >= 0 && top < 40, `the first card is ${top} px below the head`);
  assert.equal(state.reads.filter(path => path.startsWith("rounds/fifty/items?")).length, 1, "one read for the page and none for each card");
  assert.deepEqual([tab.problems, state.refused], [[], []]);
});

test("one press on a state shows only that, the ribbon stays whole, and a second press shows all again", {skip}, async () => {
  await page.openRounds([fifty()], {width: 1600}); // Room for 50 segments that a pointer can hit.
  await page.tap("[data-key='filter:accepted']");
  await settled("ten items", 10);
  assert.deepEqual(await pressed(), ["Accepted10"]);
  assert.deepEqual(state.views.at(-1).dispositions, ["accepted"]);
  assert.equal(await tab.run(() => document.querySelector(".ribbon").children.length), 50);
  await page.tap("[data-key='filter:accepted']");
  await settled("all items", 50);
  await page.tap("[data-key='filter:needs_look']");
  await settled("ten items", 10);
  await page.tap("[data-key='mark:i04']"); // A hidden item: the page brings it, and says that the filter rests.
  await settled("all items", 50);
  assert.equal(await page.current(), "i04");
  await page.press(".notice button", "Use saved filter");
  await settled("ten items again", 10);
});

test("sorting, two levels of groups and columns show in the table, and a press on a head turns the order", {skip}, async () => {
  await page.openRounds([fifty()], {hash: "&view=list", saved: {'["project-one","looks"]': {group: "kind", subgroup: "mood", columns: ["mood"]}}});
  await settled("the table", 50);
  assert.deepEqual(state.views.at(-1).group_by, ["kind", "mood"]);
  assert.deepEqual((await page.texts(".group-line")).slice(0, 2), ["Hero › Calm 16", "Hero › Wild 9"]);
  assert.deepEqual(await page.texts("thead th"), ["Picture", "Item", "State", "Suggested", "Note", "Ticket", "Mood"]);
  await page.press("thead button", "Item");
  await tab.until("the order", () => document.querySelector("th[aria-sort=ascending]")?.textContent === "Item");
  await page.press("thead button", "Item");
  await tab.until("the other order", () => document.querySelector("th[aria-sort=descending]"));
  assert.deepEqual(state.views.at(-1).sort, [{key: "title", order: "descending"}]);
  await page.press(".item-name", "Card 49");
  await tab.until("its card", () => document.querySelector(".card[aria-current=true]")?.dataset.item === "i49");
  assert.ok(await tab.run(() => { const {top, bottom} = document.querySelector(".card[aria-current=true]").getBoundingClientRect(); return top < innerHeight && bottom > 0; }), "the card is in view");
});

test("a round of 120 items loads as the owner scrolls, and its ribbon is one control that opens the list", {skip}, async () => {
  const items = Array.from({length: 120}, (_, at) => R.item(`n${at}`, {title: `Number ${String(at).padStart(3, "0")}`, disposition: at === 70 ? "pending" : "accepted", files: [picture(`n${at}`)]}));
  await page.openRounds([R.round("long", {type: R.stillType, items})]);
  await tab.until("the waiting item of the second page", () => document.querySelector(".card[aria-current=true]")?.dataset.item === "n70");
  assert.equal((await titles()).length, 100);
  await page.scroll(1);
  await settled("the last page", 120);
  assert.equal(await page.current(), "n70");
  assert.equal(await tab.run(() => document.querySelector(".ribbon").getAttribute("aria-label")), "Items of this round, 119 of 120 decided");
  await page.tap(".ribbon");
  await tab.until("the list", () => document.querySelectorAll("tbody tr[data-item]").length === 120);
});

test("a round of more than 200 items shows its progress as bands", {skip}, async () => {
  const items = Array.from({length: 210}, (_, at) => R.item(`b${at}`, {title: `Band ${at}`, disposition: at < 105 ? "accepted" : "pending", files: []}));
  await page.openRounds([R.round("huge", {type: R.stillType, items})]);
  const widths = await tab.run(() => [...document.querySelector(".ribbon").children].map(part => [part.className, Math.round(part.getBoundingClientRect().width)]));
  assert.deepEqual(widths.map(([name]) => name), ["wait", "accept"]);
  assert.ok(Math.abs(widths[0][1] - widths[1][1]) <= 1, JSON.stringify(widths));
});

const take = (dir, more = {}) => R.item(`t-${dir}-${more.take ?? 1}`, {title: `Take ${dir}`, facts: {character: "Bram", animation_label: more.action ?? "Gather", direction: dir, take: more.take ?? 1, frame_rate: 8},
  files: [R.file("take.mp4", bytes("take.mp4"), {id: `${dir}-${more.action ?? "g"}-${more.take ?? 1}`})], disposition: more.disposition ?? "pending"});

test("the compass shows each direction where it points, keeps missing ones empty, and dims what a filter leaves out", {skip}, async () => {
  const round = R.round("dirs", {items: [take("N"), take("SE", {disposition: "accepted"}), take("S", {take: 1}), take("S", {take: 2}), take("W", {action: "Walk"})]});
  await page.openRounds([round], {hash: "&view=directions"});
  await page.drawing(3, ".cell canvas");
  const places = () => tab.run(() => Object.fromEntries([...document.querySelectorAll(".cell")].map(cell => { const {left, top} = cell.getBoundingClientRect(); return [cell.dataset.place, [left, top, cell.className]]; })));
  const at = await places();
  assert.ok(at.NW[1] === at.N[1] && at.N[0] > at.NW[0] && at.NE[0] > at.N[0] && at.S[1] > at.E[1] && at.S[0] === at.N[0] && at.SE[0] === at.E[0], JSON.stringify(at));
  assert.deepEqual(Object.entries(at).filter(([, [, , name]]) => name === "cell none").map(([code]) => code).sort(), ["E", "NE", "NW", "SW", "W"]);
  assert.match((await page.texts(".hub"))[0], /Bram · Gather3 of 8 directions/);
  assert.deepEqual(await page.texts(".take-numbers button"), ["2", "1"], "the newest take first");
  await page.press(".take-numbers button", "1");
  await tab.until("the other take", () => document.querySelector(".cell-press[aria-pressed=true]")?.dataset.item === "t-S-1");
  await page.tap("[data-key='filter:accepted']");
  await tab.until("dim cells", () => document.querySelectorAll(".cell.dim").length === 2);
  assert.equal(await tab.run(() => document.querySelectorAll(".cell:not(.none)").length), 3, "a filter makes no hole");
  // Every other filter counts here too. North has a suggestion with a note, and the newer of the two takes for South one without.
  round.items[0].advice = R.item("x", {advice: [R.suggest("n", "accepted", "Good")]}).advice;
  round.items[3].advice = R.item("x", {advice: [R.suggest("s", "changes_requested")]}).advice;
  const dimmed = async options => {
    await page.openRounds([round], {hash: "&view=directions", saved: {'["project-one","takes"]': options}});
    return tab.run(() => [...document.querySelectorAll(".cell.dim")].map(cell => cell.dataset.place).sort());
  };
  assert.deepEqual([await dimmed({suggestions: "has"}), await dimmed({hasNote: true}), await dimmed({suggestions: "none"}), await dimmed({suggestions: "no_changes_requested"}), await dimmed({})],
    [["SE"], ["S", "SE"], ["N"], ["S"], []]);
  // A filter that was set in another view counts when the compass comes back.
  await page.press(".segments button", "Cards");
  await page.tap("[data-key='filter:accepted']");
  await tab.until("one card", () => document.querySelectorAll(".card").length === 1);
  await page.press(".segments button", "Directions");
  await tab.until("dim cells again", () => document.querySelectorAll(".cell.dim").length === 2 && !document.querySelector(".cell.dim[data-place=SE]"));
  // A decision that was made while another view stood there shows when the compass comes back.
  await page.press(".segments button", "List");
  await tab.until("the table", () => document.querySelector(".table-frame"));
  round.items[0].disposition = "accepted";
  page.change();
  await tab.until("two rows", () => document.querySelectorAll(".table-frame tr[data-item]").length === 2);
  await page.press(".segments button", "Directions");
  await tab.until("one dim cell", () => [...document.querySelectorAll(".cell.dim")].map(cell => cell.dataset.place).join() === "S");
  // Another group, and a reload of this one alone.
  await tab.run(() => { const pick = document.querySelector("[data-key='round:group']"); pick.value = [...pick.options].find(one => one.textContent === "Bram · Walk").value; pick.dispatchEvent(new Event("change")); });
  await tab.until("the other group", () => document.querySelector(".hub").textContent.includes("Bram · Walk1 of 8"));
  const reads = state.reads.length;
  await page.tap("[data-key='directions:reload']");
  for (let tries = 0; state.reads.length === reads && tries < 200; tries += 1) await wait(10);
  assert.equal(await tab.run(() => document.querySelectorAll(".cell:not(.none)").length), 1);
  assert.ok(state.reads.slice(reads).every(path => path.startsWith("rounds/dirs/items?")), JSON.stringify(state.reads.slice(reads)));
});

test("arrow keys move between directions and between cards, and typing keys rest in a field", {skip}, async () => {
  const round = R.round("dirs", {items: [take("N"), take("S"), take("E")]});
  await page.openRounds([round], {hash: "&view=directions"});
  await page.key("ArrowDown");
  await tab.until("south", () => document.querySelector(".cell-press[aria-pressed=true]")?.dataset.item === "t-S-1");
  await page.key("v");
  await tab.until("the list", () => document.querySelector(".table-frame"));
  await page.key("v");
  await tab.until("the cards", () => document.querySelector(".card"));
  await page.key("ArrowDown");
  await tab.until("the next card", () => document.querySelector(".card[aria-current=true]")?.dataset.item === "t-E-1");
  await page.key("ArrowUp");
  assert.equal(await page.current(), "t-S-1");
  await page.key("p");
  await tab.until("all paused", () => document.querySelector("[data-key='takes:pause']").textContent === "Play all takes");
  await page.key("?");
  await tab.until("the list of keys", () => document.querySelector("dialog.keys-help[open]"));
  await page.key("v");
  assert.ok(await tab.run(() => document.querySelector(".card")), "keys rest behind a dialog");
  await page.key("Escape");
  await page.key("o");
  await tab.until("the options", () => document.querySelector(".pop.options:popover-open"));
  await page.press(".pop.options .setting", "Single-key shortcuts");
  await page.key("Escape");
  await page.key("v");
  assert.ok(await tab.run(() => document.querySelector(".card")), "the reader turned the keys off");
});

test("several current suggestions stand there with their own choice, note and author, and every advised candidate is marked", {skip}, async () => {
  const note = "<img src=x onerror=\"document.title='broken'\"> **Warm** <b>light</b>", files = [1, 2, 3].map(place => R.file(["Old oils.png", "Painted theater.png", "Soft water.png"][place - 1], bytes("sheet.png"), {id: `c${place}`, file: {candidate: place}})).concat(R.reference("approved.png", bytes("sheet.png"), 1, "Approved picture"));
  const advice = [R.suggest("one", "accepted", note, {candidate: 2, author: "Painter"}), R.suggest("two", "accepted", "Closest in shape", {candidate: 1}), R.suggest("three", "needs_look", "The gem is dark", {source: "check"}), R.suggest("four", "excluded", "Not in this set")];
  await page.openRounds([R.round("advice", {type: R.stillType, items: [R.item("a", {title: "Brazier", candidates: 3, files, advice})]})]);
  assert.deepEqual(await page.texts("figcaption"), ["Old oilsSuggested", "Painted theaterSuggested", "Soft water", "Approved picture"], "a comparison picture is no candidate");
  assert.deepEqual(await page.texts(".card .notes .take-note"), [note]);
  await page.press(".notes button", "3 more suggestions");
  await tab.until("all of them", () => document.querySelectorAll(".card .suggestion").length === 4);
  assert.deepEqual(await page.texts(".card .suggestion p"), [`Suggested: Painted theater. ${note} Advice from Painter.`, "Suggested: Old oils. Closest in shape Advice from the agent that prepared this round.",
    "Suggested: Needs look. The gem is dark From checks. Advice from the agent that prepared this round.", "Suggested: Exclude. Not in this set Advice from the agent that prepared this round."]);
  assert.deepEqual([await tab.run(() => document.querySelectorAll(".suggestion img, .suggestion b b").length), await tab.run(() => document.title)], [0, "Checklist"]);
});

test("an item with one candidate names its choice without a candidate, on its card and in the details", {skip}, async () => {
  const advice = [R.suggest("only", "accepted", "The loop is clean")], decision = {disposition: "accepted", note: "", candidate: null, decided_at: R.time(), current: true};
  await page.openRounds([R.round("r", {items: [R.takeOf(1, [R.clipOf(bytes, "take.mp4", "n1")], {advice}), R.takeOf(2, [R.clipOf(bytes, "take.mp4", "n2")], {disposition: "accepted", decision})]})]);
  await page.press(".card:first-child button", "Details");
  await tab.until("the suggestion in the details", () => /Suggested: Accept\. The loop is clean/.test(document.querySelector("#detail").innerText));
  await tab.run(() => document.querySelectorAll(".card")[1].querySelector("h2").scrollIntoView());
  const words = (await page.texts(".card")).join(" ");
  assert.match(words, /Accepted · 24 December/);
  assert.doesNotMatch(words + (await page.texts("#detail"))[0], /Candidate \d/);
});

test("past approved examples come from anywhere in the window of 64, and an empty place never ends the search", {skip}, async () => {
  const sample = at => R.example(`e${at}`, [picture(`x${at}`)], {title: `Example ${at}`}), only = places => Array.from({length: 64}, (_, at) => (places.includes(at + 1) ? sample(at + 1) : null));
  const open = async (places, more = {}) => {
    await page.openRounds([R.round("now", {type: R.stillType, items: [still(1, {examples: only(places)})]})], {state: {examplePlaces: undefined, ...more}});
    await page.tap("[data-key='examples:i01']");
    await tab.until("the end of the search", () => document.querySelector(".examples") && !document.querySelector(".examples").textContent.includes("Looking through"));
  };
  const shown = () => page.texts(".examples li > .link"), asked = () => state.reads.filter(path => path.includes("/examples")).length;
  await open([33]);
  assert.deepEqual([await shown(), asked()], [["Example 33"], 16], "places 1 to 32 fail and 33 is valid");
  await open([64], {examplePlaces: 2});
  assert.deepEqual([await shown(), asked()], [["Example 64"], 32]);
  await open([]);
  assert.match((await page.texts(".examples"))[0], /No past approved example yet\./);
  const all = Array.from({length: 64}, (_, at) => at + 1);
  await open(all);
  assert.deepEqual([(await shown()).length, asked()], [4, 1], "one press reads only what it shows");
  for (let count = 8; count <= 64; count += 4) {
    await page.press(".examples button", "More");
    await tab.until(`${count} examples`, wanted => document.querySelectorAll(".examples li").length === wanted, count);
  }
  assert.deepEqual(await shown(), all.map(at => `Example ${at}`), "each one once, in order");
  assert.equal(await tab.run(() => [...document.querySelectorAll(".examples button")].some(node => node.textContent === "More")), false);
  await page.tap("[data-key='examples:i01']");
  await tab.until("closed", () => !document.querySelector(".examples"));
});

test("a round names 51 tickets of its receipt and 51 directions, in two parts, and never offers to send again", {skip}, async () => {
  const many = (count, make) => Array.from({length: count}, (_, at) => make(at));
  const closed = R.round("done", {title: "Done", type: R.stillType, state: "closed", rubric: "Hands and light", directions: many(51, R.direction), items: [still(1, {disposition: "accepted"})],
    result: {sent_at: R.time(), tickets: many(51, R.ticket), unsent: "0", without_ticket: "0"}});
  await page.openRounds([closed], {hash: "&round=done", script: receiptClock(false)});
  assert.match((await page.texts(".round-facts"))[0], /^Closed1 of 1 decidedResult sent 24 December · 51 ticketsAbout$/);
  await page.openRounds([closed], {hash: "&round=done", script: receiptClock(true)});
  assert.match((await page.texts(".round-facts"))[0], /^Closed1 of 1 decidedResult sent 24 December 2026 · 51 ticketsAbout$/);
  await page.press(".round-facts button", "About");
  for (const [words, list] of [["More tickets", ".receipt li"], ["More directions", ".detail-section .records li"]]) {
    await tab.until("the first part", wanted => document.querySelectorAll(wanted).length === 50, list);
    await page.press("#detail-body button", words);
    await tab.until("all of them", wanted => document.querySelectorAll(wanted).length === 51, list);
  }
  assert.equal(new Set(await page.texts(".receipt .link")).size, 51);
  assert.doesNotMatch((await page.texts("body"))[0], /Send result/);
});

test("the list of rounds has waiting ones first, finds one by its words, and opens history and retired types", {skip}, async () => {
  const old = {...R.typeOf("generic", {}, {id: "old", title: "Old sketches", slots: [{id: "image", label: "Picture", kind: "image"}]}), retired: true};
  const rounds = [R.round("open", {title: "Nothing waits", type: R.stillType, items: [still(1, {disposition: "accepted"})]}), R.round("draft", {title: "Soon", type: R.stillType, state: "draft"}), ...Array.from({length: 12}, (_, at) =>
    R.round(`w${at}`, {title: `Waits ${at}`, type: R.stillType, items: [still(at)]})), R.round("past", {title: "Long ago", type: R.stillType, state: "archived", items: [still(2, {disposition: "accepted"})]}),
  R.round("sketch", {title: "First sketches", type: old, state: "closed", items: [still(3, {disposition: "accepted"})]})];
  await page.openRounds(rounds);
  assert.deepEqual(await page.texts("#main-heading"), ["Waits 0"], "the first round that waits, and not the first of the list");
  await page.key("r");
  await tab.until("the rounds", () => document.querySelector(".pop.rounds:popover-open"));
  assert.deepEqual((await page.texts(".pop h3")), ["Waiting for you", "Open, nothing waiting", "Draft"]);
  await tab.run(() => { const field = document.querySelector(".menu-search"); field.focus(); field.value = "waits 1"; field.dispatchEvent(new Event("input")); });
  await tab.until("three rounds", () => document.querySelectorAll(".pop.rounds [data-key^='round:']").length === 3);
  await tab.run(() => { const field = document.querySelector(".menu-search"); field.value = ""; field.dispatchEvent(new Event("input")); });
  await page.press(".pop .menu-row", "Earlier rounds");
  await tab.until("history", () => [...document.querySelectorAll(".menu-part .menu-row")].some(row => row.textContent.includes("Long ago")));
  await tab.run(() => { [...document.querySelectorAll(".pop .menu-row")].find(row => row.textContent.startsWith("Retired types")).click(); });
  await page.press(".pop .menu-row", "Old sketches");
  await tab.until("its round", () => [...document.querySelectorAll(".menu-part .menu-row")].some(row => row.textContent.includes("First sketches")));
  await tab.run(() => { [...document.querySelectorAll(".menu-part .menu-row")].find(row => row.textContent.includes("First sketches")).click(); });
  await tab.until("the old round", () => document.querySelector("#main-heading").textContent === "First sketches");
  assert.match((await page.texts(".notice"))[0], /This review type is retired\./);
});

test("details show every field, all texts and files, and stay open while the page is read again", {skip}, async () => {
  const long = `${"word ".repeat(900)}end`, one = still(1, {hint: "The left hand", texts: [{candidate: null, reference: null, label: "Line", text: long.slice(0, 2_000), truncated: true, size: "4503"}], files: [picture("p1"), R.file("notes.pdf", bytes("sheet.png"), {id: "pdf"})]});
  await page.openRounds([R.round("facts", {type: R.stillType, items: [one], task: R.ticket(5, "Paint the hall")})]);
  await page.press(".links button", "Details");
  await tab.until("the facts", () => document.querySelector("#detail-body .facts"));
  assert.match((await page.texts("#detail-body"))[0], /KindMonsterMoodCalm.*Ticket.*LAN-5 Ready/s);
  await tab.until("its picture", () => document.querySelector("#detail-body img")?.naturalWidth === 512);
  assert.deepEqual(await page.texts("#detail-heading"), ["Card 01"]);
  one.facts = {...one.facts, mood: "Stormy"};
  page.change();
  await tab.until("the new fact", () => document.querySelector("#detail-body").textContent.includes("Stormy"));
  await page.press("#back", "Close");
  assert.equal(await tab.run(() => document.activeElement.dataset.key), "item:i01", "the focus goes back to the button");
});

test("texts stand in columns with their equal parts quiet, and one sound plays at a time through a refresh", {skip}, async () => {
  const text = (candidate, words) => ({candidate, reference: null, label: "Line", text: `Same start.\n\n${words}`, truncated: false, size: "20"}), sound = name => R.file(name, bytes("sheet.png"), {id: name});
  const texts = R.round("texts", {title: "A words", type: R.typeOf("text_compare", {primary_slot_id: null}), items: [R.item("w", {title: "Words", candidates: 2, texts: [text(1, "He waits."), text(2, "He runs."), {...text(null, "He sat."), reference: {place: 1, label: "Approved line"}, label: "Approved line"}]})]});
  const sounds = R.round("sounds", {title: "B sounds", type: R.typeOf("audio_compare", {}), items: [R.item("s", {title: "Steps", candidates: 2, files: [sound("a.mp3"), sound("b.ogg"), R.reference("c.mp3", bytes("sheet.png"), 1, "Approved sound")]})]});
  await page.openRounds([texts, sounds]);
  assert.deepEqual([await page.texts(".text h4"), await page.texts(".text .same")], [["Candidate 1", "Candidate 2", "Approved line"], ["Same start.", "Same start.", "Same start."]]);
  await page.press(".links button", "Details");
  await tab.until("the texts in the details", () => /Approved line/.test(document.querySelector("#detail-body").innerText));
  assert.deepEqual((await page.texts("#detail-body h4")).filter(name => name.includes("line")), ["Approved line"], "also there it is no candidate");
  await page.press("#back", "Close");
  await page.openRounds([sounds]);
  assert.deepEqual((await page.texts(".sound .take-label")).at(-1), "Approved sound");
  await tab.run(() => { globalThis.players = [...document.querySelectorAll("audio")]; globalThis.stops = 0; globalThis.players[0].pause = () => { globalThis.stops += 1; }; globalThis.players[1].dispatchEvent(new Event("play")); });
  const reads = state.reads.length;
  page.change();
  for (let tries = 0; state.reads.length < reads + 4 && tries < 200; tries += 1) await wait(10);
  await wait(100);
  assert.deepEqual(await tab.run(() => [globalThis.stops, [...document.querySelectorAll("audio")].every((one, at) => one === globalThis.players[at])]), [1, true]);
  assert.equal(await tab.run(() => document.querySelectorAll(".take-toggle, .take-screen").length), 0);
});
