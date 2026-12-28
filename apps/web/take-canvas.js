/* Short clips on a sharp canvas: every picture of a loop, at the stated rate, with the pixels of the file. The shared player draws them
 * (server/crates/checklist-web-core/js/webcodecs-player.js). What it cannot decode plays in a video element, as TakeStage does it. */
import {el, released} from "./dom.js";
import {desktop, hostFrames} from "./media-host.js";
import {applicationFetch} from "./read.js";
import {TakeStage, patience} from "./take-stage.js";

/** Longer files go straight to the video element, which asks only for the part ahead. */
const maxClipBytes = 16 * 1024 * 1024;
const keptBytes = 48 * 1024 * 1024;
/** Cards out of view that keep their last picture, so that a part of one at the edge is not empty. The bytes of the others are still here, and they decode again in a moment. */
const idleCanvases = 3;
/** The owner has seen a take after one whole loop and at least this long. */
const watchSeconds = 1;
let releasePlayerSurface = null;

/** Zero any shared OffscreenCanvas allocated by the take player without loading it on demand. */
export function clearTakeCanvasSurface() {
  (releasePlayerSurface ?? globalThis[Symbol.for("checklist.webcodecs.clear")])?.();
}

/** Whether the shared player may try this file. The app around the page can decode more than a browser. */
export const isClip = ({name, size}) => (/\.mp4$/i.test(name) || (desktop().can("frames") && /\.(mov|m4v)$/i.test(name))) && Number(size) <= maxClipBytes;

/** A file that did not come: the words for its place, whether another try can help, and whether the page tries again by itself. */
class Missing extends Error {
  constructor(text, canRetry, isBusy) {
    super(text);
    this.words = [text, canRetry, isBusy];
  }
}

const hex = buffer => [...new Uint8Array(buffer)].map(byte => byte.toString(16).padStart(2, "0")).join("");
const clipCount = (times, players) => Math.max(1, ...times.map(time => time.count || 0), ...players.map(player => player.count || 0));
async function loadTakeModules() {
  const [playerMod, core] = await Promise.all([import("./webcodecs-player.js"), import("./checklist_web_core.js")]);
  releasePlayerSurface = playerMod.clearSharedSurface ?? releasePlayerSurface;
  return [playerMod.createTakePlayer, core];
}

/** The whole file, only when it has the size and the digest that the list names. */
async function fetched({src, size, sha256}, signal) {
  let response, bytes;
  try {
    response = await fetch(src, {...applicationFetch, signal});
    if (response.ok) bytes = new Uint8Array(await response.arrayBuffer());
  } catch (error) {
    signal.throwIfAborted();
    throw new Missing("The connection broke off while this take loaded.", true, true, {cause: error});
  }
  if (!bytes) throw new Missing("The server did not send this take.", true, response.status === 429 || response.status >= 500);
  if (bytes.byteLength !== Number(size) || hex(await crypto.subtle.digest("SHA-256", bytes)) !== sha256) {
    throw new Missing("This file is not the one of this review, so it is not shown.", true, false);
  }
  return bytes;
}

/** The bytes of the last clips, so that another view or a return into view needs no second request. */
export class ClipBytes {
  #kept = new Map();
  #size = 0;

  async get(piece, signal) {
    const known = this.#kept.get(piece.src), bytes = known ?? await fetched(piece, signal);
    this.#kept.delete(piece.src);
    this.#kept.set(piece.src, bytes);
    if (!known) this.#size += bytes.byteLength;
    for (const [src, old] of this.#kept) {
      if (this.#size <= keptBytes) break;
      this.#kept.delete(src);
      this.#size -= old.byteLength;
    }
    return bytes;
  }

  clear() {
    this.#kept.clear();
    this.#size = 0;
  }
}

/** The number of pictures in a clip and its own rate. A clip with uneven steps has none, and then the video element keeps its times. */
function timing(core, {bytes}) {
  if (!bytes) return {};
  let clip;
  try { clip = JSON.parse(core.parse_mp4_h264(bytes)); } catch { return {}; }
  const steps = clip.samples.map(sample => sample.duration_us), mean = steps.reduce((sum, step) => sum + step, 0) / steps.length;
  return {count: steps.length, ratio: clip.width / clip.height, rate: steps.every(step => Math.abs(step - mean) <= mean * 0.02) ? 1e6 / mean : null};
}

/** A canvas that is no longer shown gives its pixels back now. Safari's engine else keeps them until it collects garbage, some 2 MB each. */
function empty({node}) {
  if (node?.tagName === "CANVAS") node.width = node.height = 0;
}

export class CanvasStage extends TakeStage {
  #reel = null;
  #building = null;
  #loads = new Map();
  #sizes = typeof ResizeObserver === "function" ? new ResizeObserver(() => this.#fit()) : null;

