/* Both pages in every room: the three layouts, enlarged text, zoom, light and dark. Nothing is cut, everything can be hit and read. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {agent, computer, event, minutesAgo, projects, received, skip, useBench, work} from "./workspace-agents-bench.test.js";

const long = "Repaint the harbor at dusk with the new light table and compare it with the approved picture", word = "Donaudampfschifffahrtsgesellschaftskapitän";
const rooms = {
  wide: {width: 1440, height: 900}, "just wide": {width: 1100, height: 740}, compact: {width: 900, height: 650}, narrow: {width: 700, height: 800},
  phone: {width: 390, height: 844, isPhone: true}, "small phone": {width: 320, height: 640, isPhone: true},
  "1,280 px at 200 percent zoom": {width: 640, height: 400}, "text at 180 percent": {width: 1440, height: 900, scale: 1.8}, "text at 180 percent in a small window": {width: 576, height: 700, scale: 1.8},
};
const states = [["queued"], ["relayed"], ["fenced"], ["failed"], ["uncertain"], ["saved_for_pickup"], ["acknowledged", minutesAgo(2)]];
const agents = () => ({
  computers: [computer("mill", `Mill ${word}`, [agent("one", {label: `Painter ${word}`, stated_role: {role: "tester", note: long, stated_at: minutesAgo(9)}, work: [work("HARBOR-1200", long), work("HL-2", long, {role: "reviewer"}), work("HL-3", long)]}),
    agent("two", {work: [work("HL-4", long, {role: "reviewer"})]}), agent("three", {activity: "quiet"}), agent("four", {work: [work("HL-T1", long, {role: "orchestrator", kind: "triage"})]})])],
  sessions: [agent("gone", {lifecycle: "ended"})],
  received: states.map(([delivery_state, acknowledged_at = null], at) => received(`n${at}`, {task_id: at % 2 ? "t1" : null, task_key: at % 2 ? "HARBOR-1200" : null, task_title: long, status_category: "active", purpose: "blocker", action_requested: long,
    expected_response_state: "partially_answered", text_preview: `${long} ${word}`, sender: `Sender ${word}`, delivery_state, acknowledged_at})),
});
const events = () => ({events: Array.from({length: 60}, (_, at) => event(`e${at}`, at % 2 ? "review_recorded" : `${word}_changed`, at * 40, {task_id: "t1", data: {reason: at % 3 ? `${long} ${word}` : undefined}}))});
let bench, tab, state;

useBench(given => { ({bench, tab, state} = given); });

/** Runs in the page: the parts that are cut, stand outside, or are too small to hit. */
function cutParts(least) {
  const isCut = node => node.clientWidth && node.scrollWidth > node.clientWidth + 1 && getComputedStyle(node).display !== "inline" && !node.matches("input, select, .pane");
  const isOutside = ({left, right, width}) => width && (left < -0.5 || right > innerWidth + 0.5);
  const isSmall = (node, {width, height}) => node.matches("button, select, input") && (width < 24 || height < least);
  const shown = [...document.querySelectorAll("#main *, #detail *")].filter(node => node.checkVisibility() && !node.closest(".visually-hidden, svg"));
  const found = shown.flatMap(node => {
    const box = node.getBoundingClientRect(), faults = [isCut(node) && "cut", isOutside(box) && "outside", isSmall(node, box) && "too small"].filter(Boolean);
    return faults.map(fault => `${fault}: ${node.textContent.trim().slice(0, 40) || node.className} ${Math.round(box.width)} x ${Math.round(box.height)} at ${Math.round(box.left)}`);
  });
  return {found: document.scrollingElement.scrollWidth > innerWidth ? [...found, "the window scrolls sideways"] : found, count: shown.length};
}

