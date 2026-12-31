import assert from "node:assert/strict";
import {test} from "node:test";
import {Tab, findBrowser} from "./testing/browser.js";
import {R, skip, useRounds, wait} from "./testing/round-page.js";
import {row} from "./testing/take-server.js";

/* CL-860: what a visit keeps. These are the cases that CL-814, CL-817 and CL-843 repaired in the Mac app: the first waiting item opens, a saved
 * filter is never lost, and the owner's chosen item and place stay through live changes, failed reads, paging and other windows. */
let page, tab, state, bytes;
useRounds(made => { ({page, tab, state, bytes} = made); });

const still = (at, disposition = "pending", more = {}) => R.item(`i${at}`, {title: `Card ${String(at).padStart(2, "0")}`, disposition, files: [R.file("sheet.png", bytes("sheet.png"), {id: `f${at}`})], ...more});
const looks = (count = 20, more = {}) => R.round("looks", {title: "Looks", type: R.stillType, items: Array.from({length: count}, (_, at) => still(at, at < 5 ? "accepted" : "pending")), ...more});
const saved = options => ({'["project-one","looks"]': options});
const shown = () => tab.run(() => [...document.querySelectorAll(".card")].map(card => card.dataset.item));
const stored = () => tab.run(() => JSON.parse(localStorage.getItem("checklist.media.lists.v1") ?? "{}")['["project-one","looks"]'] ?? null);
const until = async (what, done) => { for (const start = Date.now(); !await done(); await wait(20)) assert.ok(Date.now() - start < 8_000, what); };
/** Where a card stands on the screen, so that a jump of the page shows. */
const place = item => tab.run(id => Math.round(document.querySelector(`.card[data-item="${id}"]`).getBoundingClientRect().top), item);

test("the tab opens the newest round that waits, at its first waiting item, and else an open one or a draft", {skip}, async () => {
  const done = R.round("done", {title: "Done", type: R.stillType, items: [still(1, "accepted")]}), draft = R.round("draft", {title: "Draft", type: R.stillType, state: "draft"});
  await page.openRounds([draft, done, looks()]);
  assert.deepEqual([await page.texts("#main-heading"), await page.current()], [["Looks"], "i5"]);
  await page.openRounds([draft, done]);
  assert.deepEqual(await page.texts("#main-heading"), ["Done"]);
  await page.openRounds([draft]);
  assert.match((await page.texts("#list"))[0], /^Nothing to review yet\. The agent is still adding files\./);
  await page.openRounds([]);
  assert.match((await page.texts("#list"))[0], /^No review waits for your decision\./);
});

test("a link opens its round and item, and says so when one of them is gone", {skip}, async () => {
  const other = R.round("other", {title: "Other", type: R.stillType, items: [still(50)]});
  await page.openRounds([other, looks()], {hash: "&round=looks&item=i12"});
  assert.deepEqual([await page.texts("#main-heading"), await page.current(), await page.texts(".notice")], [["Looks"], "i12", []]);
  assert.ok(Math.abs(await place("i12") - await tab.run(() => document.querySelector(".list-pane > .pane-head").getBoundingClientRect().bottom)) < 40, "the item stands at the top");
  await page.openRounds([other, looks()], {hash: "&round=looks&item=gone"});
  assert.deepEqual([await page.current(), await page.texts(".notice p")], ["i5", ["The item of this link is no longer in this round."]]);
  await page.openRounds([other, looks()], {hash: "&round=gone&item=i1"});
  assert.deepEqual([await page.texts("#main-heading"), await page.texts(".notice p")], [["Other"], ["The round of this link is no longer available. This is the next one."]]);
  // A closed round is history and opens from a link too.
  await page.openRounds([looks(3, {state: "closed", items: [still(1, "accepted")]})], {hash: "&round=looks"});
  assert.match((await page.texts(".round-facts"))[0], /^Closed/);
});

