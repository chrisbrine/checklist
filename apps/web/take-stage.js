import {blankMedia, button, el, released, releaseMedia} from "./dom.js";

/**
 * How many milliseconds a file may stay without a sign of life, and the pauses before the page asks for it again by itself.
 * A picture gives no sign while it loads, but the gateway ends each answer after two minutes. Tests shorten them.
 */
export const patience = {video: 30_000, img: 130_000, again: [1_000, 2_000, 4_000, 8_000, 15_000]};
const refusedText = "This browser does not start videos by itself. Press Play.";

/** Why a file is not drawn, in plain words, whether another try can help, and whether the page tries again by itself. */
function fault({node, heard}) {
  if (node.tagName === "IMG") {
    return performance.getEntriesByName(node.src).at(-1)?.responseStatus === 200
      ? ["This picture is damaged, or this browser does not know its format.", false, false] : ["The server did not send this picture.", true, true];
  }
  if (node.error?.code === 3) return ["This browser cannot decode the file. It may be damaged.", false, false];
  if (node.error?.code === 2) return ["The connection broke off while this take loaded.", true, true];
  // A refused answer has no bytes, and the element does not tell its status. A busy gateway refuses the third answer at a time.
  return heard ? ["This browser cannot play the format of this file.", true, false] : ["The server did not send this take.", true, true];
}

/**
 * The seconds between two pictures of a clip, from what `requestVideoFrameCallback` says: [time in the clip, count of drawn pictures].
 * A busy page skips calls, and the count covers them. A busy decoder skips pictures, so the shortest step is the clip's own.
 * All steps together even out times that a file rounds. [NaN, NaN] stands for a jump of the clip.
 */
export function clipStep(seen) {
  const steps = seen.slice(1).map(([time, count], place) => [time - seen[place][0], count - seen[place][1]]).filter(([time, count]) => time > 0 && count > 0);
  const shortest = Math.min(...steps.map(([time, count]) => time / count)), sum = values => values.reduce((all, value) => all + value, 0);
  return steps.length ? sum(steps.map(([time]) => time)) / sum(steps.map(([time]) => Math.round(time / shortest))) : NaN;
}

/**
 * Plays a clip at the rate that the item states. Without one, or without a way to look at pictures, it keeps its own.
 * On a busy host the browser can count one picture twice, and one measurement alone would leave the clip at a wrong speed. So a second one must agree.
 */
function keepRate(node, rate, changed) {
  if (!rate || typeof node.requestVideoFrameCallback !== "function") return;
  let seen = [], isSlow = false, hasJumped = false, last = NaN;
  // The clip starts again when it is ready, with the others of its card and in its loop. No step leads over such a jump.
  node.addEventListener("seeking", () => { hasJumped = true; });
  const look = (_now, {mediaTime, presentedFrames}) => {
    if (!node.seeking) {
      if (hasJumped) seen.push([NaN, NaN]);
      hasJumped = false;
      seen.push([mediaTime, presentedFrames]);
    }
    if (seen.length < 8) return void node.requestVideoFrameCallback(look);
    const step = clipStep(seen), pace = rate * step;
    // A screen draws about 60 pictures in a second. Of a faster clip it shows each one only when the clip runs slowly.
    if (step < 1 / 45 && !isSlow) {
      [seen, isSlow, node.playbackRate] = [[], true, 0.25];
      return void node.requestVideoFrameCallback(look);
    }
    const wanted = !(Math.abs(pace - 1) >= 0.02) ? 1 : Math.max(0.0625, Math.min(pace, 16)), isSure = Math.abs(step / last - 1) < 0.02;
    // A fast clip stays slow until it is sure, because at its own speed the screen leaves pictures out.
    if (node.playbackRate !== wanted && (isSure || !isSlow)) {
      node.playbackRate = wanted;
      changed();
    }
    if (isSure) return;
    [seen, last] = [[], step];
    node.requestVideoFrameCallback(look);
  };
  node.requestVideoFrameCallback(look);
}

/** The browser has the whole clip. Of a long one it has only the part ahead, and asks for more while it plays. */
function whole({buffered, duration}) {
  return buffered.length === 1 && buffered.start(0) < 0.2 && buffered.end(0) > duration - 0.2;
}

/**
 * The pictures of one Media review card: its takes and the comparison piece. They start together and stop together.
 * The TakeDeck of the page says when they are in view and when each one loads.
 * `about` has the stated rate and the name of the take. With `onRequest` nothing plays before a press, the first clip has its sound,
 * and nothing loops. `dress(piece)` gives what stands in the caption beside the label, and `open(place)` runs on a press on a picture.
 */
export class TakeStage {
  visible = false;
  #plays = null;
  #refused = false;

