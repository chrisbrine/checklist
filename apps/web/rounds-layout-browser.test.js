import assert from "node:assert/strict";
import {test} from "node:test";
import {R, receiptClock, skip, useRounds, wait} from "./testing/round-page.js";
import {makeStills} from "./testing/take-server.js";

/* CL-860: the page at the sizes of the design, in both themes, with large text, in a browser and inside a desktop app. */
const looks = ["Old master oils.png", "Painted theater.png", "Soft watercolor.png", "Approved picture.png"];
let page, tab, bytes;
useRounds(made => { ({page, tab, bytes} = made); }, () => Object.fromEntries(makeStills(looks)));

const stills = (more = {}) => R.round("stills", {title: "Pick a look for the hall", type: R.stillType, task: R.ticket(412), items: Array.from({length: 6}, (_, at) => R.item(`s${at}`, {title: `Brazier ${at}`, candidates: 3, hint: "The gem",
  disposition: ["pending", "accepted", "changes_requested", "needs_look", "stale", "excluded"][at], advice: [R.suggest(`a${at}`, "accepted", "The warm fire stands out best.", {candidate: 2})],
  files: [...looks.slice(0, 3).map((name, place) => R.file(name, bytes(name), {id: `${at}-${place}`, file: {candidate: place + 1}})), R.reference(looks[3], bytes(looks[3]), 1, "Approved picture", `${at}-ref`)]})), ...more});
const takes = () => R.round("takes", {title: "Bram gathers acorns", task: R.ticket(388), items: ["N", "SE", "S"].map(direction => R.item(`t${direction}`, {title: direction, hint: "Does the loop start again without a jump? ".repeat(6),
  facts: {character: "Bram", animation_label: "Gather", direction, take: 2, frame_rate: 8}, advice: [R.suggest(`b${direction}`, "accepted", "Both hands now reach the acorn.")],
  files: [R.file("take.mp4", bytes("take.mp4"), {id: `n${direction}`}), R.reference("sheet.png", bytes("sheet.png"), 1, "Model sheet", `m${direction}`), R.reference("earlier.mp4", bytes("earlier.mp4"), 2, "Earlier take", `o${direction}`)]}))});
/** Whether anything makes the window or a pane scroll sideways, and which parts are cut off at the right. */
const sideways = () => tab.run(() => {
  const {clientWidth} = document.documentElement, panes = [document.documentElement, ...document.querySelectorAll(".pane")].filter(node => node.scrollWidth > node.clientWidth + 1).map(node => node.id || node.tagName);
  const cut = [...document.querySelectorAll("#main button, #main h1, #main h2, #main figure, .pop:popover-open *")].filter(node => node.checkVisibility() && !node.closest(".ribbon") && node.getBoundingClientRect().right > clientWidth + 1);
  return [...panes, ...cut.map(node => `${node.tagName}.${node.className} ${node.textContent.slice(0, 20)}`)];
});
const sizes = [[1280, 860], [1100, 740], [900, 650], [375, 812], [320, 640]];

for (const dark of [false, true]) {
  test(`no window scrolls sideways in the ${dark ? "dark" : "light"} theme, in any view and with open menus`, {skip}, async () => {
    for (const [width, height] of sizes) {
      for (const [round, hash] of [[stills(), ""], [stills(), "&view=list"], [takes(), ""], [takes(), "&view=directions"]]) {
        await page.openRounds([round], {width, height, dark, hash, isPhone: width < 500});
        assert.deepEqual(await sideways(), [], `${width} ${round.id} ${hash}`);
      }
      for (const key of ["o", "r"]) {
        await page.key(key);
        await tab.until("the menu", () => document.querySelector(".pop:popover-open"));
        assert.deepEqual(await sideways(), [], `${width} menu ${key}`);
        await page.key("Escape");
      }
    }
    assert.deepEqual(tab.problems, []);
  });
}