test("a saved filter counts from the start, rests while it hides the item of a link, and stays saved", {skip}, async () => {
  await page.openRounds([looks()], {saved: saved({disposition: "accepted", sort: "-title"})});
  assert.deepEqual(await shown(), ["i4", "i3", "i2", "i1", "i0"]);
  await page.openRounds([looks()], {saved: saved({disposition: "accepted"}), hash: "&round=looks&item=i9"});
  assert.deepEqual([(await shown()).length, await page.current(), await page.texts(".notice p")], [20, "i9", ["Your saved filter hides this item, so every item is shown for now."]]);
  assert.equal((await stored()).disposition, "accepted", "the visit did not lose it");
  // A change of the order keeps the saved filter too, although it rests.
  await page.key("o");
  await tab.run(() => { const sort = document.querySelector("[data-key='option:sort']"); sort.value = "-title"; sort.dispatchEvent(new Event("change")); });
  await until("the new order", async () => (await shown())[0] === "i19");
  const {disposition, sort} = await stored();
  assert.deepEqual([disposition, sort], ["accepted", "-title"]);
  await page.key("Escape");
  await page.press(".notice button", "Use saved filter");
  await until("five items", async () => (await shown()).length === 5);
  assert.deepEqual(await page.texts(".notice"), []);
});

test("the first waiting item opens although it stands behind the first page of a very long round, or of a filtered one", {skip}, async () => {
  const padded = (count, done, more = {}) => R.round("looks", {title: "Looks", type: R.stillType, items: Array.from({length: count}, (_, at) => still(at, at < done ? "accepted" : "pending", {title: `Card ${String(at).padStart(3, "0")}`, ...more}))});
  // A round of more than 200 items comes without marks.
  const long = padded(201, 70);
  await page.openRounds([long]);
  assert.deepEqual([await page.current(), (await shown()).length, await page.texts(".notice")], ["i70", 100, []]);
  await tab.run(() => { document.querySelector(".card[data-item=i73] header").click(); });
  long.items[3].title = "Card 003 again";
  page.change();
  await tab.until("the new title", () => document.querySelector(".card[data-item=i3] h2").textContent === "Card 003 again");
  assert.equal(await page.current(), "i73", "the owner's own choice stays");
  await page.openRounds([padded(78, 59, {advice: [R.suggest("a", "accepted", "Good")]})], {saved: saved({suggestions: "has"})});
  assert.deepEqual([await page.current(), await page.texts(".notice")], ["i59", []]);
  // Nothing waits: the counts say so, and no further page is asked for.
  await page.openRounds([padded(201, 201)], {hash: "&round=looks"});
  assert.deepEqual([await page.current(), (await shown()).length], ["i0", 50]);
});

test("each visit of a round starts with the saved filter, and an exception for one link stays in its visit", {skip}, async () => {
  const other = R.round("other", {title: "Other", type: R.stillType, items: Array.from({length: 9}, (_, at) => still(at, at < 4 ? "accepted" : "pending"))}), to = async (id, title) => {
    await page.tap("[data-key='round:choose']");
    await page.tap(`.pop.rounds [data-key='round:${id}']`);
    await tab.until(`the round ${title}`, wanted => document.querySelector("#main-heading").textContent === wanted, title);
  };
  const now = async () => [(await shown()).length, await page.current(), await page.texts(".pill[aria-pressed=true]"), await page.texts(".notice")];
  await page.openRounds([looks(12), other], {saved: saved({disposition: "accepted"}), hash: "&round=looks&item=i9"});
  assert.deepEqual((await now()).slice(0, 3), [12, "i9", ["All12"]]);
  await to("other", "Other");
  assert.deepEqual(await now(), [4, "i0", ["Accepted4"], []]);
  await to("looks", "Looks");
  assert.deepEqual(await now(), [5, "i0", ["Accepted5"], []]);
  // Another window saves another filter. The open visit keeps its own through a refresh, and the next one starts with it.
  await tab.run(() => { localStorage.setItem("checklist.media.lists.v1", JSON.stringify({'["project-one","looks"]': {disposition: "pending"}})); });
  page.change();
  await wait(400);
  assert.deepEqual((await now()).slice(0, 3), [5, "i0", ["Accepted5"]]);
  await to("other", "Other");
  assert.deepEqual(await now(), [5, "i4", ["Waiting5"], []]);
});

