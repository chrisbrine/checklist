import assert from "node:assert/strict";
import {test} from "node:test";
import {can, choose, comeBack, compass, compassNow, inDirections, openLooks, page, proposals, state, step, steps, tab, told, until, useReturns} from "./testing/return-page.js";
import {skip, wait} from "./testing/round-page.js";

/* CL-896: whatever the page reads on its way back, one part has at most 30 requests for items and starts none after half of the deadline. */
useReturns();

const picker = "[data-key='round:group']", lookingFor = "Looking for the place that you had open…", most = 30, half = 7_500;
/** Runs in the page before anything else: writes down each request for items of the older round, also a refused one, and can send number `late` late. */
const spy = (delay, late) => {
  const send = window.fetch;
  window.itemReads = [];
  window.fetch = async (...args) => {
    const url = String(args[0]?.url ?? args[0]);
    if (!url.includes("/looks/items?")) return send(...args);
    const query = new URL(url, location.href).searchParams, view = JSON.parse(atob((query.get("filter") ?? "").replaceAll("-", "+").replaceAll("_", "/")) || "{}");
    const read = {at: performance.now(), end: Infinity, from: Number(query.get("cursor")?.split("-")[1] ?? 0), isGroup: Boolean(view.same_as), isFiltered: view.dispositions?.length > 0, proposed: window.asked?.filter(([kind]) => kind === "selection").length ?? 0};
    window.itemReads.push(read);
    if (window.itemReads.length === late) await new Promise(done => setTimeout(done, delay));
    try {
      const reply = await send(...args);
      Object.assign(read, {isHere: reply.ok, isRefused: reply.status === 409});
      return reply;
    } finally { read.end = performance.now(); }
  };
};
/** Opens the page again with a note, as the app does. The round changes before each request for items that `refuse` numbers, so its cursor is refused, and number `fail` fails. */
const reopen = async (rounds, place, {delay = 0, late = 1, refuse = [], fail = 0} = {}) => {
  const reads = [], {identifier} = await tab.send("Page.addScriptToEvaluateOnNewDocument", {source: `if (location.protocol === "http:") (${spy})(${delay}, ${late})`});
  let count = 0;
  reads.push = read => {
    if (/^rounds\/looks\/items\?/.test(read)) count += 1;
    else return Array.prototype.push.call(reads, read);
    if (refuse.includes(count)) state.version += 1;
    if (count === fail) state.failsOnce = "/items";
    return Array.prototype.push.call(reads, read);
  };
  try { await page.openRounds(rounds, {ready: "#main", state: {reads}, host: {capabilities: can, place}}); }
  finally { await tab.send("Page.removeScriptToEvaluateOnNewDocument", {identifier}); }
};
/** The parts of all reads so far. Between two parts the page waits a second after the last answer. */
const parts = async () => {
  const all = await tab.run(() => window.itemReads.map(read => ({...read, end: Number.isFinite(read.end) ? read.end : read.at}))), found = [];
  let end = -Infinity;
  for (const read of all) {
    if (read.at - end > 900) found.push([]);
    found.at(-1).push(read);
    end = Math.max(end, read.end);
  }
  return found;
};
const assertBudget = async () => {
  const found = await parts();
  assert.deepEqual(found.map(reads => reads.length).filter(count => count > most), [], `requests of the parts: ${found.map(reads => reads.length)}`);
  assert.deepEqual(found.map(reads => Math.round(reads.at(-1).at - reads[0].at)).filter(late => late > half), [], "no request after half of the deadline");
  return found;
};
/** Between two parts the compass keeps what it has: only the first page of each answer is read again. */
const assertNoneTwice = async () => {
  const pages = (await parts()).flat().filter(({isGroup, isHere, from}) => isGroup && isHere && from).map(({isFiltered, from}) => `${isFiltered}:${from}`);
  assert.equal(new Set(pages).size, pages.length, `further pages of the group: ${pages}`);
};
const isLooking = () => tab.until("the search", words => document.querySelector("#list").textContent === words, lookingFor);
const groupsNow = async () => (await compassNow()).groups.length;
const walk = (count, first = 1) => Array.from({length: count}, (_, at) => step(`w${first + at}`, "Walk", compass[at % 8], Math.floor(at / 8) + 1));
const runs = Array.from({length: 1_660}, (_, at) => [`r${at}`, `Run${Math.floor(at / 8)}`, compass[at % 8]]);
/** 1,660 unrelated takes in 208 groups, and the Walk takes behind the first one. */
const longRound = count => {
  const items = runs.map(one => step(...one));
  items.splice(1, 0, ...walk(count));
  return steps(...items);
};
/** The page's own note in Directions: Walk is chosen, and Waiting is on. All 209 groups were known. */
const leave = async rounds => {
  await openLooks(rounds);
  await inDirections();
  await page.hit(picker);
  await until("all groups", async () => await groupsNow() === 209);
  await page.key("Escape");
  await choose("Bram · Walk");
  await until("the group", async () => (await compassNow()).title === "Bram · Walk");
  await page.tap("[data-key='filter:pending']");
  await until("the note", async () => { const {item, group, groups, options} = JSON.parse((await told()).place); return item?.startsWith("w") && group?.isChosen && groups === 209 && options.disposition === "pending"; });
  return (await told()).place;
};
/** The page is back: the group with all its takes, the item, one proposal, and later all groups. */
const assertBack = async (item, takes) => {
  await until("the compass", async () => (await compassNow()).title === "Bram · Walk");
  assert.deepEqual([await page.current(), await proposals(), (await compassNow()).dim, await page.texts(".notice")], [item, [item], [], []]);
  await until("all groups", async () => await groupsNow() === 209);
  const read = (await parts()).flat(), first = read.findIndex(({proposed}) => proposed > 0);
  for (const isFiltered of [false, true]) {
    const pages = read.filter(one => one.isGroup && one.isFiltered === isFiltered && !one.isRefused), before = first < 0 ? pages : pages.filter(one => read.indexOf(one) < first);
    assert.equal(new Set(before.map(({from}) => from)).size, Math.ceil(takes / 50), `all pages of the group were read before the proposal, with${isFiltered ? "" : "out"} the filter`);
  }
  assert.deepEqual([await page.current(), await proposals()], [item, [item]], "the item is proposed once");
};