test("the pictures of an item stand side by side at the sizes of the design, and their names stay on the screen", {skip}, async () => {
  const boxes = () => tab.run(() => { const card = document.querySelector(".card"); return {names: [...card.querySelectorAll(".main figcaption")].map(node => Math.round(node.getBoundingClientRect().bottom)),
    screens: [...card.querySelectorAll(".main .take-screen")].map(node => { const {left, top, width, height} = node.getBoundingClientRect(); return [left, top, width, height].map(Math.round); }),
    foot: document.querySelector(".viewer").getBoundingClientRect().top}; });
  for (const [width, height, columns, least] of [[1280, 860, 4, 230], [1100, 740, 4, 180], [900, 650, 4, 180], [375, 812, 2, 150], [320, 640, 2, 125]]) {
    await page.openRounds([stills()], {width, height, isPhone: width < 500});
    await tab.until("the shapes", () => [...document.querySelectorAll(".card:first-child img")].filter(image => image.naturalWidth).length >= 2);
    const {screens, names, foot} = await boxes();
    assert.equal(new Set(screens.map(([left]) => left)).size, columns, `${width}: ${JSON.stringify(screens)}`);
    assert.ok(screens.every(([, , wide, high]) => wide >= least && Math.abs(wide - screens[0][2]) <= 1 && Math.abs(wide - high) <= 1), `${width}: ${JSON.stringify(screens)}`);
    if (columns === 4) assert.ok(Math.max(...names) <= foot, `${width}: the names end at ${names}, the line below starts at ${foot}`);
  }
  // The line for readers stands at the lower edge, also below a short page.
  for (const [width, height] of [[1280, 860], [375, 1400]]) {
    await page.openRounds([R.round("one", {title: "One", type: R.stillType, items: []})], {width, height, isPhone: width < 500});
    assert.ok(Math.abs(await tab.run(() => document.querySelector(".viewer").getBoundingClientRect().bottom) - height) <= 1, `${width}`);
  }
  for (const [width, height] of [[1100, 740], [900, 650]]) {
    await page.openRounds([takes()], {width, height});
    await page.drawing(2);
    const {screens, names, foot} = await boxes();
    assert.ok(screens.length === 2 && screens[0][1] === screens[1][1] && screens.every(([, , wide]) => wide >= 200) && Math.max(...names) <= foot, `${width}: ${JSON.stringify([screens, names, foot])}`);
  }
});

