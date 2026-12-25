import assert from "node:assert/strict";
import {after, before, beforeEach, test} from "node:test";
import {wait} from "./testing/browser.js";
import {TakePage, earlier, review, skip} from "./testing/take-page.js";
import {clip, row} from "./testing/take-server.js";

/* CL-825: how the files of the Media review page load. The server refuses a third answer at a time, as the gateway does. */
const long = {name: "long.mp4"}, longEarlier = {name: "long.mp4", reference: earlier.reference};
let page, tab, state, clips;

before(async () => {
  if (skip) return;
  // About 10 MB, so two answers.
  page = await TakePage.start({"long.mp4": clip({seconds: 5, megabits: 16}), "slow.mp4": clip({rate: 12, seconds: 5, megabits: 16}),
    "huge.mp4": clip({seconds: 20, megabits: 16})}); // About 40 MB, more than the browser keeps ahead.
  ({tab, state, clips} = page);
});
after(() => page?.stop());
beforeEach(() => page?.calm());

const faults = () => page.texts(".take-fault");
const many = (count, files = [{name: "take.mp4"}]) => Array.from({length: count}, (_, place) => row(String(place + 1), files, clips, {review}));

test("long clips load one after the other and are never refused", {skip}, async () => {
  Object.assign(state, {limit: 2, speed: 8_000});
  await page.open(many(3, [long, longEarlier]), {width: 1900, height: 2600});
  await tab.until("the first clip", () => globalThis.videos()[0].currentTime > 0);
  await tab.until("six whole clips", () => globalThis.videos().every(({buffered, duration}) => buffered.length && buffered.end(0) > duration - 0.2));
  await page.playing(6);
  assert.equal(state.full, 0);
  assert.deepEqual(await faults(), []);
  assert.deepEqual([...new Set(state.media)], ["1-0", "1-1", "2-0", "2-1", "3-0", "3-1"]);
});

test("a take that a busy server refuses waits and plays by itself", {skip}, async () => {
  state.limit = 0;
  await page.open(many(1), {patience: {again: [100, 200, 400, 800]}});
  await tab.until("the words", () => document.querySelector(".take-status")?.textContent === "Waiting for the server…");
  await wait(400);
  assert.ok(state.full >= 2 && state.full <= 4, `${state.full} tries`);
  assert.deepEqual(await faults(), []);
  state.limit = 2;
  await page.playing(1);
  // The second answer of a long clip is refused while the first part plays.
  page.calm();
  state.speed = 12_000;
  await page.open(many(1, [long]), {patience: {again: [100, 200, 400, 800]}});
  await page.playing(1);
  state.limit = 0;
  await tab.until("the words", () => document.querySelector(".take-status").textContent === "Waiting for the server…");
  state.limit = 2;
  await tab.until("the whole clip", () => { const [{buffered, duration}] = globalThis.videos(); return buffered.length && buffered.end(0) > duration - 0.2; });
  await page.playing(1);
  assert.ok(state.full > 0);
  assert.deepEqual(await faults(), []);
});

test("a slow take is left alone while data comes or while it can play on, and one that stands still says so", {skip}, async () => {
  Object.assign(state, {speed: 3_000}); // More than three seconds for the clip.
  await page.open(many(1, [long]), {patience: {video: 900}});
  await tab.until("the whole clip", () => { const [{buffered, duration}] = globalThis.videos(); return buffered.length && buffered.end(0) > duration - 0.2; });
  assert.deepEqual(await faults(), []);
  page.calm();
  Object.assign(state, {speed: 12_000, stall: 8_000_000}); // Four of five seconds, and then nothing more.
  await page.open([row("1", [long], clips, {review: {frame_rate: 12, suggestion: null}})], {patience: {video: 900}}); // At half its speed.
  await tab.until("the clip that plays on", () => document.querySelector(".take-fault") || globalThis.videos()[0].currentTime > 3);
  assert.deepEqual(await faults(), [], "it can still play what it has");
  await tab.until("the reason", () => document.querySelector(".take-fault"));
  assert.match((await faults())[0], /^No data of this file came for 1 seconds\.Retry/);
});