/** Runs in the page: words with less than 4.5 to 1 against what is behind them, and the lowest contrast there is. */
function weakWords() {
  const pen = Object.assign(document.createElement("canvas"), {width: 1, height: 1}).getContext("2d", {willReadFrequently: true});
  const light = color => {
    pen.clearRect(0, 0, 1, 1);
    pen.fillStyle = color;
    pen.fillRect(0, 0, 1, 1);
    const [red, green, blue] = [...pen.getImageData(0, 0, 1, 1).data].map(part => (part / 255 <= 0.04045 ? part / 255 / 12.92 : ((part / 255 + 0.055) / 1.055) ** 2.4));
    return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
  };
  const isClear = node => /^transparent$|, 0\)$/.test(getComputedStyle(node).backgroundColor);
  const behind = node => (node && isClear(node) ? behind(node.parentElement) : getComputedStyle(node ?? document.body).backgroundColor);
  const contrast = (node, part) => { const [one, other] = [light(getComputedStyle(node, part).color), light(behind(node))].sort((a, b) => b - a); return (one + 0.05) / (other + 0.05); };
  const hasWords = node => node.checkVisibility() && !node.closest(".visually-hidden") && [...node.childNodes].some(part => part.nodeType === Node.TEXT_NODE && part.textContent.trim());
  const all = [...[...document.querySelectorAll("#main *, #detail *")].filter(hasWords).map(node => [node.textContent.slice(0, 40), contrast(node)]), ...[...document.querySelectorAll("[placeholder]")].map(node => [node.placeholder, contrast(node, "::placeholder")])];
  return {found: all.filter(([, ratio]) => ratio < 4.5).map(([words, ratio]) => `hard to read: ${words} ${ratio.toFixed(2)}`), least: Math.min(...all.map(([, ratio]) => ratio))};
}

/** Runs in the page: headings that repeat or skip a level, and buttons that open a part that is not there. */
function wrongNames() {
  const headings = [...document.querySelectorAll("h1, h2, h3, h4, h5")].filter(node => node.checkVisibility() && !node.closest(".rail")), words = headings.map(node => node.textContent), levels = [1, ...headings.map(node => Number(node.tagName[1]))];
  const lost = [...document.querySelectorAll("[aria-controls]")].map(node => node.getAttribute("aria-controls")).filter(id => !document.getElementById(id));
  return [...words.filter((text, at) => words.indexOf(text) !== at).map(text => `repeats: ${text}`), ...words.filter((_text, at) => levels[at + 1] > levels[at] + 1).map(text => `skips a level: ${text}`), ...lost.map(id => `no part ${id}`)];
}

async function looked(isPhone) {
  const cut = await tab.run(cutParts, isPhone ? 43.5 : 23.5), weak = await tab.run(weakWords);
  assert.deepEqual([...cut.found, ...weak.found, ...await tab.run(wrongNames)], []);
  return {count: cut.count, least: weak.least};
}

for (const [name, room] of Object.entries(rooms)) {
  for (const isDark of [false, true]) {
    test(`Agents, ${name}, ${isDark ? "dark" : "light"}: nothing is cut, and all of it can be hit and read`, {skip}, async t => {
      const isWide = room.width >= 1100 && !room.scale;
      await bench.open("agents", agents(), {...room, isDark});
      await bench.press("scope:quiet");
      await tab.until("the quiet one", () => document.querySelectorAll(".agent-row").length === 4);
      await looked(room.isPhone);
      assert.equal(await tab.run(() => document.getElementById("detail").checkVisibility()), false, "no empty pane");
      await bench.press('session:["alpha","one"]');
      await tab.until("the notes", () => document.querySelector(".note-group"));
      for (const key of ["note:n0", "note:n1", "session:details"]) await bench.press(key);
      const {count, least} = await looked(room.isPhone);
      assert.ok(count > 100, `${count} parts looked at`);
      assert.equal(await tab.run(() => document.getElementById("main").checkVisibility()), isWide, "the session stands beside the list only where there is room");
      t.diagnostic(`lowest contrast ${least.toFixed(2)}`);
    });
    test(`Activity, ${name}, ${isDark ? "dark" : "light"}: nothing is cut, and all of it can be hit and read`, {skip}, async () => {
      const given = events();
      await bench.open("activity", given, {...room, isDark});
      await looked(room.isPhone);
      await bench.press("page:next_cursor");
      await tab.until("the second page", () => document.querySelector("[data-key='page:next_cursor'][aria-disabled]"));
      given.events.unshift(event("new", "brand_new", 0));
      await bench.live();
      await bench.press("times:exact");
      assert.equal((await bench.text(".newer")).length, 1);
      await looked(room.isPhone);
    });
  }
}

test("the page has its landmarks, and a reader hears each change once", {skip}, async () => {
  await bench.open("agents", agents());
  assert.deepEqual(await tab.run(() => ["main", "aside", "nav", "header"].map(name => document.querySelectorAll(name).length > 0)), [true, true, true, true]);
  assert.equal(await tab.run(() => document.querySelectorAll("[aria-live]").length), 1);
  await bench.open("activity", events());
  assert.deepEqual(await tab.run(() => [document.querySelector("[role=search] input").getAttribute("aria-label"), document.querySelector(".page-steps").getAttribute("aria-label")]), ["Search events and reasons", "Pages"]);
});

