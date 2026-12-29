// Run with Playwright, ffmpeg, ffprobe, the pinned --target web bindings
// (WASM_DIR) and CHECKLIST_BROWSER. Optional CHECKLIST_TAKE_FIXTURES points
// to the original CL-857 probes. Otherwise create equivalent marked clips.
import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {mkdtempSync, readFileSync} from "node:fs";
import {createRequire} from "node:module";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {test} from "node:test";

const {chromium} = createRequire(import.meta.url)("playwright");
const {CHECKLIST_TAKE_FIXTURES, CHECKLIST_REVIEW_CLIPS, CHECKLIST_BROWSER, WASM_DIR} = process.env;
const scratch = mkdtempSync(join(tmpdir(), "take-probes-"));

function fixture(name, side) {
  const path = join(CHECKLIST_TAKE_FIXTURES || scratch, name);
  if (!CHECKLIST_TAKE_FIXTURES) {
    const pixels = Buffer.alloc(8 * 512 * 512);
    for (let i = 0; i < pixels.length; i++) {
      const x = i % 512, y = (i >> 9) % 512, frame = i >> 18;
      const light = y < 88 ? (x >> 6) === frame : y < 176 ? (x >> 7) === side
        : (Math.floor(x / (y < 340 ? 1 : 2)) + side) % 2;
      pixels[i] = light ? 240 : 12;
    }
    execFileSync("ffmpeg", ["-v", "error", "-f", "rawvideo", "-s", "512x512", "-pix_fmt", "gray",
      "-r", "8", "-i", "pipe:0", "-vcodec", "libx264", "-pix_fmt", "yuv420p", "-bf", "2",
      "-x264-params", "b-adapt=0", "-movflags", "+faststart", path], {input: pixels});
  }
  const packets = JSON.parse(execFileSync("ffprobe", ["-v", "error", "-show_packets", "-of", "json", path])).packets;
  assert.equal(packets.length, 8);
  return {bytes: readFileSync(path), packets: packets.map(p => ({
    offset: +p.pos, size: +p.size, pts_us: +p.pts_time * 1e6, dts_us: +p.dts_time * 1e6,
    duration_us: +p.duration_time * 1e6, is_keyframe: p.flags.includes("K"),
  }))};
}

function prores() {
  const path = join(scratch, "fallback.mov");
  execFileSync("ffmpeg", ["-v", "error", "-f", "lavfi", "-i", "color=c=blue:s=64x64:r=8",
    "-frames:v", "1", "-vcodec", "prores_ks", "-threads", "1", "-pix_fmt", "yuv422p10le", path]);
  return readFileSync(path);
}

const reviewClips = ["rot90", "trimstart", "trimend", "trimboth", "plain24", "vfr"];

function addRegressionClips(routes) {
  const path = join(scratch, "long.mp4");
  execFileSync("ffmpeg", ["-v", "error", "-f", "lavfi", "-i", "color=c=green:s=512x512:r=24",
    "-frames:v", "128", "-vcodec", "libx264", "-threads", "2", "-pix_fmt", "yuv420p", path]);
  routes.set("/long.mp4", ["video/mp4", readFileSync(path)]);
  if (!CHECKLIST_REVIEW_CLIPS) return;
  for (const name of reviewClips) {
    const filename = name + ".mp4";
    routes.set("/" + filename, ["video/mp4", readFileSync(join(CHECKLIST_REVIEW_CLIPS, filename))]);
  }
}

