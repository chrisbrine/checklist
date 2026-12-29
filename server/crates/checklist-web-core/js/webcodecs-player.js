// Import alongside the initialized checklist-web-core bindings. No network or
// access decisions here. The caller supplies only verified originals.
import {mediaDisplay, parse_mp4_h264} from "./checklist_web_core.js";

export function displayTake(row) {
  // Normalize display text only. Original filenames and indices stay untouched.
  const originals = row.originals?.map(file => ({...file, filename: file.filename.normalize("NFC")}));
  return JSON.parse(mediaDisplay(JSON.stringify({...row, originals})));
}

// At 512 square this caches 128 RGBA pictures per clip. The host path
// and WebCodecs share the same limit, with at most two clips per player.
const maxDecodedBytes = 128 * 1024 * 1024;
function budget(width, height, count) {
  if (![width, height, count].every(n => Number.isSafeInteger(n) && n > 0) ||
      width > 4096 || height > 4096 || count > 240 || width * height * count * 4 > maxDecodedBytes) {
    throw new RangeError("Take exceeds the short-clip frame budget");
  }
}

function context(canvas) {
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("Canvas unavailable");
  ctx.imageSmoothingEnabled = false;
  return ctx;
}

// One surface for the pictures of all clips. With a new one for each picture,
// WebKit held about 100 MB more after a fast scroll through 50 cards.
let shared;
function surface(width, height) {
  const canTransfer = Boolean(globalThis.OffscreenCanvas?.prototype.transferToImageBitmap);
  const canvas = canTransfer ? shared ??= new OffscreenCanvas(width, height) : document.createElement("canvas");
  if (canvas.width !== width || canvas.height !== height) Object.assign(canvas, {width, height});
  return canvas;
}

/** Zero and drop the shared offscreen staging surface so protected pixels do not linger after auth wipe. */
export function clearSharedSurface() {
  if (!shared) return;
  try { shared.getContext("2d")?.clearRect(0, 0, shared.width, shared.height); } catch {}
  shared.width = shared.height = 0;
  shared = undefined;
}
globalThis[Symbol.for("checklist.webcodecs.clear")] = clearSharedSurface;

// Copy at source resolution before scaling. Release decoder surfaces immediately,
// even on errors, so a small hardware decoder pool cannot stall flush(). Drawing
// and taking the picture are one synchronous step, so clips never mix.
function snapshot(frame, width, height) {
  const canvas = surface(width, height), ctx = context(canvas);
  ctx.clearRect(0, 0, width, height);
  if (frame instanceof ImageData) ctx.putImageData(frame, 0, 0);
  else ctx.drawImage(frame, 0, 0, width, height);
  return canvas.transferToImageBitmap?.() ?? canvas;
}

function release(frames) {
  for (const {image} of frames) {
    if (image.close) image.close();
    else image.width = 0;
  }
  frames.length = 0;
}

function collect(meta, frames) {
  let failure;
  function output(frame) {
    try {
      if (failure) return;
      if (frames.length >= meta.samples.length || frame.displayWidth !== meta.width || frame.displayHeight !== meta.height) {
        throw new Error("Unexpected video frame");
      }
      frames.push({time: frame.timestamp, image: snapshot(frame, meta.width, meta.height)});
    } catch (error) {
      failure = error;
    } finally {
      frame.close();
    }
  }
  const decoder = new VideoDecoder({output, error: error => { failure = error; }});
  return {decoder, check() {
    if (failure) throw failure;
    frames.sort((a, b) => a.time - b.time);
    const expected = meta.samples.map(sample => sample.pts_us).sort((a, b) => a - b);
    if (frames.length !== expected.length || frames.some((frame, at) => frame.time !== expected[at])) {
      throw new Error("Incomplete video");
    }
  }};
}