/* The findings of the second review of Agents. They stand here because workspace-agents-browser.test.js has no room left. */
const one = 'session:["alpha","one"]', mill = 'machine:["alpha","mill"]', ridge = 'machine:["alpha","ridge"]', changes = ["Give full access…", "Rename computer…", "Revoke computer…"];
/** The computer under Details, the head, the buttons that change a computer, and whether the page says that the session left the list. */
const details = () => tab.run(() => ({computer: document.querySelector(".proofs dd").textContent, head: document.getElementById("detail-heading").textContent,
  targets: [...document.querySelectorAll(".computer-changes button")].map(node => node.dataset.key.split(":").at(-1)), isGone: document.getElementById("detail-body").innerText.includes("not in the list any more")}));

/** Session one moves from Mill to Ridge while the lists of both computers fail, on a server without the work view. */
async function movedWhileListsFail() {
  const session = agent("one"), stay = agent("stay"), other = agent("other", {machine_id: "ridge"});
  await bench.open("agents", {computers: [computer("mill", "Mill", [session, stay]), computer("ridge", "Ridge", [other])], sessions: [session, stay, other]}, {hasWork: false});
  for (const key of [mill, ridge]) await bench.press(key);
  await tab.until("both lists", () => document.querySelectorAll(".agent-row").length === 3);
  await bench.press(one);
  await bench.press("session:details");
  await tab.run(() => { window.firstButtons = [...document.querySelectorAll(".computer-changes button")]; });
  state.refuse = path => (path.startsWith("/v1/agents?") ? 503 : null);
  Object.assign(session, {machine_id: "ridge", label: "Moved one"});
  state.computers = [computer("mill", "Mill", [stay]), computer("ridge", "Ridge", [session, other])];
  assert.equal(await bench.live(), "TemporaryReadFailure");
  state.refuse = () => null;
  return {session, stay, other};
}
const retried = async (key, left) => {
  await bench.press(`${key}:retry`);
  await tab.until("the list", count => document.querySelectorAll("#list .trouble").length === count && !document.querySelector("#list").innerText.includes("Retrying"), left);
};

test("a session that moved is followed when the list of its old computer is tried again first", {skip}, async () => {
  await movedWhileListsFail();
  await retried(mill, 1);
  assert.deepEqual(await details(), {computer: "Mill", head: "Session one", targets: [], isGone: true}, "no list has it now, so no computer can be changed");
  await retried(ridge, 0);
  assert.deepEqual(await details(), {computer: "Ridge", head: "Moved one", targets: ["ridge", "ridge", "ridge"], isGone: false});
  for (const words of changes) await bench.pressWords(words, "#detail");
  assert.deepEqual(await bench.asked(), ["grant", "rename", "revoke"].map(kind => ["computer", kind, {project: "alpha", machine: "ridge"}]));
});

test("a session that moved is followed when the list of its new computer is tried again first", {skip}, async () => {
  await movedWhileListsFail();
  await retried(ridge, 1);
  assert.deepEqual(await details(), {computer: "Ridge", head: "Moved one", targets: [], isGone: false}, "the old list still has it on Mill, so nobody can be sure");
  await retried(mill, 0);
  assert.deepEqual((await details()).targets, ["ridge", "ridge", "ridge"]);
});

/* The finding of the third review: a list that cannot be read is no proof of a computer, however long that takes. */
const failing = wanted => { state.refuse = path => (path.includes(wanted) ? 503 : null); };
/** What the buttons that stand there now, and then those that stood there before the move, ask for. */
const pressedAll = () => tab.run(() => {
  const nodes = [...document.querySelectorAll(".computer-changes button")];
  for (const node of [...nodes, ...window.firstButtons]) node.click();
  return window.asked.splice(0).map(([, kind, target]) => `${kind} ${target.machine}`);
});

test("the list of the old computer fails again and again: no computer can be changed until both lists are read", {skip}, async () => {
  await movedWhileListsFail();
  assert.deepEqual([(await details()).targets, await pressedAll()], [[], []], "both lists failed");
  failing("/v1/agents?");
  for (const key of [mill, mill, ridge]) await retried(key, 2);
  assert.deepEqual([(await details()).targets, await pressedAll()], [[], []], "every Retry failed too");
  failing("nothing");
  await retried(mill, 1);
  await retried(ridge, 0);
  assert.deepEqual([await details(), await pressedAll()], [{computer: "Ridge", head: "Moved one", targets: ["ridge", "ridge", "ridge"], isGone: false}, ["grant ridge", "rename ridge", "revoke ridge"]]);
});