test("a single take is at least 350 px wide at normal desktop height and stays unclipped at the smallest window", {skip}, async () => {
  const solo = (count = 1) => R.round("solo", {title: "Forest crossing · The first jump", items: Array.from({length: count}, (_, at) => R.item(`t${at + 1}`, {
    title: `Take ${at + 1}`, hint: "Watch the tail and the pause just before landing.",
    facts: {character: "Juniper", animation_label: "Jump", direction: "SE", take: at + 1, frame_rate: 8},
    files: [R.file("take.mp4", bytes("take.mp4"), {id: `solo${at + 1}`}), R.reference("earlier.mp4", bytes("earlier.mp4"), 2, "Earlier take", `ref${at + 1}`)]}))});
  const host = {capabilities: ["chrome", "frames", "round_sheets", "closer_look", "strip", "place"]};
  const inspect = () => tab.run(() => {
    const card = document.querySelector(".card"), screen = card.querySelector(".take-screen").getBoundingClientRect();
    const caption = card.querySelector("figcaption").getBoundingClientRect(), toggle = card.querySelector(".take-toggle").getBoundingClientRect();
    const linkHeights = [...card.querySelectorAll(".links button")].map(node => Math.round(node.getBoundingClientRect().height));
    const hit = document.elementFromPoint(toggle.left + toggle.width / 2, toggle.top + toggle.height / 2);
    return {cardTop: Math.round(card.getBoundingClientRect().top), top: Math.round(screen.top), width: Math.round(screen.width),
      height: Math.round(screen.height), bottom: Math.round(Math.max(caption.bottom, toggle.bottom)), limit: innerHeight,
      toggleHeight: Math.round(toggle.height), pauseHit: Boolean(hit?.closest(".take-toggle")), linkHeights};
  });
  await page.openRounds([solo()], {width: 1100, height: 600, host});
  await page.drawing(1);
  const normal = await inspect();
  assert.ok(normal.width >= 350 && normal.bottom <= normal.limit, `normal desktop single take: ${JSON.stringify(normal)}`);
  for (const [label, count, width, height, hash] of [["1-item 600x300", 1, 600, 300, ""], ["1-item 600x296", 1, 600, 296, ""],
    ["20-item 600x296", 20, 600, 296, ""], ["first-item link", 20, 600, 296, "&round=solo&item=t1"]]) {
    await page.openRounds([solo(count)], {width, height, host, hash});
    await page.drawing(1);
    const small = await inspect();
    assert.ok(small.top >= 0 && small.height >= 200 && small.bottom <= small.limit && small.pauseHit, `${label} before any scroll: ${JSON.stringify(small)}`);
    assert.ok(small.toggleHeight >= 24 && small.linkHeights.length >= 2 && small.linkHeights.every(h => h >= 24), `${label} hit targets >= 24px: ${JSON.stringify(small)}`);
    assert.deepEqual(await sideways(), [], label);
  }
  await page.openRounds([solo(20)], {width: 600, height: 399, host});
  await page.drawing(1);
  for (const [label, height] of [["399->301", 301], ["expanded 301->289", 289], ["return 289->301", 301]]) {
    await tab.send("Emulation.setDeviceMetricsOverride", {width: 600, height, deviceScaleFactor: 1, mobile: false});
    await tab.until(label, h => innerHeight === h && document.querySelector(".card figcaption").getBoundingClientRect().bottom <= innerHeight, height);
    const resized = await inspect();
    assert.ok(resized.top >= 0 && resized.height >= 200 && resized.bottom <= resized.limit && resized.pauseHit, `${label}: ${JSON.stringify(resized)}`);
  }
  await tab.send("Input.dispatchMouseEvent", {type: "mouseWheel", x: 300, y: 150, deltaX: 0, deltaY: -60});
  await tab.until("wheel scroll", () => document.querySelector(".card").getBoundingClientRect().top > 10);
  const wheeledBefore = (await inspect()).cardTop;
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 600, height: 289, deviceScaleFactor: 1, mobile: false});
  await tab.until("wheel shrink", () => innerHeight === 289);
  assert.ok(Math.abs((await inspect()).cardTop - wheeledBefore) <= 2, "user wheel scroll stays untouched across expand shrink");
  const saved = JSON.stringify({round: "solo", item: "t1", view: "cards", options: {}, anchors: [{item: "t1", top: 120}]});
  await page.openRounds([solo(20)], {width: 600, height: 301, host: {...host, place: saved}});
  await page.drawing(1);
  assert.ok(Math.abs((await inspect()).cardTop - 120) <= 2, "saved card position before shrinking");
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 600, height: 289, deviceScaleFactor: 1, mobile: false});
  await tab.until("restored shrink", () => innerHeight === 289);
  const restored = await inspect();
  assert.ok(Math.abs(restored.cardTop - 120) <= 2, `restored position must stay untouched across expand shrink: ${JSON.stringify(restored)}`);
});

test("large text changes to the narrower layout, and nothing gets lost", {skip}, async () => {
  await page.openRounds([takes()], {host: {capabilities: ["strip"]}, hash: "&round=takes&item=tS"});
  const inView = () => tab.run(() => { const {top, bottom} = document.querySelector(".card[aria-current=true]").getBoundingClientRect(); return top < innerHeight && bottom > 0; });
  assert.ok(await inView());
  const rail = () => tab.run(() => Math.round(document.getElementById("rail").getBoundingClientRect().width));
  assert.equal(await rail(), 195);
  assert.equal(await tab.run(() => window.__checklistPage.setTextScale(1.8)), 1.8);
  await tab.until("the rail of signs", () => document.getElementById("rail").getBoundingClientRect().width < 100);
  await tab.until("the current item is still there", () => { const {top, bottom} = document.querySelector(".card[aria-current=true]").getBoundingClientRect(); return top < innerHeight && bottom > 0; });
  assert.deepEqual(await sideways(), []);
  assert.equal(await tab.run(() => window.__checklistPage.setTextScale(9)), 1.8);
  assert.equal(await tab.run(() => window.__checklistPage.setTextScale(1)), 1);
  await tab.until("the usual rail", () => Math.round(document.getElementById("rail").getBoundingClientRect().width) === 195);
});