test("an item outside the chosen group is found too, and the saved filter that rests is not lost", {skip}, async () => {
  const walk = (at, action) => R.item(`w${at}`, {title: `Take ${at}`, disposition: at ? "pending" : "accepted", facts: {character: "Bram", animation_label: action, direction: "N", take: at + 1}, files: [R.file("sheet.png", bytes("sheet.png"), {id: `w${at}`})]});
  await page.openRounds([R.round("r", {items: [walk(0, "Walk"), walk(1, "Walk"), walk(2, "Run")]})], {saved: {'["project-one","takes"]': {disposition: "accepted"}}, hash: "&round=r&item=w1"});
  assert.deepEqual(await page.texts(".notice button"), ["Use saved filter"]);
  await tab.run(() => { const pick = document.querySelector("[data-key='round:group']"); pick.value = [...pick.options].find(one => one.textContent === "Bram · Walk").value; pick.dispatchEvent(new Event("change")); });
  await until("the group", async () => (await shown()).length === 2);
  await tab.run(() => { window.__checklistPage.select("w2"); });
  await until("the item of the other group", async () => await page.current() === "w2");
  assert.deepEqual([(await shown()).length, await page.texts(".notice button")], [3, ["Use saved filter"]]);
  await page.press(".notice button", "Use saved filter");
  await until("the saved filter", async () => (await shown()).join() === "w0");
});

test("a link still finds its item after one read of it failed, and an owner who went on is not called back", {skip}, async () => {
  const round = looks(15), link = {saved: saved({disposition: "accepted"}), hash: "&round=looks&item=i12", ready: "body"}, notice = ["Your saved filter hides this item, so every item is shown for now."];
  const counts = () => state.reads.filter(read => read.includes("/counts")).length;
  await page.openRounds([round], {...link, state: {failsOnce: "/counts"}});
  await until("the item of the link", async () => await page.current() === "i12");
  assert.deepEqual([(await shown()).length, await page.texts(".notice p"), counts()], [15, notice, 2]);
  // The list of all items fails instead. The filter of the page changes only together with its list.
  await page.openRounds([round], link);
  await until("the item again", async () => await page.current() === "i12");
  // A press on the ribbon looks for an item too, and also comes back by itself.
  await page.openRounds([round], {saved: saved({disposition: "accepted"})});
  state.failsOnce = "/counts";
  await page.tap("[data-key='mark:i13']");
  await until("the item of the ribbon", async () => await page.current() === "i13");
  assert.deepEqual([(await shown()).length, await page.texts(".notice p")], [15, notice]);
});

test("a filter that nothing matches says so and offers all items", {skip}, async () => {
  await page.openRounds([looks()], {saved: saved({disposition: "excluded"})});
  assert.match((await page.texts("#list .empty"))[0], /^No item matches this filter\.Show all$/);
  await page.press(".empty button", "Show all");
  await until("all items", async () => (await shown()).length === 20);
  assert.equal((await stored()).disposition, "");
});

test("live changes keep the filter, the chosen item and the place on the screen", {skip}, async () => {
  const round = looks(30);
  await page.openRounds([round], {saved: saved({disposition: "pending"})});
  await tab.run(() => { document.querySelector(".card[data-item=i17] header").click(); document.querySelector(".card[data-item=i17]").scrollIntoView({block: "center"}); });
  await until("the choice", async () => await page.current() === "i17");
  await wait(150);
  const before = await place("i17");
  // Two items above it are decided and leave the filtered list, and one below gets a new title.
  round.items[6].disposition = round.items[7].disposition = "accepted";
  round.items[20].title = "Card 20 again";
  page.change();
  await until("the shorter list", async () => (await shown()).length === 23);
  assert.deepEqual([await page.current(), await page.texts(".pill[aria-pressed=true]")], ["i17", ["Waiting23"]]);
  assert.ok(Math.abs(await place("i17") - before) <= 1, `the item moved from ${before} to ${await place("i17")}`);
  // The chosen item itself is decided somewhere else. The page does not jump to another one, and the item above it stays where it is.
  round.items[17].disposition = "accepted";
  const above = await place("i16");
  page.change();
  await until("the list without it", async () => (await shown()).length === 22);
  assert.ok(Math.abs(await place("i16") - above) <= 1, `${above} and then ${await place("i16")}`);
  await page.tap("[data-key='filter:pending']");
  await until("all items", async () => (await shown()).length === 30);
  assert.equal(await page.current(), "i17", "it is still the owner's item");
});

