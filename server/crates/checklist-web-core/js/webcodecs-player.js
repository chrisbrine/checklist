// Import alongside the initialized checklist-web-core bindings. No network or
// access decisions here. The caller supplies only verified originals.
import {parse_mp4_h264, parse_mp4_h264_headers} from "./checklist_web_core.js";

const maxMp4Bytes = 64 * 1024 * 1024;
const maxHeaderBytes = 4 * 1024 * 1024;
const maxTopBoxes = 4096;
const mdatKind = 0x6d646174;

function readTopBox(view, pos, total) {
  if (pos + 8 > total) return null;
  let size = view.getUint32(pos), header = 8;
  const kind = view.getUint32(pos + 4);
  if (size === 1) {
    if (pos + 16 > total) return null;
    size = Number(view.getBigUint64(pos + 8));
    header = 16;
  }
  if (!Number.isSafeInteger(size) || size < header || pos + size > total) return null;
  return {kind, header, end: pos + size, size};
}

function scanMp4TopBoxes(bytes) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const metaSlices = [], mdatRanges = [];
  let pos = 0, metaLen = 0, count = 0;
  while (pos < bytes.byteLength && count < maxTopBoxes) {
    const box = readTopBox(view, pos, bytes.byteLength);
    if (!box) return {reason: "invalid_box"};
    if (box.kind === mdatKind) mdatRanges.push(pos + box.header, box.end);
    else {
      metaLen += box.size;
      if (metaLen > maxHeaderBytes) return {reason: "header_limit"};
      metaSlices.push([pos, box.end]);
    }
    pos = box.end;
    count += 1;
  }
  if (pos !== bytes.byteLength) return {reason: count >= maxTopBoxes ? "box_limit" : "truncated"};
  return {reason: "ok", metaSlices, metaLen, mdatRanges};
}

/** Parse MP4 H.264 metadata once without copying mdat payloads into Wasm linear memory. */
export function parseMp4Meta(bytes, {parseFull = parse_mp4_h264, parseHeaders = parse_mp4_h264_headers} = {}) {
  if (!(bytes instanceof Uint8Array) || !bytes.byteLength) throw new RangeError("Invalid MP4 container (invalid)");
  if (bytes.byteLength > maxMp4Bytes) throw new RangeError("Invalid MP4 container (file_limit)");
  const scanned = scanMp4TopBoxes(bytes);
  if (scanned.reason === "header_limit") return JSON.parse(parseFull(bytes));
  if (scanned.reason !== "ok") throw new RangeError(`Invalid MP4 container (${scanned.reason})`);
  const metaBoxes = new Uint8Array(scanned.metaLen);
  let writeAt = 0;
  for (const [start, end] of scanned.metaSlices) {
    metaBoxes.set(bytes.subarray(start, end), writeAt);
    writeAt += end - start;
  }
  return JSON.parse(parseHeaders(bytes.byteLength, metaBoxes, new Uint32Array(scanned.mdatRanges)));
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

async function decode({bytes, filename, meta: givenMeta}, frames) {
  if (/\.mov$/i.test(filename) || typeof VideoDecoder !== "function") throw new Error("Host decoder needed");
  if (!(bytes instanceof Uint8Array) || bytes.length > maxMp4Bytes) throw new RangeError("Invalid clip bytes");
  const meta = givenMeta ?? parseMp4Meta(bytes);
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
  let bytes = tiles.reduce((sum, {frames}) => sum + frames.reduce((s, {image}) => s + (image.width || 0) * (image.height || 0) * 4, 0), 0);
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
    bytes = 0;
    for (const {ctx, frames} of tiles) {
      release(frames);
      ctx.clearRect(0, 0, ctx.canvas.width, ctx.canvas.height);
    }
    tiles.length = 0;
  }
  draw();
  return {play, pause, seek, reset, dispose, count, get bytes() { return bytes; }};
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