test("a file whose card left the view gives its turn to one in view", {skip}, async () => {
  Object.assign(state, {speed: 500}); // Twenty seconds for the long clip.
  const rows = many(9);
  rows[0] = row("1", [long], clips, {review});
  await page.open(rows);
  await tab.until("the slow clip", () => globalThis.videos()[0].getAttribute("src"));
  await page.scroll(1);
  await tab.until("the last take", () => globalThis.videos().at(-1).currentTime > 0);
  assert.equal(await tab.run(() => globalThis.videos()[0].getAttribute("src")), null);
  await page.scroll(0);
  await tab.until("the slow clip again", () => globalThis.videos()[0].getAttribute("src"));
});

test("a clip that plays already stops loading when its card leaves the view, and the takes in view need not wait", {skip}, async () => {
  state.speed = 2_500; // Four seconds for the long clip.
  const rows = many(9);
  rows[0] = row("1", [long], clips, {review: {frame_rate: null, suggestion: null}});
  await page.open(rows);
  await tab.until("a clip that plays and still loads", () => { const [video] = globalThis.videos(); return video.readyState === 4 && video.currentTime > 0 && video.buffered.end(0) < 4; });
  await page.scroll(1);
  await tab.until("the last take", () => globalThis.videos().at(-1).currentTime > 0);
  assert.equal(await tab.run(() => globalThis.videos()[0].getAttribute("src")), null, "the takes in view waited for a clip that nobody sees");
});

test("a slow clip has the stated speed while it still loads", {skip}, async () => {
  state.speed = 1_500; // Not fast enough to play it through at its own rate.
  await page.open([row("1", [{name: "slow.mp4"}], clips, {review: {frame_rate: 6, suggestion: null}})]);
  await tab.until("half the speed", () => Math.abs(globalThis.videos()[0].playbackRate - 0.5) < 0.01);
  assert.ok(await tab.run(() => { const [{buffered, duration}] = globalThis.videos(); return buffered.end(buffered.length - 1) < duration - 0.5; }), "the speed came only with the whole clip");
});

test("a pause before the next try stays when the card leaves the view, and a success gives all tries back", {skip}, async () => {
  state.limit = 0;
  await page.open(many(1), {patience: {again: [60_000]}});
  await tab.until("the words", () => document.querySelector(".take-status")?.textContent === "Waiting for the server…");
  for (const display of ["none", "", "none", "", "none", ""]) {
    await tab.run(value => { document.querySelector(".take-stage").style.display = value; }, display);
    await wait(80);
  }
  assert.deepEqual([state.full, (await faults()).length], [1, 0]);
  page.calm();
  state.limit = 0;
  await page.open(many(1), {patience: {again: [1_500, 1_500]}});
  for (let count = 0; count < 3; count += 1) {
    const before = state.full;
    await tab.until("a refusal", () => document.querySelector(".take-status")?.textContent === "Waiting for the server…");
    state.limit = 2;
    await page.playing(1);
    assert.ok(state.full >= before && !(await faults()).length);
    // The connection breaks off once more: the page treats it like a network error of the clip.
    state.limit = 0;
    await tab.run(() => {
      const [video] = globalThis.videos();
      Object.defineProperty(video, "error", {value: {code: 2}});
      video.dispatchEvent(new Event("error"));
    });
  }
});

test("a long clip whose later part always fails is not asked for again without end, and says why it stopped", {skip}, async () => {
  state.broken = 24 * 1024 * 1024;
  await page.open([row("1", [{name: "huge.mp4"}], clips, {review: {frame_rate: 96, suggestion: null}})], {patience: {again: [30, 30]}});
  const until = async (what, done) => {
    for (const start = Date.now(); !await done(); await wait(50)) assert.ok(Date.now() - start < 60_000, `${what}: asked ${state.late} times, ${await faults()}`);
  };
  // The browser has the first part, asks for nothing more, and the clip plays. So each try looks like a success for a moment.
  await until("the reason", async () => (await faults()).length || state.late > 8);
  assert.deepEqual(await faults(), ["The connection broke off while this take loaded.RetryDownload"], `asked ${state.late} times for the part that fails`);
  assert.equal(state.late, 3);
});