test("the same gray stands behind see-through pictures in both themes, and the owner can choose another one", {skip}, async () => {
  const matte = () => tab.run(() => getComputedStyle(document.querySelector(".card .take-screen")).backgroundColor);
  for (const dark of [false, true]) {
    await page.openRounds([takes()], {dark});
    assert.equal(await matte(), "rgb(148, 148, 148)");
  }
  await page.key("o");
  await tab.run(() => { const pick = document.querySelector("[data-key='option:backdrop']"); pick.value = "dark"; pick.dispatchEvent(new Event("change")); });
  await tab.until("the dark backdrop", () => getComputedStyle(document.querySelector(".card .take-screen")).backgroundColor === "rgb(38, 38, 38)");
  await page.openRounds([stills()]);
  await tab.until("a picture", () => document.querySelector(".card img")?.naturalWidth);
  assert.equal(await tab.run(() => document.querySelectorAll(".cutout").length), 0, "a picture without see-through parts has none");
});

test("a reader in a browser is told once where decisions are signed, and finds no control for one", {skip}, async () => {
  for (const hash of ["", "&view=list"]) {
    await page.openRounds([stills()], {hash});
    assert.deepEqual(await page.texts(".viewer"), ["You can look at everything here. Decisions are signed in the Checklist desktop app."]);
    await page.key("o");
    await tab.until("the options", () => document.querySelector(".pop.options:popover-open"));
    const names = await tab.run(() => [...document.querySelectorAll("button, [role=switch], input, select")].filter(node => node.checkVisibility()).map(node => (node.getAttribute("aria-label") ?? node.textContent).trim()));
    // Archive is a decision. The Archived projects disclosure only toggles a list in the rail.
    const deciding = /^(keep|accept$|pick (old|painted|soft|candidate)|decide|withdraw|exclude$|publish|close round|cancel round|archive\b|delete|send|group decisions|new round|review types|rework|dismiss|clear flag)/i;
    assert.deepEqual(names.filter(name => deciding.test(name)), []);
    assert.deepEqual(await page.texts(".pop.options h3"), ["This list", "This page"]);
  }
  // Keys that decide on the desktop do nothing here.
  await page.key("Escape");
  const before = page.state.reads.length;
  for (const key of ["k", "a", "c", "l", "s", "n", "1", "2"]) await page.key(key);
  await wait(200);
  assert.deepEqual([page.state.reads.length, page.state.refused], [before, []]);
});

test("a desktop app gets the sheets of the state of the round, the closer look and no secondary page", {skip}, async () => {
  const all = ["round_sheets", "closer_look", "strip"], asked = () => tab.run(() => window.asked.filter(([kind]) => kind !== "selection"));
  await page.openRounds([stills()], {host: {capabilities: all}});
  assert.deepEqual([await page.texts(".viewer"), await page.texts("#versions button")], [[], []]);
  await page.key("o");
  await tab.until("the options", () => document.querySelector(".pop.options:popover-open"));
  assert.deepEqual(await page.texts(".menu-column:last-child .menu-row"), ["Group decisions…", "Create rework tickets…", "Create follow-up round…", "Send result to ticket…", "Link ticket…", "Review context…", "Close round…", "Cancel round…", "New round…", "Review types…"]);
  await page.press(".pop.options .menu-row", "Close round…");
  await page.press(".card:nth-child(2) .links button", "Closer look…");
  await page.hit(".card:nth-child(1) .take-screen");
  const ids = {project_id: R.project, round_id: "stills"};
  assert.deepEqual(await asked(), [["round_sheet", {sheet: "close", ...ids, item_id: "s0"}], ["closer_look", {...ids, item_id: "s1", target_id: "target-s1", reference_id: null}],
    ["closer_look", {...ids, item_id: "s0", target_id: "target-s0", reference_id: "0-0"}]]);
  assert.deepEqual(await page.texts(".card:first-child figcaption kbd"), ["1", "2", "3"], "the keys of the app's strip");
  // The strip follows the current item, whichever way it changes.
  await tab.run(() => window.__checklistPage.move(1));
  await tab.until("the proposal", () => window.asked.at(-1)[0] === "selection" && window.asked.at(-1)[1].item_id === "s1");
  await tab.run(() => window.__checklistPage.select("s4"));
  await tab.until("the other proposal", () => window.asked.at(-1)[1].item_id === "s4");
  assert.deepEqual(await tab.run(() => window.asked.at(-1)), ["selection", {...ids, item_id: "s4", target_id: "target-s4", revision: "1"}]);
});