for (const takes of [112, 240]) {
  test(`a group of ${takes} takes with a filter comes back within the parts, with all groups behind it`, {skip}, async () => {
    const rounds = longRound(takes);
    await reopen(rounds, await leave(rounds));
    await assertBack("w1", takes);
    assert.ok((await assertBudget()).length >= 2, "the groups do not fit into one part");
  });

  test(`a group of ${takes} takes behind page 24 comes back when all noted takes are gone`, {skip}, async () => {
    const rounds = longRound(3), place = await leave(rounds);
    rounds[1].items.splice(1, 3);
    rounds[1].items.splice(1_200, 0, ...walk(takes, 4));
    await reopen(rounds, place);
    await assertBack("w4", takes);
    await assertBudget();
    await assertNoneTwice();
  });
}

test("after a slow first page the compass waits for the next part", {skip}, async () => {
  const rounds = longRound(112), place = await leave(rounds);
  await reopen(rounds, place, {delay: 7_850});
  await tab.until("the first page", () => Number.isFinite(window.itemReads[0]?.end));
  await wait(300);
  await assertBudget();
  await isLooking();
  assert.deepEqual([(await parts()).map(reads => reads.length), await proposals(), await told()], [[1], [], null]);
  await assertBack("w1", 112);
  const [first, second] = await assertBudget();
  assert.deepEqual([first.length, second.filter(({isGroup}) => isGroup).length], [1, 7]);
});