for (const isEnded of [true, false]) {
  test(`the old computer never comes back from a failed list after the session ${isEnded ? "ended" : "moved on"}`, {skip}, async () => {
    const {session, stay, other} = await movedWhileListsFail(), last = {computer: "Ridge", head: "Moved one", targets: [], isGone: true};
    failing("machine_id=mill");
    await retried(ridge, 1);
    assert.deepEqual([await details(), await pressedAll()], [{...last, isGone: false}, []]);
    Object.assign(session, isEnded ? {lifecycle: "ended"} : {machine_id: "harbor", label: "On Harbor"});
    state.computers = [computer("mill", "Mill", [stay]), computer("ridge", "Ridge", [other]), ...(isEnded ? [] : [computer("harbor", "Harbor", [session])])];
    assert.equal(await bench.live(), "TemporaryReadFailure");
    assert.deepEqual([await details(), await pressedAll()], [last, []], "Ridge lost it, and the old row of Mill proves nothing");
    await retried(mill, 1);
    assert.deepEqual([await details(), await pressedAll()], [last, []], "another failed Retry");
    await bench.press(one);
    assert.deepEqual(await bench.text("#detail-heading"), ["Moved one"], "the old row, pressed again, does not bring the old computer back either");
    await bench.press("session:details");
    if (!isEnded) {
      await bench.press('machine:["alpha","harbor"]');
      await tab.until("Harbor", () => document.getElementById("detail-heading").textContent === "On Harbor");
      assert.deepEqual([(await details()).targets, await pressedAll()], [[], []], "Mill still says something else");
    }
    failing("nothing");
    await retried(mill, 0);
    assert.deepEqual([await details(), await pressedAll()], isEnded ? [last, []]
      : [{computer: "Harbor", head: "On Harbor", targets: ["harbor", "harbor", "harbor"], isGone: false}, ["grant harbor", "rename harbor", "revoke harbor"]]);
    assert.deepEqual(tab.problems, []);
  });
}

test("with the work view too, a computer can be changed only while the last read of each of its lists went well", {skip}, async () => {
  const session = agent("one"), given = [computer("mill", "Mill", [session]), computer("ridge", "Ridge", [agent("other", {machine_id: "ridge"})])];
  await bench.open("agents", {computers: given, sessions: [session, agent("gone", {lifecycle: "ended"})]});
  for (const key of ["scope:quiet", one, "session:details", `${mill}:ended`]) await bench.press(key);
  await tab.until("the ended one", () => document.querySelectorAll(".agent-row").length === 3);
  assert.deepEqual((await details()).targets, ["mill", "mill", "mill"]);
  for (const part of ["/roster", "machine_id=mill"]) {
    failing(part);
    assert.equal(await bench.live(), "TemporaryReadFailure");
    assert.deepEqual([(await details()).targets, (await bench.text(".agent-row")).length], [[], 3], `${part}: the rows stay to read`);
    failing("nothing");
    assert.equal(await bench.live(), "current");
    assert.deepEqual((await details()).targets, ["mill", "mill", "mill"]);
  }
});

test("a newer list without the session takes the buttons, though an older one still has it", {skip}, async () => {
  const session = agent("one"), stay = agent("stay");
  await bench.open("agents", {computers: [computer("mill", "Mill", [session, stay])], sessions: [session, stay]}, {hasWork: false});
  for (const key of ["scope:quiet", mill, one, "session:details", `${mill}:ended`]) await bench.press(key);
  await tab.until("both lists", () => window.page.parts.size === 2 && [...window.page.parts.values()].every(part => part.isRead));
  assert.deepEqual((await details()).targets, ["mill", "mill", "mill"]);
  Object.assign(session, {machine_id: "ridge"});
  await tab.run(key => window.page.readPart(key), mill);
  assert.deepEqual((await details()).targets, [], "the list with the ended ones is older");
  assert.equal(await bench.live(), "current");
  assert.deepEqual([(await details()).targets, (await details()).isGone], [[], true]);
});