test("the card of the current item leaves its advice to the app's strip, and every other place still says it in full", {skip}, async () => {
  const says = () => tab.run(() => [...document.querySelectorAll(".card")].filter(card => [...card.querySelectorAll(".suggestion, [data-key^='advice:']")].some(node => node.checkVisibility({visibilityProperty: true}))).map(card => card.dataset.item));
  const all = ["s0", "s1", "s2", "s3", "s4", "s5"], others = all.slice(1), strip = {host: {capabilities: ["strip"]}}, more = R.suggest("b0", "needs_look", "The gem is dark");
  const two = (options = {}) => { const round = stills(options); round.items[0].advice = R.item("x", {advice: [round.items[0].advice[0].suggestion, more]}).advice; return round; };
  await page.openRounds([two()], strip);
  assert.deepEqual(await says(), others);
  assert.deepEqual(await page.texts(".card:first-child figcaption"), ["Old master oils1", "Painted theater2Suggested", "Soft watercolor3", "Approved picture"], "the badge stays");
  assert.equal(await tab.run(() => document.querySelector(".card:first-child .notes").innerText.trim()), "Look at: The gem", "the advice leaves only its place");
  await page.press(".card:first-child button", "Details");
  await tab.until("both suggestions in the details", () => /The warm fire stands out best\..*The gem is dark/s.test(document.querySelector("#detail-body").textContent));
  await page.press("#back", "Close");
  // The strip says nothing about advice for a decided item, so its card does. It follows the current item.
  for (const [item, silent] of [["s1", null], ["s4", "s4"], ["s0", "s0"]]) {
    await tab.run(id => window.__checklistPage.select(id), item);
    await tab.until(`the card ${item}`, id => document.querySelector(".card[aria-current=true]")?.dataset.item === id, item);
    assert.deepEqual(await says(), all.filter(one => one !== silent), item);
  }
  const retired = {type: {...R.stillType, retired: true}}, hash = "&round=stills&item=s0";
  for (const [options, how] of [[{}, {}], [{}, {host: {capabilities: ["closer_look"]}}], [{state: "closed"}, strip], [retired, strip]]) {
    await page.openRounds([two(options)], {hash, ...how});
    assert.deepEqual(await says(), all, JSON.stringify([options.state, how]));
  }
  assert.match((await page.texts(".card:first-child .suggestion p"))[0], /The warm fire stands out best\. Advice from the agent that prepared this round\.$/);
});

/* From 1,100 px on, Details stands beside the page. It once shrank to its border there, with one letter in each line (CL-1023). */
test("Details has room for its words at every width, in a browser and in the Mac app", {skip}, async () => {
  for (const [width, least] of [[1000, 380], [1280, 290], [1700, 290]]) {
    for (const host of [undefined, {capabilities: ["chrome", "strip"]}]) {
      await page.openRounds([stills()], {width, height: 860, host});
      await page.press(".card:first-child button", "Details");
      await tab.until("the details", () => /The warm fire stands out best/.test(document.querySelector("#detail-body").textContent));
      const [chrome, left, right, wide, start, end] = await tab.run(() => { const box = document.getElementById("detail").getBoundingClientRect(), list = document.getElementById("main").getBoundingClientRect(); return [document.documentElement.dataset.chrome ?? null, box.left, box.right, box.width, list.left, list.right]; });
      assert.equal(chrome, host ? "host" : null);
      assert.ok(wide >= least && left >= 0 && right <= width + 1, `${width} ${chrome}: ${JSON.stringify([left, right, wide])}`);
      // The app has no places beside the page, so the takes begin at the edge. They end where Details begins, or lie under it.
      if (host) assert.deepEqual([start, Math.round(end)], [0, width > 1100 ? Math.round(left) : width], `the takes at ${width}`);
      assert.deepEqual(await sideways(), [], `${width} ${chrome}`);
    }
  }
});