for (const last of [29, 30, 31]) {
  test(`a cursor that is refused at request ${last} makes no part longer`, {skip}, async () => {
    const rounds = longRound(3), place = await leave(rounds);
    rounds[1].items.splice(1, 3);
    rounds[1].items.push(step("w4", "Walk", "W"));
    await reopen(rounds, place, {refuse: [last]});
    await assertBack("w4", 1);
    assert.equal((await assertBudget()).flat().filter(({isRefused}) => isRefused).length, 1);
  });

  test(`the same at request ${last} for an item far down in the list`, {skip}, async () => {
    const rounds = longRound(0), note = {round: "looks", item: "r1640", view: "list", options: {}, setAside: null, group: null, picks: {}, groups: 0, anchors: [{item: "r1650", top: 300}]};
    await reopen(rounds, JSON.stringify(note), {refuse: [last]});
    await until("the item", async () => await page.current() === "r1640");
    assert.deepEqual([await proposals(), await page.texts(".notice")], [["r1640"], []]);
    await assertBudget();
  });
}

test("two refused cursors in one part count for two requests each", {skip}, async () => {
  const rounds = longRound(3), place = await leave(rounds);
  rounds[1].items.splice(1, 3);
  rounds[1].items.push(step("w4", "Walk", "W"));
  await reopen(rounds, place, {refuse: [32, 36]});
  await assertBack("w4", 1);
  assert.equal((await assertBudget()).flat().filter(({isRefused}) => isRefused).length, 2);
});

test("a cursor that is refused after the time of a part starts nothing again before the next one", {skip}, async () => {
  const rounds = longRound(3), place = await leave(rounds);
  rounds[1].items.splice(1, 3);
  rounds[1].items.push(step("w4", "Walk", "W"));
  await reopen(rounds, place, {delay: 7_600, late: 5, refuse: [5]});
  await tab.until("the refusal", () => window.itemReads[4]?.isRefused);
  await wait(300);
  // That is no failure of the page, so it goes on to say that it looks.
  assert.deepEqual([await tab.run(() => document.querySelector("#list").textContent), (await assertBudget()).map(reads => reads.length)], [lookingFor, [5]]);
  await assertBack("w4", 1);
  await assertBudget();
});

for (const at of [3, 5, 29]) {
  test(`request ${at} fails, and the way back goes on where it was`, {skip}, async () => {
    const rounds = longRound(3), place = await leave(rounds);
    rounds[1].items.splice(1, 3);
    rounds[1].items.splice(at < 10 ? 1 : 1_200, 0, ...walk(240, 4));
    await reopen(rounds, place, {fail: at});
    await assertBack("w4", 240);
    await assertBudget();
    await assertNoneTwice();
  });
}

test("a take that comes while the compass is half read is there at the end", {skip}, async () => {
  const rounds = longRound(3), place = await leave(rounds);
  rounds[1].items.splice(1, 3);
  rounds[1].items.splice(1_200, 0, ...walk(240, 4));
  await reopen(rounds, place);
  await isLooking();
  // The first pages of both answers are here now. The new take is on the first page and the newest one of its direction.
  assert.ok((await parts()).flat().some(({isGroup, from}) => isGroup && from), "the compass is half read");
  rounds[1].items.splice(1_200, 0, step("w999", "Walk", "E", 999));
  page.change();
  await assertBack("w4", 241);
  await until("the new take", async () => (await compassNow()).takes.includes("w999"));
  await assertBudget();
});

test("a filtered answer that is whole already is compared again before it counts", {skip}, async () => {
  // Only the first of 240 takes waits, so the answer with the filter has one page. The other one goes on in the next part.
  const rounds = longRound(3), place = await leave(rounds), takes = walk(240, 4).map((take, at) => (at ? {...take, disposition: "accepted"} : take));
  rounds[1].items.splice(1, 3);
  rounds[1].items.splice(1_200, 0, ...takes);
  await reopen(rounds, place);
  await isLooking();
  assert.deepEqual((await parts()).flat().filter(({isGroup, isFiltered, from}) => isGroup && isFiltered && from), []);
  rounds[1].items.splice(1_200, 0, step("w999", "Walk", "E", 999));
  page.change();
  await until("the new take", async () => (await compassNow()).takes.includes("w999"));
  const {takes: shown, dim} = await compassNow();
  assert.deepEqual([dim.includes("w999"), dim.length, await page.current(), await proposals()], [false, shown.length - 2, "w4", ["w4"]], "only what waits is bright");
  await assertBudget();
});