test("a change between two pages starts the list again and keeps the chosen item", {skip}, async () => {
  const round = looks(120);
  await page.openRounds([round], {hash: "&round=looks&item=i70"});
  assert.equal(await page.current(), "i70");
  state.version += 1; // The cursor of the next page is refused.
  round.items[3].title = "Card 03 changed";
  await page.scroll(1);
  await until("the whole list", async () => (await shown()).length === 120);
  assert.deepEqual([await page.current(), (await page.texts(".card h2"))[3]], ["i70", "Card 03 changed"]);
});

test("a failed read leaves the last good page, says so, and is made up by itself", {skip}, async () => {
  const round = looks();
  await page.openRounds([round], {saved: saved({disposition: "pending"})});
  await tab.run(() => { document.querySelector(".card[data-item=i9] header").click(); });
  state.failsReads = 503;
  round.items[9].title = "Card 09 changed";
  page.change();
  await tab.until("the words", () => /Checklist is temporarily unavailable\. Showing earlier data; retrying\./.test(document.querySelector("#status").textContent));
  assert.deepEqual([(await shown()).length, await page.current()], [15, "i9"]);
  state.failsReads = null;
  await tab.until("the new title", () => document.querySelector(".card[data-item=i9] h2").textContent === "Card 09 changed");
  assert.deepEqual([await page.texts("#status"), await page.current(), await page.texts(".pill[aria-pressed=true]")], [[""], "i9", ["Waiting15"]]);
});

test("a page that cannot be read at first says so and opens by itself, without losing the saved filter", {skip}, async () => {
  await page.openRounds([looks()], {saved: saved({disposition: "accepted"}), state: {failsReads: 503}});
  assert.match((await page.texts("#list"))[0], /Checklist is temporarily unavailable/);
  assert.doesNotMatch((await page.texts("#list"))[0], /No review waits/);
  state.failsReads = null;
  await until("the filtered list", async () => (await shown()).length === 5);
});

test("a round that is deleted while it is open says so and offers the others", {skip}, async () => {
  const other = R.round("other", {title: "Other", type: R.stillType, items: [still(50)]});
  await page.openRounds([looks(), other]);
  state.rounds = [other];
  page.change();
  await tab.until("the words", () => document.querySelector(".empty")?.textContent.startsWith("This round is no longer available."));
  assert.equal(await tab.run(() => document.querySelectorAll(".round-head").length), 0);
  assert.equal(await tab.run(() => [...document.querySelectorAll("button")].filter(node => node.textContent === "Choose a round").length), 1);
  await page.press("#main-heading button", "Choose a round");
  await tab.until("the rounds", () => document.querySelector(".pop.rounds:popover-open"));
  await tab.run(() => { document.querySelector(".pop.rounds [data-key='round:other']").click(); });
  await tab.until("the other round", () => document.querySelector("#main-heading").textContent === "Other");
});