test("an only candidate is a take, and its number stands nowhere", {skip}, async () => {
  const place = {candidate: 1}, clip = (at, name = "take.mp4") => R.file(name, bytes("take.mp4"), {id: `solo${at}`, file: place}), text = {...place, reference: null, label: "Line", text: "He waits.", truncated: false, size: "9"};
  await page.openRounds([R.round("solo", {items: [R.takeOf(1, [clip(1)]), R.takeOf(2, [clip(2), R.reference("earlier.mp4", bytes("earlier.mp4"), 2, "Earlier take", "o2")])]})]);
  assert.deepEqual(await page.texts(".take-label"), ["Take", "New take", "Earlier take"]);
  await page.openRounds([R.round("words", {type: R.typeOf("text_compare", {}), items: [R.item("w", {title: "Words", files: [clip(3, "steps.mp3")], texts: [text]})]})]);
  assert.deepEqual([await page.texts(".text h4"), await page.texts(".sound .take-label")], [["Line"], ["steps.mp3"]]);
  await page.press(".links button", "Details");
  await tab.until("the text in the details", () => /He waits\./.test(document.querySelector("#detail-body").textContent));
  assert.doesNotMatch((await page.texts("body"))[0], /candidate \d/i);
});

test("a closed round shows its receipt instead of Send, and a retired type offers no change at all", {skip}, async () => {
  const host = {capabilities: ["round_sheets", "strip"]}, menu = async () => { await page.key("o"); await tab.until("the options", () => document.querySelector(".pop.options:popover-open")); return page.texts(".menu-column:last-child .menu-row"); };
  const sent = {sent_at: R.time(), tickets: [R.ticket(1)], unsent: "0", without_ticket: "0"};
  await page.openRounds([stills({state: "closed", result: sent})], {hash: "&round=stills", host, script: receiptClock(false)});
  assert.deepEqual(await menu(), ["Result sent24 December · LAN-1", "Create follow-up round…", "Archive…", "Delete…", "New round…", "Review types…"]);
  await page.openRounds([stills({state: "closed"})], {hash: "&round=stills", host});
  assert.equal((await menu())[0], "The result was not sent before this round closed");
  await page.openRounds([stills({state: "closed", result: sent})], {hash: "&round=stills", script: receiptClock(false)});
  assert.deepEqual(await menu(), ["Result sent24 December · LAN-1"], "a browser can read the receipt");
  await page.openRounds([stills({state: "closed", result: sent})], {hash: "&round=stills", script: receiptClock(true)});
  assert.deepEqual(await menu(), ["Result sent24 December 2026 · LAN-1"]);
  await page.openRounds([stills({type: {...R.stillType, retired: true}})], {hash: "&round=stills", host});
  assert.deepEqual(await menu(), ["New round…", "Review types…"]);
});

test("another version of the app counts as none, and an app that fails says so and changes nothing", {skip}, async () => {
  await page.openRounds([stills()], {host: {version: 2, capabilities: ["strip", "round_sheets"]}});
  assert.equal((await page.texts(".viewer")).length, 1);
  await page.openRounds([stills()], {host: {capabilities: ["round_sheets"]}});
  assert.deepEqual(await page.texts(".viewer"), ["You can look at everything here. Decisions are unavailable in this window."], "an app without its strip");
  await page.openRounds([stills()], {host: {capabilities: ["closer_look"], answer: 'throw new Error("closed");'}});
  await page.press(".links button", "Closer look…");
  await tab.until("the words", () => document.getElementById("announcer").textContent === "The Checklist app could not open this.");
  assert.equal(await tab.run(() => document.querySelectorAll("dialog").length), 0);
});

