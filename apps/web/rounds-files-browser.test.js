import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {createHash} from "node:crypto";
import {mkdtempSync, readFileSync, rmSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {test} from "node:test";
import {R, skip, useRounds, wait} from "./testing/round-page.js";
import {clip} from "./testing/take-server.js";

/* CL-860: which files a round loads, decodes and refuses. rounds-playback-browser.test.js looks at their speed. A white bar in one of eight columns names each frame of a clip. */
const numbers = Array.from({length: 14}, (_, at) => at);

/** Fourteen different takes as CL-824 had them: 512 x 512, eight frames, no sound, each with its own shade. One call of ffmpeg makes them all. */
function fourteen() {
  const folder = mkdtempSync(join(tmpdir(), "checklist-fourteen-"));
  execFileSync("ffmpeg", ["-v", "error", ...numbers.flatMap(at => ["-f", "lavfi", "-i", `color=black:s=512x512:r=8:d=1,format=yuv420p,geq=lum='if(gte(X,N*64)*lt(X,N*64+64)*gte(Y,128)*lt(Y,384),235,${30 + at * 8})':cb=128:cr=128`]),
    ...numbers.flatMap(at => ["-map", `${at}:v`, "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "8", "-movflags", "+faststart", join(folder, `${at}.mp4`)])]);
  const files = numbers.map(at => [`real-${at}.mp4`, readFileSync(join(folder, `${at}.mp4`))]);
  rmSync(folder, {recursive: true});
  return Object.fromEntries(files);
}

/** A clip like the others, but 256 pixels wide and high and with a shade of its own. */
function small() {
  const folder = mkdtempSync(join(tmpdir(), "checklist-small-")), path = join(folder, "small.mp4");
  execFileSync("ffmpeg", ["-v", "error", "-f", "lavfi", "-i", "color=black:s=256x256:r=8:d=1", "-vf", "format=yuv420p,geq=lum='if(gte(X,N*32)*lt(X,N*32+32)*gte(Y,64)*lt(Y,192),235,150)':cb=128:cr=128",
    "-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "8", "-movflags", "+faststart", path]);
  const data = readFileSync(path);
  rmSync(folder, {recursive: true});
  return data;
}

/** A GIF of two pictures, red and blue, that changes every tenth of a second. */
function flame() {
  const folder = mkdtempSync(join(tmpdir(), "checklist-gif-")), path = join(folder, "flame.gif");
  execFileSync("ffmpeg", ["-v", "error", "-f", "lavfi", "-i", "color=red:s=16x16:r=10:d=0.1", "-f", "lavfi", "-i", "color=blue:s=16x16:r=10:d=0.1", "-filter_complex", "[0][1]concat=n=2", "-loop", "0", path]);
  const data = readFileSync(path);
  rmSync(folder, {recursive: true});
  return data;
}

/** A clip whose list of pictures is whole while the pictures themselves are none. */
function broken() {
  const data = clip({rate: 8, seconds: 1}), at = data.indexOf("mdat");
  return data.fill(0, at + 4, at + 4 + data.readUInt32BE(at - 4) - 8);
}

let page, tab, state, bytes;
useRounds(made => { ({page, tab, state, bytes} = made); }, () => ({...fourteen(), "small.mp4": small(), "long.mp4": clip({rate: 30, seconds: 12}), "flame.gif": flame(), "broken.mp4": broken()}));

const file = (name, id, more) => R.clipOf(bytes, name, id, more), take = R.takeOf, pair = (at, rate) => R.pairOf(bytes, at, rate);
const words = () => page.texts(".take-status:not([hidden]), .take-fault p");

test("fourteen different takes each draw their own eight frames while the owner scrolls", {skip}, async () => {
  await page.openRounds([R.round("r", {items: numbers.map(at => take(at, [file(`real-${at}.mp4`, `real${at}`), R.reference("sheet.png", bytes("sheet.png"), 1, "Model sheet", `sheet${at}`)]))})]);
  const shades = [];
  for (const at of numbers) {
    await tab.run(place => document.querySelectorAll(".card")[place].scrollIntoView({block: "center"}), at);
    const frames = await tab.until(`all frames of take ${at}`, async place => {
      const canvas = document.querySelectorAll(".card")[place].querySelector("canvas"), seen = new Set();
      let shade = 0;
      for (const start = performance.now(); performance.now() - start < 1_400 && seen.size < 8;) {
        const now = globalThis.frameOf(canvas);
        if (now.isBar) { seen.add(now.frame); shade = now.shade; }
        await new Promise(done => requestAnimationFrame(done));
      }
      return seen.size === 8 ? {shade} : null;
    }, at);
    shades.push(frames.shade);
  }
  assert.ok(shades.every((shade, at) => !at || shade > shades[at - 1]), `each card draws its own file: ${shades}`);
  assert.deepEqual(state.refused, []);
});

test("50 takes: only those in view are decoded, files load one at a time, and a return needs no second request", {skip}, async () => {
  await page.openRounds([R.round("r", {items: Array.from({length: 50}, (_, at) => pair(at + 1, 8))})]);
  await page.drawing(2);
  const decoded = () => tab.run(() => globalThis.drawn().length);
  for (let step = 1; step <= 10; step += 1) { await page.scroll(step / 10); await wait(60); }
  await tab.until("the last take", () => globalThis.frameOf(globalThis.clips().at(-1)).isBar);
  assert.ok(await decoded() <= 8, `${await decoded()} canvases hold pictures`);
  assert.ok(state.most <= 2 && state.full === 0, `${state.most} files at a time`); // One, and one whose card just left the view.
  await page.scroll(0);
  const asked = state.media.filter(id => id === "n1").length;
  await page.drawing(2);
  assert.deepEqual([asked, state.media.filter(id => id === "n1").length], [1, 1]);
});

test("a take that is far from the view, or gone, gives the pixels of its canvas back at once", {skip}, async () => {
  await page.openRounds([R.round("many", {items: Array.from({length: 30}, (_, at) => R.pairOf(bytes, at + 1, 24))})], {script: `
    window.made = []; window.surfaces = 0; const Real = OffscreenCanvas;
    window.OffscreenCanvas = class extends Real { constructor(...size) { super(...size); window.surfaces += 1; } };
    const make = document.createElement.bind(document); document.createElement = (name, ...more) => { const node = make(name, ...more); if (name === "canvas") window.made.push(node); return node; };`});
  await page.drawing(2);
  const held = () => tab.run(() => { const large = window.made.filter(node => node.width * node.height > 90_000); return {all: large.length, gone: large.filter(node => !node.isConnected).length}; });
  for (let at = 0; at < 30; at += 1) {
    await tab.run(place => document.querySelectorAll(".card")[place].scrollIntoView({block: "center"}), at);
    await tab.until(`take ${at + 1}`, place => [...document.querySelectorAll(".card")[place].querySelectorAll("canvas")].every(clip => clip.width > 1 && globalThis.frameOf(clip).isBar), at);
  }
  const {all, gone} = await held();
  assert.equal(gone, 0, "Canvases that left the page still hold their pixels");
  assert.ok(all <= 14, `${all} canvases hold pixels`); // Those in view and of three cards beside them.
  assert.equal(await tab.run(() => window.surfaces), 1, "Each picture was decoded through a surface of its own");
  await tab.run(() => [...document.querySelectorAll("#workspace-nav button")].find(node => node.textContent.includes("Needs You")).click());
  await tab.until("no card", () => !document.querySelector(".card"));
  assert.deepEqual(await held(), {all: 0, gone: 0});
});

test("two clips of different sizes that decode at the same time keep their own pictures", {skip}, async () => {
  await page.openRounds([R.round("sizes", {items: [R.takeOf(1, [file("take.mp4", "large"), R.reference("small.mp4", bytes("small.mp4"), 2, "Earlier take", "little")])]})]);
  await page.drawing(2);
  const seen = await tab.run(async () => {
    const all = [new Map(), new Map()], end = performance.now() + 2_300;
    while (performance.now() < end) {
      globalThis.clips().forEach((clip, at) => { const {frame, shade} = globalThis.frameOf(clip); all[at].set(frame, [...new Set([...(all[at].get(frame) ?? []), shade])]); });
      await new Promise(done => requestAnimationFrame(done));
    }
    return all.map(frames => ({frames: frames.size, shades: [...new Set([...frames.values()].flat())]}));
  });
  assert.deepEqual(seen.map(({frames}) => frames), [8, 8]);
  const spread = ({shades}) => Math.max(...shades) - Math.min(...shades);
  assert.ok(seen.every(one => spread(one) <= 3) && Math.min(...seen[1].shades) - Math.max(...seen[0].shades) > 60, JSON.stringify(seen));
});

test("a clip that is too long for the canvas plays as a video, and other formats say why and can be downloaded", {skip}, async () => {
  const other = "This browser does not show files of this format. Download it, or look at it in the Mac app.";
  await page.openRounds([R.round("r", {items: [take(1, [file("long.mp4", "long")]), take(2, [R.file("walk.mov", bytes("take.mp4"), {id: "mov"}), R.reference("earlier.mp4", bytes("earlier.mp4"), 2, "Earlier take", "o2")]), take(3, [R.reference("earlier.mp4", bytes("earlier.mp4"), 2, "Earlier take", "o3")]),
    take(4, [R.reference("earlier.mp4", bytes("earlier.mp4"), 2, "Earlier take", "o4")], {missing: [{candidate: null, label: "take.mp4", take: true, reason: "missing"}]})]})], {height: 3400});
  await tab.until("the long clip", () => document.querySelector(".card video")?.currentTime > 0);
  await page.drawing(3);
  assert.deepEqual(await page.texts(".take-fault p"), [other, "This item came without a separate file of the new take. An agent must add it.", "“take.mp4” is not here. An agent must add it."]);
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll(".card")].map(card => card.querySelector(".take-label").textContent)), ["Take", "New take", "New take", "take.mp4"]);
  assert.match(await tab.run(() => document.querySelector(".take-fault a").getAttribute("href")), /mov\?object_version=1&sha256=[0-9a-f]{64}&download=1$/);
});

test("an earlier take never stands alone, whatever other file is missing", {skip}, async () => {
  const gone = [{label: "Model sheet", take: false, reason: "unavailable"}, {label: "Original file", take: false, reason: "missing"}, {label: "Take", take: true, reason: "missing"}].map(one => ({candidate: null, ...one}));
  await page.openRounds([R.round("r", {items: gone.map((one, at) => take(at, [R.reference("earlier.mp4", bytes("earlier.mp4"), 2, "Earlier take", `o${at}`)], {missing: [one]}))})], {height: 2600});
  await page.drawing(3);
  const none = "This item came without a separate file of the new take. An agent must add it.";
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll(".card")].map(card => [...card.querySelectorAll("figure")].map(node => [node.querySelector(".take-label").textContent, node.querySelector(".take-fault p")?.textContent ?? null]))),
    [[["New take", none], ["Earlier take", null]], [["New take", none], ["Earlier take", null]], [["Take", "“Take” is not here. An agent must add it."], ["Earlier take", null]]]);
});

/** Counts every decoded picture that the page makes, and each one that it gives back. */
const countPictures = `const made = globalThis.made = {pictures: new Set(), closed: new Set(), frames: 0, closedFrames: 0};
  const take = OffscreenCanvas.prototype.transferToImageBitmap, close = ImageBitmap.prototype.close, closeFrame = VideoFrame.prototype.close;
  OffscreenCanvas.prototype.transferToImageBitmap = function () { const picture = take.call(this); made.pictures.add(picture); return picture; };
  ImageBitmap.prototype.close = function () { if (made.pictures.has(this)) made.closed.add(this); return close.call(this); };
  VideoFrame.prototype.close = function () { made.closedFrames += 1; return closeFrame.call(this); };`;

test("a card gives back every decoded picture, also when one of its takes is broken or the card leaves while it decodes", {skip}, async () => {
  const three = (id, bad) => R.item(id, {title: id, candidates: 3, facts: {frame_rate: 8}, files: [1, 2, 3].map(place => R.file(place === bad ? "broken.mp4" : "take.mp4", bytes(place === bad ? "broken.mp4" : "take.mp4"), {id: `${id}-${place}`, file: {candidate: place}}))});
  const count = () => tab.run(() => ({pictures: globalThis.made.pictures.size, closed: globalThis.made.closed.size, frames: globalThis.made.closedFrames}));
  const leave = async () => {
    await tab.run(() => { location.hash = "#project=project-one&tab=tickets"; });
    await tab.until("no card", () => !document.querySelector(".card"));
    await wait(300);
    return count();
  };
  for (const [bad, pictures] of [[0, 24], [1, 16], [2, 16], [3, 16]]) {
    await page.openRounds([R.round("r", {items: [three("card", bad)]})], {script: countPictures, width: 1700});
    if (bad) await tab.until("the videos in place of the pictures", () => document.querySelectorAll(".card video").length === 2 && document.querySelectorAll(".take-fault").length === 1);
    else await page.drawing(3);
    const {closed} = await count(), after = await leave();
    assert.deepEqual([closed, after], [bad ? pictures : 0, {pictures, closed: pictures, frames: pictures}], `broken take: ${bad}`);
  }
  // The card goes while two players are still at work.
  await page.openRounds([R.round("r", {items: [three("card", 0)]})], {script: `${countPictures} const flush = VideoDecoder.prototype.flush; VideoDecoder.prototype.flush = async function () { await flush.call(this); await new Promise(done => setTimeout(done, 400)); };`, width: 1700});
  await tab.until("decoded pictures", () => globalThis.made.pictures.size === 24);
  assert.equal(await tab.run(() => globalThis.drawn().length), 0);
  const {closed, pictures} = await leave();
  await tab.until("all of them given back", () => globalThis.made.closed.size === 24);
  assert.ok(closed <= pictures && pictures === 24);
});

test("a moving GIF moves in the desktop app, and stays a download in a browser", {skip}, async () => {
  const gif = R.file("flame.gif", bytes("flame.gif"), {id: "gif"}), looks = [R.round("r", {type: R.stillType, items: [R.item("g", {title: "Flame", files: [gif]})]}), R.round("t", {items: [take(1, [gif])]})];
  /** What the screen shows. A canvas would always copy the first picture of a GIF. */
  const colors = async () => {
    const {left, top, width, height} = await tab.run(() => document.querySelector(".card .take-screen").getBoundingClientRect().toJSON()), seen = new Set();
    for (let look = 0; look < 40 && seen.size < 2; look += 1) {
      const shot = (await tab.picture({x: left + width / 2, y: top + height / 2, width: 4, height: 4})).toString("base64");
      seen.add(await tab.run(async data => {
        const pen = new OffscreenCanvas(1, 1).getContext("2d");
        pen.drawImage(await createImageBitmap(new Blob([Uint8Array.from(atob(data), one => one.charCodeAt(0))])), 0, 0);
        const [red, , blue] = pen.getImageData(0, 0, 1, 1).data;
        return red > 120 && blue < 60 ? "red" : blue > 120 && red < 60 ? "blue" : `${red} ${blue}`;
      }, shot));
    }
    return [...seen].sort();
  };
  for (const hash of ["&round=r", "&round=t"]) {
    await page.openRounds(looks, {hash});
    await tab.until("the refusal", () => document.querySelector(".take-fault p")?.textContent === "This browser does not show files of this format. Download it, or look at it in the Mac app.");
    assert.deepEqual([state.media, await tab.run(() => document.querySelectorAll(".card img").length)], [[], 0]);
    await page.openRounds(looks, {hash, host: {capabilities: ["frames"]}});
    await tab.until("the picture", () => document.querySelector(".card img")?.naturalWidth === 16);
    assert.deepEqual([await colors(), await page.texts(".take-fault"), await tab.run(() => window.asked)], [["blue", "red"], [], []]);
    assert.match(await tab.run(() => document.querySelector(".card img").getAttribute("src")), /\/media\/[^?]+\?object_version=1&sha256=[0-9a-f]{64}$/, "the address that the app opens has no download mark");
  }
});

test("a file with other bytes than the listed ones never reaches the canvas, and a busy server is asked again", {skip}, async () => {
  const wrong = {...file("take.mp4", "wrong"), sha256: createHash("sha256").update("other").digest("hex")};
  await page.openRounds([R.round("r", {items: [take(1, [wrong])]})]);
  await tab.until("the refusal", () => document.querySelector(".take-fault")?.textContent.startsWith("This file is not the one of this review, so it is not shown."));
  assert.equal(await tab.run(() => globalThis.drawn().length), 0);
  let refusals = 2;
  state.refuse = () => (refusals-- > 0 ? 429 : null);
  await page.openRounds([R.round("r", {items: [take(1, [file("take.mp4", "busy")])]})], {patience: {again: [30, 30, 30]}});
  await page.drawing(1);
  assert.deepEqual([state.media, await words()], [["busy", "busy", "busy"], []]);
});

test("the pictures that only the desktop app can decode run on the same canvas", {skip}, async () => {
  const answer = `if (kind !== "frames") return null; const paint = at => { const data = new Uint8ClampedArray(64 * 64 * 4).fill(20); for (let y = 0; y < 64; y += 1) for (let x = at * 8; x < at * 8 + 8; x += 1) data.fill(255, (y * 64 + x) * 4, (y * 64 + x) * 4 + 4);
    for (let at = 3; at < data.length; at += 4) data[at] = 255; return data.buffer; }; return {width: 64, height: 64, frames: Array.from({length: 8}, (_, at) => paint(at))};`;
  const mov = R.file("walk.mov", bytes("take.mp4"), {id: "mov"});
  await page.openRounds([R.round("r", {items: [take(1, [mov])]})], {host: {capabilities: ["frames"], answer}});
  await page.drawing(1);
  const seen = new Set((await page.watchClips(1_300, [0])).map(([, [frame]]) => frame));
  assert.equal(seen.size, 8);
  const [[kind, asked]] = await tab.run(() => window.asked);
  assert.deepEqual([kind, asked], ["frames", {project_id: R.project, round_id: "r", item_id: "t1", target_id: "target-t1", reference_id: "mov", version: "1", sha256: mov.sha256}]);
  assert.deepEqual(state.media, [], "the browser does not ask for a file that it cannot read");
  await page.openRounds([R.round("r", {items: [take(1, [mov])]})], {host: {capabilities: ["frames"], answer: 'throw new Error("no decoder");'}});
  await tab.until("the reason", () => document.querySelector(".take-fault")?.textContent.startsWith("This page cannot draw “walk.mov”."));
});

test("videos that do not loop wait for a press, play together, and only one card has the sound", {skip}, async () => {
  const kind = R.typeOf("video_compare", {primary_slot_id: "clip"}, {slots: [{id: "clip", label: "Clip", kind: "video"}]}), two = at => R.item(`v${at}`, {title: `Scene ${at}`, candidates: 2, files: [1, 2].map(place => file("long.mp4", `v${at}-${place}`, {file: {candidate: place}}))});
  await page.openRounds([R.round("r", {type: kind, items: [two(1), two(2)]})], {height: 1700});
  await tab.until("four videos", () => [...document.querySelectorAll(".card video")].filter(video => video.readyState > 0).length === 4);
  const states = () => tab.run(() => [...document.querySelectorAll(".card video")].map(video => [!video.paused, video.muted, video.loop]));
  assert.deepEqual(await states(), [[false, false, false], [false, true, false], [false, false, false], [false, true, false]]);
  await page.hit(".card:nth-child(1) .take-toggle");
  await tab.until("the first card", () => [...document.querySelectorAll(".card video")].map(video => !video.paused).join() === "true,true,false,false");
  await page.hit(".card:nth-child(2) .take-toggle");
  await tab.until("the second card alone", () => [...document.querySelectorAll(".card video")].map(video => !video.paused).join() === "false,false,true,true");
});

test("when the session ends, no picture of a take stays in memory of the page", {skip}, async () => {
  await page.openRounds([R.round("r", {items: [pair(1, 8)]})]);
  await page.drawing(2);
  await tab.run(() => { globalThis.kept = globalThis.clips(); });
  state.isSignedOut = true;
  await page.press("#refresh", "Refresh");
  await tab.until("empty canvases", () => globalThis.kept.every(canvas => !canvas.isConnected && canvas.width * canvas.height === 0));
});