test("another window has its own item and filter, and neither window loses what the other saved", {skip}, async () => {
  const other = await Tab.open(findBrowser());
  try {
    await page.openRounds([looks(), R.round("takes", {title: "Takes", items: [R.item("t", {facts: {character: "Bram", animation_label: "Walk", direction: "N", take: 1}})]})]);
    await page.tap("[data-key='filter:accepted']");
    await until("five items", async () => (await shown()).length === 5);
    // The second window shares the storage of the first one, as two windows of one browser do.
    const kept = await tab.run(() => ({...localStorage})), {identifier} = await other.send("Page.addScriptToEvaluateOnNewDocument", {source: `if (location.protocol === "http:") Object.assign(localStorage, ${JSON.stringify(kept)})`});
    await other.send("Page.navigate", {url: `${page.server.origin}/#project=project-one&tab=media&round=looks&item=i11`});
    await other.until("its page", () => document.querySelector(".card[aria-current=true]")?.dataset.item === "i11");
    await other.send("Page.removeScriptToEvaluateOnNewDocument", {identifier});
    assert.deepEqual(await other.run(() => [document.querySelectorAll(".card").length, document.querySelector(".notice p")?.textContent]), [20, "Your saved filter hides this item, so every item is shown for now."]);
    page.change();
    await wait(400);
    assert.deepEqual([(await shown()).length, await page.current()], [5, "i0"], "the first window is as it was");
    assert.equal((await other.run(() => JSON.parse(localStorage.getItem("checklist.media.lists.v1"))['["project-one","looks"]'].disposition)), "accepted");
  } finally { await other.close(); }
});

test("a reload comes back to the same round, item, view and filter", {skip}, async () => {
  await page.openRounds([R.round("newer", {title: "Newer", type: R.stillType, items: [still(60)]}), looks()], {hash: "&round=looks"});
  await page.tap("[data-key='filter:pending']");
  await until("the filtered list", async () => (await shown()).length === 15);
  await tab.run(() => { document.querySelector(".card[data-item=i8] header").click(); });
  await page.press(".segments button", "List");
  await tab.send("Page.reload");
  await tab.until("the table", () => document.querySelector(".table-frame tr[aria-selected=true]")?.dataset.item === "i8");
  assert.deepEqual([await page.texts("#main-heading"), await page.texts(".pill[aria-pressed=true]"), await page.texts(".notice")], [["Looks"], ["Waiting15"], []]);
});

test("a ticket that changes its name is read again, and one that the page does not show costs nothing", {skip}, async () => {
  const task = R.ticket(5, "Paint");
  await page.openRounds([looks(3, {task})]);
  const reads = state.reads.length;
  state.change("tickets", {tickets: [{id: "task-99", revision: "2"}]});
  await wait(300);
  assert.equal(state.reads.length, reads);
  task.key = "NEW-5";
  state.change("tickets", {tickets: [{id: "task-5", revision: "2"}]});
  await tab.until("the new key", () => document.querySelector(".round-facts .ticket-link").textContent === "NEW-5");
});

test("a server that does not know rounds still shows the waiting list, and a newer one shows rounds after Refresh", {skip}, async () => {
  const clips = page.clips, rows = [row("1", [{name: "sheet.png"}], clips, {review: {frame_rate: null, suggestion: null, round_title: "Old list"}})];
  await page.openRounds(null, {state: {rows}, ready: ".take-card"});
  assert.deepEqual([await page.texts(".round > h3"), await page.texts("#list > .hint"), tab.problems], [["Old list"], ["To decide, open Media review in the Checklist Mac app."], []]);
  state.rounds = [looks()];
  await page.press("#refresh", "Refresh");
  await tab.until("the rounds", () => document.querySelector(".card"));
});

test("when the session ends, nothing of the round stays on the page", {skip}, async () => {
  await page.openRounds([looks()]);
  await page.key("o");
  await tab.until("the options", () => document.querySelector(".pop.options:popover-open"));
  state.isSignedOut = true;
  await page.press("#refresh", "Refresh");
  await tab.until("no card", () => !document.querySelector(".card, .round-head, .round-name"));
  assert.equal(await tab.run(() => [...document.querySelectorAll(".pop")].map(node => node.textContent).join("")), "");
  assert.doesNotMatch((await page.texts("body"))[0], /Looks|Card \d/);
});