async function mount(page, clips) {
  const routes = new Map([
    ["/", ["text/html", "<!doctype html><title>Take test</title><canvas></canvas><canvas></canvas>"]],
    ["/webcodecs-player.js", ["text/javascript", readFileSync(new URL("webcodecs-player.js", import.meta.url))]],
    ["/checklist_web_core.js", ["text/javascript", readFileSync(join(WASM_DIR, "checklist_web_core.js"))]],
    ["/checklist_web_core_bg.wasm", ["application/wasm", readFileSync(join(WASM_DIR, "checklist_web_core_bg.wasm"))]],
    ["/fallback.mov", ["video/quicktime", prores()]],
    ["/new.mp4", ["video/mp4", clips[0].bytes]], ["/old.mp4", ["video/mp4", clips[1].bytes]],
  ]);
  addRegressionClips(routes);
  await page.route("**/*", route => {
    const file = routes.get(new URL(route.request().url()).pathname);
    return file ? route.fulfill({contentType: file[0], body: file[1]}) : route.abort();
  });
  await page.goto("https://take.test/");
  return page.evaluate(async () => {
    const api = await import("./checklist_web_core.js");
    await api.default();
    const {createTakePlayer, parseMp4Meta} = await import("./webcodecs-player.js");
    window.player = createTakePlayer;
    window.closedFrames = 0;
    window.closedBitmaps = 0;
    for (const [type, counter] of [[VideoFrame, "closedFrames"], [ImageBitmap, "closedBitmaps"]]) {
      const close = type.prototype.close;
      type.prototype.close = function () { window[counter]++; close.call(this); };
    }
    window.clips = await Promise.all(["new.mp4", "old.mp4"].map(async (filename, side) => {
      const canvas = document.querySelectorAll("canvas")[side];
      canvas.width = canvas.height = 746;
      canvas.getContext("2d", {willReadFrequently: true});
      const bytes = new Uint8Array(await (await fetch(filename)).arrayBuffer());
      return {filename, canvas, bytes};
    }));
    const pieces = JSON.parse(api.mediaDisplay(JSON.stringify({review: {}, metadata: {frame_rate: 12}, originals: [
      {filename: "new.mp4", take: true}, {filename: "old.mp4", reference: {label: "Earlier take", place: 1}},
    ]})));
    return {rate: pieces.frame_rate, labels: pieces.main.map(p => p.label),
      samples: window.clips.map(c => parseMp4Meta(c.bytes).samples)};
  });
}

// Observe actual backing pixels from a separate animation-frame callback.
// Each strip carries either one of four file markers or one of eight frame markers.
function observer() {
  const canvases = window.clips.map(clip => clip.canvas.getContext("2d"));
  function marker(ctx, y, count) {
    const {data} = ctx.getImageData(0, y, 746, 1);
    const bits = Array.from({length: count}, (_, i) => data[4 * Math.floor((i + 0.5) * 746 / count) + 1]);
    if (bits.some(v => v > 46 && v < 205) || bits.filter(v => v >= 205).length !== 1) return -1;
    return bits.findIndex(v => v >= 205);
  }
  window.readPair = () => canvases.map((ctx, side) => marker(ctx, 192, 4) === side ? marker(ctx, 64, 8) : -1);
  window.sharpness = () => canvases.map((ctx, side) => [1, 2].map(step => {
    const {data} = ctx.getImageData(24, step === 1 ? 292 : 516, 698, 176);
    let midtones = 0, error = 0;
    for (let i = 0; i < data.length; i += 4) {
      const green = data[i + 1], x = 24 + (i / 4) % 698;
      const expected = (Math.floor((x + 0.5) * 512 / 746 / step) + side) % 2 ? 240 : 12;
      if (green >= 40 && green <= 215) midtones++;
      error += Math.abs(green - expected);
    }
    return {midtones, meanError: error / (data.length / 4)};
  }));
}

async function measure(rate) {
  const player = await window.player(window.clips, {rate});
  try {
    const sharpness = window.sharpness();
    const trace = [], start = performance.now();
    player.play();
    while (trace.length < 25 && performance.now() - start < 5000) {
      const pair = window.readPair();
      if (!trace.length || pair.some((value, i) => trace.at(-1).pair[i] !== value)) {
        trace.push({time: performance.now() - start, pair});
      }
      await new Promise(resolve => requestAnimationFrame(resolve));
    }
    player.pause();
    player.seek(5);
    await new Promise(resolve => setTimeout(resolve, 160));
    const paused = window.readPair();
    player.reset();
    return {sharpness, trace, paused, reset: window.readPair()};
  } finally {
    player.dispose();
  }
}

function score(rate, {trace, sharpness, paused, reset}) {
  assert.deepEqual(paused, [5, 5]);
  assert.deepEqual(reset, [0, 0]);
  const expected = Array.from({length: 25}, (_, i) => i % 8);
  const transitions = [0, 1].map(side => trace.filter((p, i) => !i || trace[i - 1].pair[side] !== p.pair[side]));
  for (const [side, events] of transitions.entries()) {
    assert.deepEqual(events.map(p => p.pair[side]), expected, JSON.stringify(trace));
  }
  const observedSkewMs = Math.max(...transitions[0].map((p, i) => Math.abs(p.time - transitions[1][i].time)));
  assert.equal(observedSkewMs, 0);
  const fps = 24000 / (trace[24].time - trace[0].time);
  assert.ok(Math.abs(fps / rate - 1) <= 0.05, String(fps));
  for (const {midtones, meanError} of sharpness.flat()) {
    assert.equal(midtones, 0);
    assert.ok(meanError < 5, String(meanError));
  }
  console.log(JSON.stringify({rate, fps, pairedLoops: 3, framesPerLoop: 8, observedSkewMs, sharpness, trace}));
}