  /** The clips of the canvas. After a clip that the shared player cannot decode there are none, and video elements play instead. */
  get clips() { return this.isPlain ? [] : this.pieces.filter(piece => piece.isClip && piece.state !== "failed"); }

  get keeps() { return this.clips.length ? idleCanvases : undefined; }

  makeNode(piece) {
    if (this.isPlain || !piece.isClip) return super.makeNode(piece);
    this.#sizes?.observe(piece.screen);
    return el("canvas", {className: "take-media", attrs: {role: "img", "aria-label": `${piece.label}: ${piece.name}`}});
  }

  start(piece) {
    if (piece.node.tagName !== "CANVAS") return super.start(piece);
    piece.state = "loading";
    this.say(piece, "Loading…");
    return this.#fetch(piece);
  }

  async #fetch(piece) {
    const {node} = piece, stop = new AbortController(), signal = AbortSignal.any([stop.signal, AbortSignal.timeout(patience.video)]);
    this.#loads.set(piece, stop);
    try { piece.bytes = /\.mp4$/i.test(piece.name) ? await this.deck.bytes.get(piece, signal) : null; }
    catch (error) {
      if (stop.signal.aborted || released(node)) return;
      const words = error instanceof Missing ? error.words : [`No data of this file came for ${Math.round(patience.video / 1000)} seconds.`, true, false];
      return void this.retryLater(piece, ...words);
    }
    if (stop.signal.aborted || released(node)) return;
    piece.state = "ready";
    piece.tries = 0;
    this.deck.done(piece);
    void this.#build();
  }