  constructor(deck, key, pieces, about) {
    Object.assign(this, {deck, about, rate: about.rate, name: about.name});
    this.pieces = pieces.map((piece, place) => ({...piece, screen: this.#screen(`${key}:screen:${place}`, place, piece), tags: el("span", {className: "take-tags"})}));
    this.toggle = button("Pause", () => {
      this.#plays = !this.wanted;
      this.#refused = false;
      if (this.#plays && about.onRequest) deck.solo(this);
      this.resume();
    }, {className: "link take-toggle", data: {key: `${key}:play`}});
    const moves = this.pieces.find(piece => piece.video && piece.src);
    const isStill = !this.pieces.some(piece => piece.video);
    this.element = el("div", {className: isStill ? "take-stage still" : "take-stage", data: {count: Math.min(pieces.length, 2)}},
      ...this.pieces.map(piece => el("figure", {className: piece.className}, piece.screen,
        el("figcaption", {}, el("span", {className: "take-label", text: piece.label, attrs: {title: piece.name}}), piece === moves ? this.toggle : null, piece.tags))));
    this.element.style.setProperty("--count", pieces.length);
    this.dress(about);
  }

  /** Asks for nothing yet. The deck calls it once, after the class that knows how to draw each piece is complete. */
  prepare() {
    for (const piece of this.pieces) {
      if (piece.src) this.fresh(piece);
      else this.tell(piece, piece.reason, false);
    }
    this.update();
    return this;
  }

  #screen(key, place, {label}) {
    if (!this.about.open) return el("div", {className: "take-screen", attrs: {tabindex: -1}, data: {key}});
    const open = event => { if (!event.target.closest("button, a")) this.about.open(place); };
    return el("div", {className: "take-screen opens", attrs: {tabindex: 0, role: "group", "aria-label": `${label}, ${this.name}. Press Return for a closer look.`}, data: {key},
      on: {click: open, keydown: event => {
        if (event.key !== "Enter" || event.target !== event.currentTarget) return;
        event.preventDefault(); // Else the same press closes the viewer that it opened.
        open(event);
      }}});
  }

  /** The caption follows a new suggestion or key without loading the picture again. */
  dress(about) {
    this.about = about;
    if (about.dress) this.pieces.forEach((piece, place) => piece.tags.replaceChildren(...about.dress(place).filter(Boolean)));
  }

  /** The owner's own play or pause of this card counts until the button of the page changes them all. */
  get wanted() { return this.#plays ?? (!this.about.onRequest && !this.deck.paused); }
  get runs() { return this.visible && this.wanted && !document.hidden; }
  /** How many long clips of this card still ask for more while they play. */
  get open() { return this.runs ? this.pieces.filter(piece => piece.node?.play && piece.state === "ready" && !whole(piece.node)).length : 0; }

  follow() {
    this.#plays = null;
    this.#refused = false;
    this.resume();
  }

  play(on) {
    this.#plays = on;
    this.update(on);
    this.deck.turn();
  }

  /** Another card got the sound, or this one left the view. It waits for a press then. */
  rest() {
    if (!this.#plays) return;
    this.#plays = false;
    this.update();
  }

  /** Two clips start again together. A single one goes on where it stopped. */
  resume() {
    if (this.about.onRequest && !this.visible) this.rest();
    this.update(this.runs && !this.about.onRequest && this.pieces.filter(piece => piece.video).length > 1);
    this.deck.turn();
  }

  makeNode(piece) {
    const name = `${piece.label}: ${piece.name}`, {onRequest} = this.about;
    if (!piece.video) return el("img", {className: "take-media", attrs: {alt: name, decoding: "async"}});
    const node = el("video", {className: "take-media", attrs: {loop: !onRequest, playsinline: true, preload: onRequest ? "metadata" : "auto", "aria-label": name}});
    node.muted = !onRequest || piece !== this.pieces.find(one => one.video && one.src);
    node.addEventListener("ended", () => { if (this.pieces.every(one => !one.node?.play || one.node.ended || one.node.paused)) this.rest(); });
    return node;
  }

  fresh(piece) {
    clearTimeout(piece.timer);
    clearTimeout(piece.waitTimer); piece.waitTimer = null;
    const node = this.makeNode(piece);
    const on = (types, work) => types.forEach(type => node.addEventListener(type, () => { if (!released(node)) work(type); }));
    on(["progress", "suspend", "canplaythrough", "playing", "waiting", "load"], type => this.#hear(piece, type));
    on(["error"], () => { this.retryLater(piece, ...fault(piece)); });
    on(["waiting"], () => {
      clearTimeout(piece.waitTimer);
      piece.waitTimer = setTimeout(() => {
        piece.waitTimer = null;
        if (node.isConnected && !node.paused && node.readyState < 3) this.say(piece, "Loading…");
      }, 600);
    });
    on(["playing"], () => { clearTimeout(piece.waitTimer); piece.waitTimer = null; this.say(piece, null); });
    Object.assign(piece, {node, state: "new", heard: false, status: el("p", {className: "take-status"})});
    this.say(piece, "Loading…");
    piece.screen.replaceChildren(node, piece.status);
  }

  say(piece, text) {
    piece.status.hidden = !text;
    if (text) piece.status.textContent = text;
  }

  /** The turn of this file: it is the only one that the page asks for now. */
  start(piece) {
    piece.state = "loading";
    this.say(piece, "Loading…");
    piece.node.setAttribute("src", piece.src);
    if (piece.video) keepRate(piece.node, this.rate, () => this.update(!this.about.onRequest));
    this.#hear(piece, "start");
    this.update();
  }

  /** Every sign of life starts the patience again. The turn ends when the browser asks for nothing more. */
  #hear(piece, type) {
    const {node} = piece, isIdle = type === "load" || (node.networkState === 1 && node.readyState > 0 && type !== "waiting");
    clearTimeout(piece.timer);
    if (type === "progress") piece.heard = true;
    if (piece.state === "loading" && (isIdle || type === "canplaythrough")) this.#ready(piece);
    if (isIdle) {
      // Of a long clip the browser first asks for a part. If a later part always fails, the first one must not load without end.
      if (!piece.video || whole(node)) piece.tries = 0;
      this.deck.done(piece);
    } else piece.timer = setTimeout(() => this.#quiet(piece), piece.video ? patience.video : patience.img);
  }

  /** Nothing came for a while. A clip that can go on with what it has is left alone. */
  #quiet(piece) {
    if (released(piece.node)) return;
    if (document.hidden) return this.#hear(piece, "waiting");
    if (piece.node.readyState > 2 || this.#refused) return this.deck.done(piece);
    this.deck.onError();
    this.fail(piece, `No data of this file came for ${Math.round((piece.video ? patience.video : patience.img) / 1000)} seconds.`, true);
  }

  #ready(piece) {
    const {node} = piece;
    this.shape(piece.video ? node.videoWidth / node.videoHeight : node.naturalWidth / node.naturalHeight);
    piece.state = "ready";
    this.say(piece, piece.video && this.#refused ? refusedText : null);
    if (!piece.video) this.about.drawn?.(piece);
    this.update(!this.about.onRequest);
  }

  /** All places of a card have one shape, that of its narrowest picture. */
  shape(ratio) {
    if (ratio > 0) this.element.style.setProperty("--shape", this.ratio = Math.max(0.5, Math.min(ratio, this.ratio ?? 2)));
  }

  /** `start` begins again at the first frame, so that all pictures of the card start together. */
  update(start = false) {
    const word = this.wanted ? "Pause" : "Play";
    this.toggle.textContent = word;
    this.toggle.dataset.sign = word.toLowerCase();
    this.toggle.setAttribute("aria-label", `${word} ${this.name}`);
    this.toggle.hidden = !this.pieces.some(piece => piece.video && piece.state !== "failed");
    for (const {node, state} of this.pieces) {
      if (!node?.play || !["loading", "ready"].includes(state)) continue;
      if ((start || node.ended) && state === "ready") node.currentTime = 0;
      if (this.runs) node.play().catch(error => this.#refuse(error));
      else node.pause();
    }
  }

  #refuse(error) {
    if (error?.name !== "NotAllowedError") return;
    this.#refused = true;
    this.#plays = false;
    this.update();
    for (const piece of this.pieces) if (piece.video && piece.src && piece.state !== "failed") this.say(piece, refusedText);
  }

  /** A busy server gets another try after a pause, a few times. Then the card says why nothing plays. */
  retryLater(piece, text, canRetry, isBusy) {
    const pause = isBusy ? patience.again[piece.tries ?? 0] : undefined;
    this.deck.onError();
    if (pause === undefined) return this.fail(piece, text, canRetry);
    piece.tries = (piece.tries ?? 0) + 1;
    blankMedia(piece.node);
    this.fresh(piece);
    piece.state = "resting";
    this.say(piece, "Waiting for the server…");
    this.deck.later(this, piece, pause);
  }

  fail(piece, text, canRetry) {
    blankMedia(piece.node);
    this.tell(piece, text, canRetry);
    this.update();
    this.deck.done(piece);
  }

  /** Says in the place of a picture why it is not there. */
  tell(piece, text, canRetry) {
    clearTimeout(piece.timer); clearTimeout(piece.waitTimer); piece.waitTimer = null;
    piece.state = "failed";
    const retry = button("Retry", () => {
      piece.tries = 0;
      if (document.activeElement === retry) piece.screen.focus({preventScroll: true});
      this.fresh(piece); this.deck.load(this);
    }, {data: {key: `${this.toggle.dataset.key}:retry:${this.pieces.indexOf(piece)}`}, attrs: {"aria-label": `Retry ${piece.label}`}});
    piece.screen.replaceChildren(el("div", {className: "take-fault", attrs: {role: "status"}}, el("p", {text}), canRetry ? retry : null, piece.help?.()));
  }

  /** The card left the page for good. A timer that still runs would keep all of it in memory. */
  end() {
    this.visible = false; releaseMedia(this.element);
    for (const piece of this.pieces) { clearTimeout(piece.timer); clearTimeout(piece.waitTimer); piece.waitTimer = null; }
  }

  /** Lets the bytes go. A picture that is seen again loads again. */
  unload(pieces = this.pieces) {
    for (const piece of pieces.filter(item => ["loading", "ready"].includes(item.state))) {
      clearTimeout(piece.waitTimer); piece.waitTimer = null;
      blankMedia(piece.node); this.fresh(piece); this.deck.done(piece);
    }
  }
}