async function decode({bytes, filename}, frames) {
  if (/\.mov$/i.test(filename) || typeof VideoDecoder !== "function") throw new Error("Host decoder needed");
  if (!(bytes instanceof Uint8Array) || bytes.length > 64 * 1024 * 1024) throw new RangeError("Invalid clip bytes");
  const meta = JSON.parse(parse_mp4_h264(bytes));
  budget(meta.width, meta.height, meta.samples.length);
  const config = {codec: meta.codec, description: new Uint8Array(meta.description),
    codedWidth: meta.width, codedHeight: meta.height};
  if (!(await VideoDecoder.isConfigSupported(config)).supported) throw new Error("Unsupported decoder");
  const {decoder, check} = collect(meta, frames);
  try {
    decoder.configure(config);
    for (const sample of meta.samples) {
      decoder.decode(new EncodedVideoChunk({
        type: sample.is_keyframe ? "key" : "delta", timestamp: sample.pts_us, duration: sample.duration_us,
        data: bytes.subarray(sample.offset, sample.offset + sample.size),
      }));
    }
    await decoder.flush();
    check();
  } finally {
    if (decoder.state !== "closed") decoder.close();
  }
}

async function load(clip, hostFrameFallback) {
  const frames = [];
  try {
    await decode(clip, frames);
  } catch (error) {
    release(frames);
    if (!hostFrameFallback) throw error;
    const pixels = await hostFrameFallback(clip, error);
    if (!Array.isArray(pixels)) throw new TypeError("Expected an array of RGBA frames");
    const {width, height} = pixels[0] ?? {};
    budget(width, height, pixels.length);
    try {
      for (const frame of pixels) {
        if (!(frame instanceof ImageData) || frame.width !== width || frame.height !== height) {
          throw new TypeError("Expected same-size RGBA frames");
        }
        frames.push({image: snapshot(frame, width, height)});
      }
    } catch (failure) {
      release(frames);
      throw failure;
    }
  }
  return frames;
}

function clock(tiles, rate) {
  const count = Math.max(...tiles.map(t => t.frames.length));
  let timer, start, position = 0, disposed = false;
  function draw() {
    for (const {ctx, frames} of tiles) {
      const {width, height} = ctx.canvas;
      ctx.imageSmoothingEnabled = false;
      ctx.clearRect(0, 0, width, height);
      ctx.drawImage(frames[position % frames.length].image, 0, 0, width, height);
    }
  }
  function schedule() {
    const due = start + (position + 1) * 1000 / rate;
    timer = setTimeout(tick, Math.max(1, due - performance.now()));
  }
  function tick() {
    if (timer === undefined || disposed) return;
    const next = Math.floor((performance.now() - start) * rate / 1000);
    if (next > position) {
      position = next;
      draw();
    }
    schedule();
  }
  function play() {
    if (timer !== undefined || disposed) return;
    start = performance.now() - position * 1000 / rate;
    schedule();
  }
  function pause() {
    clearTimeout(timer);
    timer = undefined;
  }
  function seek(frame) {
    if (disposed) return;
    if (!Number.isSafeInteger(frame) || frame < 0) {
      throw new RangeError("Invalid frame index");
    }
    const playing = timer !== undefined;
    pause();
    position = frame;
    draw();
    if (playing) play();
  }
  function reset() { pause(); seek(0); }
  function dispose() {
    pause();
    disposed = true;
    for (const {ctx, frames} of tiles) {
      release(frames);
      ctx.clearRect(0, 0, ctx.canvas.width, ctx.canvas.height);
    }
    tiles.length = 0;
  }
  draw();
  return {play, pause, seek, reset, dispose, count};
}

/**
 * Start paused on frame zero. Each clip has {canvas, filename, bytes: Uint8Array}.
 * Seek uses a zero-based frame number. The host hook returns presentation-ordered
 * ImageData[] from verified desktop RGBA or a browser video adapter.
 */
export async function createTakePlayer(clips, {rate, hostFrameFallback} = {}) {
  if (!Number.isFinite(rate) || rate < 1 || rate > 240 || ![1, 2].includes(clips.length)) {
    throw new RangeError("Expected one or two clips and a rate from 1 to 240");
  }
  const contexts = clips.map(clip => context(clip.canvas));
  const results = await Promise.allSettled(clips.map(clip => load(clip, hostFrameFallback)));
  try {
    const tiles = results.map((result, index) => {
      if (result.status === "rejected") throw result.reason;
      return {ctx: contexts[index], frames: result.value};
    });
    return clock(tiles, rate);
  } catch (error) {
    for (const result of results) if (result.status === "fulfilled") release(result.value);
    throw error;
  }
}
