import assert from "node:assert/strict";
import {test} from "node:test";
import {R, skip, useRounds, wait} from "./testing/round-page.js";

/* CL-860: takes on the sharp canvas of the shared player. A white bar in one of eight columns names each frame of a clip. */
let page, tab, bytes;
useRounds(made => { ({page, tab, bytes} = made); });

const file = (name, id, more) => R.clipOf(bytes, name, id, more), take = R.takeOf, pair = (at, rate) => R.pairOf(bytes, at, rate);

for (const rate of [8, 12, 24]) {
  test(`two takes draw every frame in order at ${rate} frames a second, from one clock`, {skip}, async t => {
    await page.openRounds([R.round("r", {items: [pair(1, rate)]})]);
    await page.drawing(2);
    await page.judged(t, async () => {
      const seen = await page.watchClips(Math.max(1_600, 3 * 8_000 / rate), [0, 1]);
      const steps = seen.slice(1).map(([, [frame]], at) => (frame - seen[at][1][0] + 8) % 8);
      assert.ok(seen.every(([, [a, b]]) => a === b), `the takes run apart: ${JSON.stringify(seen)}`);
      assert.ok(steps.every(step => step === 1), `a frame is missing or comes twice: ${JSON.stringify(seen)}`);
      const measured = (seen.length - 2) * 1_000 / (seen.at(-1)[0] - seen[1][0]);
      assert.ok(Math.abs(measured / rate - 1) < 0.05, `${measured} frames a second`);
    });
    assert.deepEqual(await page.texts(".rate"), [`${rate} fps`]);
    assert.deepEqual([tab.problems, await tab.run(() => document.querySelectorAll(".card video").length)], [[], 0]);
  });
}

test("the pixels of a take stay sharp at any size of the window", {skip}, async () => {
  await page.openRounds([R.round("r", {items: [pair(1, 8)]})], {reducedMotion: true});
  await page.drawing(2);
  const edges = () => tab.run(() => globalThis.clips().map(canvas => {
    const row = canvas.getContext("2d").getImageData(0, Math.floor(canvas.height / 2), canvas.width, 1).data, shades = Array.from({length: canvas.width}, (_, at) => row[at * 4]);
    const between = shades.filter(shade => shade > 125 && shade < 220).length, box = canvas.getBoundingClientRect(), place = canvas.parentNode.getBoundingClientRect();
    return {between, fits: Math.abs(canvas.width - place.width * devicePixelRatio) <= 1 && Math.abs(box.width - place.width) <= 1, width: canvas.width};
  }));
  const first = await edges();
  assert.ok(first.every(one => one.between <= 1 && one.fits), `${JSON.stringify(first)}: a soft edge has shades between the bar and its ground`);
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 900, height: 650, deviceScaleFactor: 2, mobile: false});
  await tab.until("another size", before => { const [canvas] = globalThis.clips(); return canvas.width !== before && globalThis.frameOf(canvas).isBar; }, first[0].width);
  const second = await edges();
  assert.ok(second.every(one => one.between <= 1 && one.fits), JSON.stringify(second));
});

test("a refresh keeps the takes running, and Pause and Play count for one card, for all, and with reduced motion", {skip}, async () => {
  const round = R.round("r", {items: [pair(1, 8), pair(2, 8)]});
  await page.openRounds([round], {height: 1700});
  await page.drawing(4);
  await tab.run(() => { globalThis.kept = globalThis.clips(); });
  round.items[0].title = "Changed";
  round.items[0].advice = [];
  page.change();
  await wait(500);
  assert.ok(await tab.run(() => globalThis.clips().every((canvas, at) => canvas === globalThis.kept[at] && globalThis.frameOf(canvas).isBar)), "the same pictures go on");
  const moves = async place => new Set((await page.watchClips(500, [place])).map(([, [frame]]) => frame)).size > 1;
  await page.press(".card .take-toggle", "Pause");
  assert.deepEqual([await moves(0), await moves(2)], [false, true]);
  await page.tap("[data-key='takes:pause']");
  assert.deepEqual([await moves(0), await moves(2), (await page.texts("[data-key='takes:pause']"))[0]], [false, false, "Play all takes"]);
  await page.tap("[data-key='takes:pause']");
  assert.deepEqual([await moves(0), await moves(2)], [true, true]);
  await page.openRounds([round], {height: 1700, reducedMotion: true});
  await page.drawing(4);
  assert.deepEqual([await moves(0), (await page.texts("[data-key='takes:pause']"))[0]], [false, "Play all takes"], "they wait on their first frame");
  await page.key(" ");
  assert.deepEqual([await moves(0), await moves(2)], [true, false], "Space plays the current take");
});

test("all directions of a group start together and stop together", {skip}, async t => {
  const dirs = ["N", "NE", "E", "SE", "S", "SW", "W"], items = dirs.map((direction, at) => ({...take(at, [file("take.mp4", `d${at}`)]), facts: {character: "Bram", animation_label: "Walk", direction, take: 1, frame_rate: 8}}));
  await page.openRounds([R.round("r", {items})], {hash: "&view=directions"});
  await page.drawing(7, ".cell canvas");
  await wait(300);
  await page.judged(t, async () => {
    const seen = await page.watchClips(1_500, dirs.map((_, at) => at), ".cell canvas"), apart = seen.filter(([, frames]) => new Set(frames).size > 1);
    // A look can fall between two canvases of one step, but never for longer than one picture of the screen.
    assert.ok(seen.length > 8 && apart.every(([time], at) => (seen[seen.indexOf(apart[at]) + 1]?.[0] ?? time) - time < 34), JSON.stringify(seen));
  });
  await page.press(".hub button", "Pause together");
  await wait(100);
  assert.equal((await page.watchClips(500, dirs.map((_, at) => at), ".cell canvas")).length, 1);
  await page.press(".hub button", "Play together");
  assert.ok((await page.watchClips(600, [0, 6], ".cell canvas")).length > 3);
});