test("two long clips that still load keep a third one waiting until one is paused", {skip}, async () => {
  const script = `const {get} = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, "buffered");
    Object.defineProperty(HTMLMediaElement.prototype, "buffered", {get() { return this.closest(".take-card:first-child") ? {length: 1, start: () => 0, end: () => 0.5} : get.call(this); }})`;
  await page.open([row("1", [{name: "take.mp4"}, earlier], clips, {review}), row("2", [{name: "take.mp4"}], clips, {review})], {height: 1500, script});
  await page.playing(2);
  await tab.until("the words", () => document.querySelector(".take-card:last-child .take-status").textContent === "Waits for longer takes that still load. Pause one to go on.");
  assert.equal(state.media.length, 2);
  await page.press(".take-card button", "Pause");
  await page.playing(1);
  assert.equal(state.media.length, 3);
});

test("nothing loads beside an open inspector", {skip}, async () => {
  state.delay = 100;
  await page.open(many(9));
  await tab.until("the takes in view", () => globalThis.videos()[0].currentTime > 0);
  await wait(500);
  await tab.run(() => { document.body.append(document.createElement("dialog")); document.querySelector("dialog").showModal(); });
  const asked = state.media.length;
  await page.scroll(1);
  await wait(900);
  assert.equal(state.media.length, asked);
  await tab.run(() => { document.querySelector("dialog").close(); });
  await tab.until("the last take", () => globalThis.videos().at(-1).currentTime > 0);
});

test("the page keeps the files of twelve cards out of view, and an older one loads again", {skip}, async () => {
  await page.open(many(24));
  await tab.until("the first take", () => globalThis.videos()[0].currentTime > 0);
  for (let step = 0; step <= 24; step += 1) {
    await page.scroll(step / 24);
    await wait(60); // The page hears of the new place first. Then the takes in view load, one after another.
    await tab.until("the takes in view", () => globalThis.videos().every(video => {
      const {top, bottom} = video.closest(".take-stage").getBoundingClientRect(), pane = document.getElementById("main").getBoundingClientRect();
      return (Math.min(bottom, pane.bottom) - Math.max(top, pane.top)) / (bottom - top) < 0.3 || video.currentTime > 0;
    }));
  }
  await tab.until("the last take", () => globalThis.videos().at(-1).currentTime > 0);
  const kept = await tab.run(() => globalThis.videos().map(video => Boolean(video.getAttribute("src"))));
  const seen = await tab.run(() => globalThis.videos().filter(video => !video.paused).length);
  assert.ok(kept.filter(Boolean).length <= 12 + seen && kept.filter(Boolean).length >= 12, `${kept}`);
  assert.equal(kept[0], false);
  await page.scroll(0);
  await tab.until("the first take again", () => globalThis.videos()[0].getAttribute("src") && globalThis.videos()[0].currentTime > 0);
});

test("visits and refreshes leave nothing behind", {skip}, async () => {
  await page.open(many(3, [{name: "take.mp4"}, earlier]), {height: 2200});
  const listeners = async () => {
    await wait(900); // Short timers of the last visit end first.
    await tab.send("HeapProfiler.collectGarbage");
    await tab.send("HeapProfiler.collectGarbage");
    return (await tab.send("Performance.getMetrics")).metrics.find(one => one.name === "JSEventListeners").value;
  };
  const visit = async times => {
    for (let count = 0; count < times; count += 1) {
      await page.press("#workspace-nav button", "Needs You");
      await tab.until("no card", () => !document.querySelector(".take-card"));
      await page.press("#projects button", "Project one");
      await page.press("#tabs button", "Media review (1)");
      await tab.until("a take", () => globalThis.videos()[0]?.currentTime > 0);
    }
  };
  await tab.send("Performance.enable");
  await visit(3);
  const before = await listeners();
  await visit(12);
  const now = await listeners();
  assert.ok(now < before * 1.5, `${before} listeners after 3 visits, ${now} after 15`);
});