test("an open session stays in the list while the newest list that had it is closed", {skip}, async () => {
  const session = agent("one");
  await bench.open("agents", {computers: [computer("mill", "Mill", [session])], sessions: [session]}, {hasWork: false});
  for (const key of ["scope:quiet", mill, one, "session:details", `${mill}:ended`]) await bench.press(key);
  await tab.until("both lists", () => window.page.parts.size === 2 && [...window.page.parts.values()].every(part => part.isRead));
  state.held = [];
  await bench.press("scope:quiet");
  await bench.holds(3);
  bench.release("roster");
  await tab.until("the computers", () => !window.page.list.isLoading);
  assert.deepEqual(await details(), {computer: "Mill", head: "Session one", targets: ["mill", "mill", "mill"], isGone: false}, "the list of Mill is older, and it says the same");
  bench.release("", true);
});

test("a folded computer still tells where its open session is, and its lists open again", {skip}, async () => {
  const session = agent("one");
  await bench.open("agents", {computers: [computer("mill", "Mill", [session])], sessions: [session, agent("gone", {lifecycle: "ended"})]}, {hasWork: false});
  for (const key of ["scope:quiet", mill, one, "session:details", `${mill}:ended`]) await bench.press(key);
  await tab.until("the ended one", () => document.querySelectorAll(".agent-row").length === 2);
  await bench.press(mill);
  assert.equal(await bench.live(), "current");
  assert.deepEqual(await details(), {computer: "Mill", head: "Session one", targets: ["mill", "mill", "mill"], isGone: false});
  await tab.run(() => window.page.close());
  const reads = state.reads.length;
  await bench.live();
  assert.equal(state.reads.length - reads, 1, "without an open session a folded computer is not read");
  await bench.press(mill);
  await tab.until("the session", () => document.querySelector(".agent-row"));
  assert.deepEqual(tab.problems, []);
});

const threeProjects = () => ({computers: projects.map(({id}) => computer("mill", `Mill of ${id}`, [agent("one", {project_id: id, label: `Agent of ${id}`})], {project_id: id})), pageRows: 2, received: [received("n", {truncated: true})]});
/** From now on the server has nothing of alpha for this reader. */
const withoutAlpha = () => { state.version += 1; state.computers = state.computers.filter(row => row.project_id !== "alpha"); };
const cursors = from => state.reads.slice(from).filter(path => path.includes("/roster")).map(path => new URL(path, "http://x").searchParams.get("cursor"));

test("a refusal for one project takes the cursor of the list with it, and the others are read from the first page", {skip}, async () => {
  await bench.open("agents", threeProjects());
  await bench.press(one);
  await tab.until("the note", () => document.querySelector(".note-group"));
  state.refuse = path => (path.includes("message_id") ? 403 : null);
  withoutAlpha();
  const from = state.reads.length;
  await bench.press("note:n");
  await tab.until("the refusal", () => !window.page.panel.agent);
  await tab.run(() => { for (const node of document.querySelectorAll("#list button")) if (/more/i.test(node.innerText)) node.click(); });
  await tab.until("the other projects", () => document.querySelectorAll(".agent-row").length === 2 && !window.page.list.isLoading);
  assert.deepEqual(await bench.text("#list h2"), ["Paper lanterns", "Quiet orchard"]);
  assert.deepEqual(cursors(from), [null], "the list was read again by itself, and no old cursor was sent");
  assert.match((await tab.run(() => window.said)).at(-1), /^Harbor lights: Agent reading is not granted/, "a screen reader hears why the session went");
});

test("a roster from before a refusal counts for nothing, with its rows and its cursor", {skip}, async () => {
  await bench.open("agents", threeProjects());
  await bench.press(one);
  await tab.until("the note", () => document.querySelector(".note-group"));
  Object.assign(state, {held: [], refuse: path => (path.includes("/received") ? 403 : null)});
  const from = state.reads.length;
  await tab.run(() => { window.done = window.live(); });
  await bench.holds(2);
  bench.release("received");
  await tab.until("the refusal", () => !window.page.panel.agent);
  assert.equal(await tab.run(() => window.page.list.next), null, "the old cursor is gone at once");
  await tab.run(() => { void window.page.more(); });
  withoutAlpha();
  bench.release("", true);
  assert.equal(await tab.run(() => window.done), "current");
  assert.deepEqual([await bench.text("#list h2"), cursors(from).some(Boolean)], [["Paper lanterns", "Quiet orchard"], false]);
  assert.equal(await tab.run(() => window.signedOut), 0);
});