async function fallback() {
  const reasons = [];
  const hostFrameFallback = (clip, error) => {
    reasons.push([clip.filename, error.message]);
    return [new ImageData(Uint8ClampedArray.of(20, 40, 80, 255), 1, 1)];
  };
  const first = window.clips[0];
  const bytes = new Uint8Array(await (await fetch("fallback.mov")).arrayBuffer());
  const mov = {...first, filename: "fallback.mov", bytes};
  // Without a suffix the demuxer must identify the unsupported sample entry itself.
  const disguised = {...mov, filename: "prores.mp4"};
  const pixels = [];
  for (const clip of [mov, disguised, first]) {
    const original = window.VideoDecoder;
    if (clip === first) window.VideoDecoder = undefined;
    try {
      const player = await window.player([clip], {rate: 8, hostFrameFallback});
      pixels.push([...clip.canvas.getContext("2d").getImageData(10, 10, 1, 1).data]);
      player.dispose();
    } finally {
      window.VideoDecoder = original;
    }
  }
  const failed = await window.player([first, {...mov, canvas: window.clips[1].canvas}], {rate: 8}).then(() => false, () => true);
  return {reasons, pixels, failed, frames: window.closedFrames, bitmaps: window.closedBitmaps};
}

async function regressions(names) {
  const results = [];
  for (const name of names) {
    const clip = {...window.clips[0], filename: name + ".mp4"};
    clip.bytes = new Uint8Array(await (await fetch(clip.filename)).arrayBuffer());
    const before = window.closedFrames;
    const reasons = [];
    const player = await window.player([clip], {rate: 24, hostFrameFallback: (_, error) => {
      reasons.push(error.message);
      return [new ImageData(1, 1)];
    }});
    try {
      if (name === "long") player.seek(127);
    } finally {
      player.dispose();
    }
    results.push([name, reasons, window.closedFrames - before]);
  }
  return results;
}

async function hostLimits() {
  const clip = {...window.clips[0], filename: "host.mov"};
  const frame = new ImageData(512, 512);
  const over = [];
  for (const pixels of [Array(129).fill(frame), Array(241).fill(new ImageData(1, 1))]) {
    const result = await window.player([clip], {rate: 24, hostFrameFallback: () => pixels})
      .then(player => { player.dispose(); return false; }, error => error instanceof RangeError);
    over.push(result);
  }
  return over;
}

async function checkRegressions(page) {
  const names = CHECKLIST_REVIEW_CLIPS ? ["long", ...reviewClips] : ["long"];
  const results = await page.evaluate(regressions, names);
  console.log("Parser refusals and WebCodecs output counts", JSON.stringify(results));
  const expected = [["long", [], 128]];
  if (CHECKLIST_REVIEW_CLIPS) {
    expected.push(["rot90", ["UnsupportedTransform"], 0], ["trimstart", ["UnsupportedEdit"], 0],
      ["trimend", ["UnsupportedEdit"], 0], ["trimboth", ["UnsupportedEdit"], 0],
      ["plain24", [], 24], ["vfr", [], 6]);
  }
  assert.deepEqual(results, expected);
  assert.deepEqual(await page.evaluate(hostLimits), [true, true]);
}

test("paired H.264 WebCodecs playback through release Wasm", {timeout: 45000}, async () => {
  const clips = [fixture("new.mp4", 0), fixture("old.mp4", 1)];
  const browser = await chromium.launch({executablePath: CHECKLIST_BROWSER, headless: true, args: ["--mute-audio"]});
  try {
    const page = await browser.newPage({viewport: {width: 1600, height: 850}});
    const errors = [];
    page.on("pageerror", e => errors.push(e.message));
    const result = await mount(page, clips);
    assert.deepEqual(result.samples, clips.map(clip => clip.packets));
    assert.deepEqual(result.labels, ["New take", "Earlier take"]);
    assert.equal(result.rate, 12);
    console.log(browser.version(), "16/16 Wasm packets match ffprobe. Display order and rate passed.");
    await page.evaluate(observer);
    for (const rate of [8, 12, 24]) score(rate, await page.evaluate(measure, rate));
    const report = await page.evaluate(fallback);
    console.log(JSON.stringify(report));
    assert.deepEqual(report.reasons, [["fallback.mov", "Host decoder needed"], ["prores.mp4", "UnsupportedCodec"],
      ["new.mp4", "Host decoder needed"]]);
    assert.deepEqual(report.pixels, Array(3).fill([20, 40, 80, 255]));
    assert.equal(report.failed, true);
    assert.equal(report.frames, 56);
    assert.equal(report.bitmaps, 59);
    await checkRegressions(page);
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
});
