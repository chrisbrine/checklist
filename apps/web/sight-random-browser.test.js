import assert from "node:assert/strict";
import {afterEach, test} from "node:test";
import {R, skip, useRounds, wait} from "./testing/round-page.js";
import {RoundReads} from "./testing/round-server.js";
import {agrees, ask, look, openBesideStrip, players, wheel} from "./testing/strip.js";

/* CL-1023: scrolls, presses, keys, decisions, live changes, new versions, refreshes and a strip that changes its height, in a random order. At no moment may a press on
 * the strip decide a take that is not on the screen, nor an older version beside newer Details/cards, nor after a scroll one that shows less of itself than another. After each rest all three names are the same. */
let page, tab, clip;
useRounds(made => { ({page, tab} = made); clip = made.bytes("take.mp4"); });
const pendingTimers = new Set();
afterEach(() => {
  if (page) page.state.read = null;
  for (const id of pendingTimers) clearTimeout(id);
  pendingTimers.clear();
});

/** A small generator, so that a failed order can be run again by its number: SIGHT_SEED=7 node --test sight-random-browser.test.js */
function dice(seed) {
  let state = seed;
  return limit => {
    state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
    return ((state ^ (state >>> 13)) >>> 0) % limit;
  };
}

/** Looks at each frame, as a press could come at any time. The guard of the app takes one only after 400 calm milliseconds, so the look waits as long. */
function witness() {
  window.wrong = [];
  let calm = 0, before = null, scrolled = null, isWheel = false, height = innerHeight;
  const size = () => `${document.getElementById("main").scrollHeight}:${innerHeight}`;
  const shares = () => {
    const top = document.querySelector(".list-pane > .pane-head").getBoundingClientRect().bottom;
    return new Map([...document.querySelectorAll(".card[data-item]")].map(card => {
      const box = card.querySelector(".body > .main").getBoundingClientRect(), seen = Math.max(0, Math.min(box.bottom, innerHeight) - Math.max(box.top, top));
      return [card.dataset.item, Math.min(1, seen / Math.min(box.height, innerHeight - top) / .9)];
    }));
  };
  const checkVersion = (decides, hasDetails) => {
    const [, version] = (window.strip.selected ?? "").split(",");
    if (!version) return;
    const shown = hasDetails
      ? document.querySelector("#detail-body [data-version]")?.dataset.version
      : document.querySelector(`.card[data-item="${decides}"]`)?.dataset.version;
    if (shown !== version) window.wrong.push(`${hasDetails ? "Details" : "Card"} version ${shown ?? null} beside strip ${version}`);
  };
  const judge = decides => {
    const detail = document.getElementById("detail"), hasDetails = detail.checkVisibility(), name = document.getElementById("detail-heading").textContent.trim();
    const title = document.querySelector(`.card[data-item="${decides}"] .quick-title`)?.textContent.trim();
    if (hasDetails && title && name !== title) window.wrong.push(`${title} beside Details of ${name}`);
    checkVersion(decides, hasDetails);
    const all = shares(), own = all.get(decides) ?? 0, [best, most] = [...all].reduce((one, other) => (other[1] > one[1] ? other : one), ["", 0]);
    if (own < .31) window.wrong.push(`${decides} at ${own.toFixed(2)}`);
    // Since the last scroll nobody chose anything, and the page kept its height.
    else if (!hasDetails && scrolled === size() && own < most - .025) window.wrong.push(`${decides} at ${own.toFixed(2)} while ${best} shows ${most.toFixed(2)}`);
  };
  const frame = () => {
    const decides = window.strip.decides();
    if (innerHeight !== height) [calm, height] = [performance.now(), innerHeight];
    if (decides !== before) [calm, before] = [performance.now(), decides];
    if (decides && performance.now() - calm > 400 && window.wrong.length < 9) judge(decides);
    requestAnimationFrame(frame);
  };
  // Only what follows the wheel is a scroll of the owner. WebKit tells the end of the page's own movement late.
  document.addEventListener("scroll", () => { if (window.isScroll && isWheel) scrolled = size(); }, {capture: true, passive: true});
  window.step = isScroll => { [window.isScroll, isWheel] = [isScroll, false]; if (!isScroll) scrolled = null; };
  window.addEventListener("wheel", () => { [calm, isWheel] = [performance.now(), true]; }, {capture: true, passive: true});
  frame();
}

/** A press on Accept, when the strip takes one: the take is decided, the page goes on and reads again, as `StripSession.recorded` does. */
async function decide(round) {
  const {decides} = await look(tab), at = round.items.findIndex(({id}) => id === decides);
  if (at < 0) return "nothing to decide";
  Object.assign(round.items[at], {disposition: "accepted", advice: [], decision: {disposition: "accepted", candidate: 1, note: "", decided_at: R.time(), current: true}, revision: 2});
  await tab.run(() => window.__checklistPage.move(1));
  page.change();
  return `decided ${decides}`;
}

const hasDetails = () => tab.run(() => document.getElementById("shell").dataset.view === "detail");
/** Steps of the wheel over the pictures, beside Quick details, which stand at the left, or beside Details at the right. */
const scroll = async (distance, rest) => wheel(tab, distance, {rest, x: await hasDetails() ? 400 : 1_000});

/** A press on a part that the owner can reach, also of a card that is only partly in view. A real one closes the small window that is open. */
const press = (selector, choice) => tab.run((wanted, at) => {
  for (const open of document.querySelectorAll(":popover-open")) open.hidePopover();
  const nodes = [...document.querySelectorAll(wanted)].filter(one => { const {top, bottom} = one.getBoundingClientRect(); return Math.min(bottom, innerHeight) - Math.max(top, 160) > 8; }), node = nodes[at % (nodes.length || 1)];
  node?.click();
  return `${wanted} of ${node?.closest(".card").dataset.item}`;
}, selector, choice);