test("a press on a picture opens the page's own viewer in a browser, and closing it gives the focus back", {skip}, async () => {
  await page.openRounds([stills()]);
  await tab.run(() => document.querySelector(".card .take-screen:nth-child(1)").focus());
  await page.key("Enter", {text: "\r"});
  await tab.until("the viewer", () => document.querySelector("dialog.inspector[open]"));
  await page.key("Escape");
  await tab.until("closed", () => !document.querySelector("dialog"));
  assert.ok(await tab.run(() => document.activeElement.matches(".card .take-screen")));
});

test("every part has a name and a role that a screen reader can use", {skip}, async () => {
  await page.openRounds([takes()], {hash: "&view=directions"});
  const tree = await tab.send("Accessibility.getFullAXTree"), nodes = tree.nodes.filter(node => !node.ignored), named = role => nodes.filter(node => node.role?.value === role).map(node => node.name?.value ?? "");
  assert.deepEqual(named("button").filter(name => !name.trim()), [], "a button without a name");
  assert.equal(await tab.run(() => document.querySelectorAll(".cells > [role=listitem]").length), 8);
  assert.ok(named("group").includes("Directions of Bram · Gather") && named("main").includes("Media review") && named("button").includes("Media review (1)"), JSON.stringify([named("group"), named("main")]));
  assert.ok(named("button").includes("North, Bram · Gather · North · Take 2"));
  await page.openRounds([stills()]);
  const cards = (await tab.send("Accessibility.getFullAXTree")).nodes.filter(node => !node.ignored);
  assert.deepEqual(cards.filter(node => node.role?.value === "article").map(node => node.name.value), Array.from({length: 6}, (_, at) => `Brazier ${at}`));
  assert.deepEqual(cards.filter(node => node.role?.value === "image" && !node.name?.value), []);
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll("h1, h2, h3")].filter(node => node.closest("#main")).map(node => node.tagName)), ["H1", ...Array(6).fill("H2")]);
});

test("D opens the current card’s details and scopes both ticket shortcuts to that card", {skip}, async () => {
  const ids = {project_id: R.project, round_id: "stills"};
  const round = stills();
  await page.openRounds([round], {host: {capabilities: ["round_sheets", "open_ticket"]}});
  await page.key("ArrowDown");
  await page.key("d");
  await tab.until("quick details", () => document.querySelector(".media-summary:popover-open h3")?.textContent.includes("Brazier 1"));
  await page.key("ArrowDown");
  assert.equal(await page.current(), "s1");
  round.items[1].title = "Revised brazier";
  page.change();
  await tab.until("updated quick details", () => document.querySelector(".media-summary:popover-open h3")?.textContent.includes("Revised brazier"));
  await page.press(".media-summary button", "Link ticket…");
  await page.tap("[data-key='quick:s0']");
  await page.press(".media-summary button", "LAN-412");
  assert.deepEqual(await tab.run(() => window.asked), [
    ["round_sheet", {...ids, sheet: "link_item_ticket", item_id: "s1"}],
    ["open_ticket", {project_id: R.project, task_id: "task-412"}]]);
  await page.openRounds([stills({state: "closed"})], {hash: "&round=stills", host: {capabilities: ["round_sheets"]}});
  await page.key("d");
  assert.deepEqual(await page.texts(".media-summary [data-key='quick-link']"), []);
  await page.key("Escape");
  assert.equal(await tab.run(() => Boolean(document.querySelector(".media-summary:popover-open"))), false);
});

test("each missing direction gets a named card without an item or decision target", {skip}, async () => {
  await page.openRounds([takes()], {hash: "&view=directions"});
  assert.equal(await tab.run(() => document.querySelectorAll(".cell.none article.missing-direction").length), 5);
  assert.equal(await tab.run(() => document.querySelectorAll(".cell.none :is([data-item], button)").length), 0);
  assert.match(await tab.run(() => document.querySelector('[data-place="E"] article').getAttribute("aria-label")), /Gather, East, No take yet/);
});