  /** Decodes all clips of the card together, as soon as each one is here and the card is in view. */
  async #build() {
    const {clips} = this;
    if (!this.visible || this.#reel || this.#building || !clips.length || clips.some(piece => piece.state !== "ready")) return;
    const turn = this.#building = {};
    try {
      const [createTakePlayer, core] = await loadTakeModules();
      const times = clips.map(piece => timing(core, piece)), rate = this.rate ?? times[0].rate;
      if (!rate) throw new Error("The clip has no even rate");
      this.shape(Math.min(...times.map(time => time.ratio ?? 1)));
      clips.forEach((piece, at) => { piece.ratio = times[at].ratio; });
      const players = await this.#players(createTakePlayer, clips, rate);
      if (turn !== this.#building) return players.forEach(player => player.dispose());
      this.#building = null;
      const count = clipCount(times, players);
      this.#reel = {players, rate, count, at: 0, since: null};
      for (const piece of clips) this.say(piece, null);
      this.#fit();
      this.deck.together(this);
    } catch { if (turn === this.#building) this.#play(clips); }
  }

  /** A player for every two clips: all of them or none. After a broken take those that did get ready, also later than it, give their pictures back at once. */
  async #players(createTakePlayer, clips, rate) {
    const pairs = clips.reduce((all, piece, at) => (at % 2 ? all : [...all, clips.slice(at, at + 2)]), []);
    const made = await Promise.allSettled(pairs.map(pair => createTakePlayer(pair.map(({node, bytes, name, target}) =>
      ({canvas: node, bytes, filename: name, target})), {rate, hostFrameFallback: this.#hostFrames(clips)})));
    const players = made.flatMap(({value}) => value ?? []), fault = made.find(({status}) => status === "rejected");
    if (!fault) return players;
    players.forEach(player => player.dispose());
    throw fault.reason;
  }

  #hostFrames(clips) {
    if (!desktop().can("frames")) return undefined;
    return async ({canvas, target}) => {
      const frames = await hostFrames(target);
      clips.find(piece => piece.node === canvas).ratio = frames[0].width / frames[0].height;
      return frames;
    };
  }

  /** The shared player cannot decode these clips. A video element can play some of them, and says why it cannot play the others. */
  #play(clips) {
    this.isPlain = true;
    this.#drop();
    for (const piece of clips) {
      if (/\.(mp4|webm)$/i.test(piece.name)) this.fresh(piece);
      else this.fail(piece, `This page cannot draw “${piece.name}”.`, false);
    }
    this.deck.load(this);
  }

  /** The picture that the clock shows now. The player counts in the same way. */
  #frame({at, since, rate}) { return since === null ? at : at + Math.max(0, Math.floor((performance.now() - since) * rate / 1000)); }

  /** The canvas has as many pixels as the screen has in its place, so that each pixel of the file stays sharp. */
  #fit() {
    if (!this.#reel) return;
    const pixels = window.devicePixelRatio || 1;
    let isChanged = false;
    for (const {node, screen, ratio = 1} of this.clips) {
      const {clientWidth: width, clientHeight: height} = screen, side = Math.min(width, height * ratio);
      const size = [side, side / ratio].map(length => Math.max(1, Math.round(length * pixels)));
      if (!side || (node.width === size[0] && node.height === size[1])) continue;
      [node.width, node.height] = size;
      isChanged = true;
    }
    if (isChanged) this.#seek(this.#frame(this.#reel));
  }

  #seek(frame) {
    const reel = this.#reel;
    for (const player of reel.players) player.seek(frame);
    Object.assign(reel, {at: frame, since: reel.since === null ? null : performance.now()});
  }

  /** Begins all clips at their first picture. The deck calls it for several cards in one go, so that they have one clock. */
  restart() {
    if (!this.#reel) return;
    this.#seek(0);
    this.#line();
  }

  /** The line under the new take runs once through the loop. A shorter clip runs on until one second was seen. */
  #line() {
    if (!this.about.hasLine) return;
    const {count, rate} = this.#reel, seconds = count / rate, line = el("span", {className: "loop", attrs: {"aria-hidden": "true"}}, el("i"));
    line.style.setProperty("--loop", `${seconds}s`);
    line.style.setProperty("--loops", Math.ceil(watchSeconds / seconds));
    this.clips[0].screen.querySelector(".loop")?.remove();
    this.clips[0].screen.append(line);
  }

  get isReady() { return Boolean(this.#reel); }

  update(start = false) {
    super.update(start);
    const reel = this.#reel;
    if (!reel) return;
    if (start) this.restart();
    if (this.runs === (reel.since !== null)) return;
    if (this.runs) reel.since = performance.now();
    else Object.assign(reel, {at: this.#frame(reel), since: null});
    for (const player of reel.players) player[this.runs ? "play" : "pause"]();
    this.element.classList.toggle("running", this.runs);
  }

  /** Decoded pictures are large. They go as soon as the card leaves the view, and the bytes of the file stay for its return. */
  resume() {
    if (!this.visible) this.#drop();
    super.resume();
    void this.#build();
  }

  #drop() {
    this.#building = null;
    this.#reel?.players.forEach(player => player.dispose());
    this.#reel = null;
    this.pieces.forEach(empty);
    this.element.classList.toggle("running", false);
  }

  end() {
    this.#drop();
    this.#sizes?.disconnect();
    for (const stop of this.#loads.values()) stop.abort();
    this.pieces.forEach(empty);
    super.end();
  }

  unload(pieces = this.pieces) {
    this.#drop();
    for (const piece of pieces) {
      this.#loads.get(piece)?.abort();
      piece.bytes = null;
      empty(piece);
    }
    super.unload(pieces);
  }
}