const steps = (round, roll) => ({
  scroll: () => { const way = (roll(2) ? 1 : -1) * (60 + roll(1_400)); return scroll(way, roll(3) * 120).then(() => `scrolled ${way}`); },
  press: () => press([".card .take-toggle", ".card header", ".card .take-screen", ".card [data-key^='examples:']"][roll(4)], roll(4)),
  // What an owner does: a press on something of a take that comes into view, and then on to the next one.
  pass: async () => {
    const what = await press([".card header", ".card .quick-title"][roll(2)], roll(4)), way = 250 + roll(900);
    await tab.run(() => window.step(true));
    await scroll(way, 600);
    return `${what}, then on by ${way}`;
  },
  key: () => { const key = ["ArrowDown", "ArrowUp", "PageDown"][roll(3)]; return page.key(key).then(() => key); },
  decide: () => decide(round),
  change: () => { round.items[roll(round.items.length)].hint = `Look at it ${roll(99)} ${"again ".repeat(roll(40))}`; page.change(); return "a live change"; },
  insert: () => { round.items.unshift(players(clip, 1).items.map(item => ({...item, id: `n${round.items.length}`, title: `New ${round.items.length}`}))[0]); page.change(); return "a new take at the top"; },
  refresh: () => tab.run(() => { window.__checklistPage.refresh(); return "a refresh"; }),
  strip: async () => { const height = 560 + roll(4) * 60; await tab.send("Emulation.setDeviceMetricsOverride", {width: 1100, height, deviceScaleFactor: 1, mobile: false}); return `a height of ${height}`; },
  show: () => ask(tab, "show").then(() => "Show"),
  details: async () => `Details, ${await press("[data-key^='item:']", roll(4))}`,
  back: () => tab.run(() => { if (document.getElementById("shell").dataset.view === "detail") document.getElementById("back").click(); return "Back"; }),
});

/** Delays Details item reads by `ms` milliseconds so the V1 new-version window is stressed during random runs. */
function delayDetails(ms) {
  const {state} = page;
  state.read = (_, response, url) => {
    if (!/\/items\/[^/]+$/.test(url.pathname)) return false;
    const timer = setTimeout(() => {
      pendingTimers.delete(timer);
      if (response.destroyed || response.writableEnded) return;
      const {status, body} = new RoundReads(state).answer(url);
      response.writeHead(status, {"content-type": "application/json", "cache-control": "no-store"}).end(JSON.stringify(body));
    }, ms);
    pendingTimers.add(timer);
    return true;
  };
}

function makeSupersede(round, roll) {
  let rev = 2;
  return async () => {
    const {selected} = await look(tab);
    const item = (selected && roll(2) ? round.items.find(({id}) => id === selected) : null) ?? round.items[roll(round.items.length)];
    if (!item) return "no take to version";
    rev += 1;
    Object.assign(item, {target: `target-${item.id}-v${rev}`, revision: rev, files: [R.file("take.mp4", clip, {id: `v${rev}-${item.id}`})]});
    page.change();
    return `new version ${item.target}`;
  };
}

async function checkRest(done, delay) {
  await wait(delay);
  const now = await look(tab), words = `${done.slice(-8).join(", ")}: ${JSON.stringify(now)}`;
  assert.deepEqual([now.ribbon, now.selected], [now.marked, now.marked], words);
  assert.deepEqual(await tab.run(() => window.wrong), [], words);
  const [shown, title] = await tab.run(id => [document.getElementById("detail-heading").textContent.trim(), document.querySelector(`.card[data-item="${id}"] .quick-title`)?.textContent.trim()], now.marked);
  if (await hasDetails()) assert.equal(shown, title, words);
}

async function runRandomOrder(seed, {withVersions = false} = {}) {
  const round = players(clip, 10), roll = dice(seed), done = [], all = steps(round, roll);
  const supersede = withVersions ? makeSupersede(round, roll) : null;
  const names = withVersions
    ? ["scroll", "scroll", "pass", "details", "details", "supersede", "supersede", "supersede", ...Object.keys(all)]
    : ["scroll", "scroll", "scroll", "pass", "pass", "details", ...Object.keys(all)];
  await openBesideStrip(page, round, {width: 1100, height: 700});
  if (withVersions) delayDetails(350);
  await tab.run(witness);
  const turns = Number(process.env.SIGHT_TURNS ?? (withVersions ? 25 : 30));
  for (let turn = 0; turn < turns; turn += 1) {
    const name = names[roll(names.length)];
    await tab.run(isScroll => window.step(isScroll), name === "scroll");
    done.push(name === "supersede" ? await supersede() : await all[name]());
    if (!roll(2)) await checkRest(done, withVersions ? 700 : 650);
  }
  page.state.read = null;
  await all.back();
  // Whatever came before, the next scroll of the owner puts all three together.
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 1100, height: 700, deviceScaleFactor: 1, mobile: false});
  await tab.run(() => window.step(true));
  await scroll(500, 700);
  await scroll(-200, 700);
  await agrees(tab, done.slice(-8).join(", "));
  assert.deepEqual(await tab.run(() => window.wrong), []);
}

for (const seed of process.env.SIGHT_SEED ? [Number(process.env.SIGHT_SEED)] : [1, 3]) {
  test(`in a random order the strip never decides a take that is somewhere else (order ${seed})`, {skip}, () => runRandomOrder(seed));
}

for (const seed of process.env.SIGHT_SEED ? [Number(process.env.SIGHT_SEED)] : [2, 5]) {
  test(`in a random order with new versions published mid-round, the strip never decides an old version (order ${seed})`, {skip}, () => runRandomOrder(seed, {withVersions: true}));
}
