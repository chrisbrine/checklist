/* Text-only DOM construction. User content is assigned with textContent and never parsed. */

let uniqueId = 0;

function setAttributes(node, attrs) {
  for (const [name, value] of Object.entries(attrs)) {
    if (value === null || value === undefined || value === false) continue;
    node.setAttribute(name, value === true ? "" : String(value));
  }
}

export function el(tag, options = {}, ...children) {
  const node = document.createElement(tag);
  if (options.className) node.className = options.className;
  if (options.text !== undefined && options.text !== null) node.textContent = String(options.text);
  setAttributes(node, options.attrs ?? {});
  Object.assign(node.dataset, options.data ?? {});
  for (const [name, listener] of Object.entries(options.on ?? {})) node.addEventListener(name, listener);
  node.append(...children.filter(child => child !== null && child !== undefined && child !== false));
  return node;
}

export function button(text, onClick, options = {}) {
  return el("button", {...options, text, attrs: {type: "button", ...options.attrs}, on: {click: onClick}});
}

/** A status badge whose color is always paired with its text. */
export function badge(label, tone = "neutral") {
  return el("span", {className: "badge", text: label, data: {tone}});
}

/** A definition list of non-empty label/value pairs. */
export function facts(pairs) {
  const list = el("dl", {className: "facts"});
  for (const [label, value] of pairs) {
    if (value === null || value === undefined || value === "") continue;
    list.append(el("dt", {text: label}), el("dd", {text: value}));
  }
  return list;
}

export function heading(level, text, key) {
  return el(`h${level}`, {text, attrs: {tabindex: -1}, data: key ? {key} : {}});
}

export function note(text, className = "note") {
  return el("p", {className, text});
}

export function paragraphs(text, className = "prose") {
  return el("div", {className}, ...String(text).split(/\n{2,}/).map(part => el("p", {text: part})));
}

/** A button disclosure with aria-expanded and a controlled region. */
export function disclosure({label, key, expanded, onToggle, content, extra}) {
  const id = `region-${++uniqueId}`;
  const toggle = el("button", {
    className: "disclosure",
    attrs: {type: "button", "aria-expanded": expanded ? "true" : "false", "aria-controls": id},
    data: {key},
    on: {click: () => onToggle(key, !expanded)},
  }, el("span", {className: "chevron", attrs: {"aria-hidden": "true"}}), el("span", {text: label}), extra);
  const region = el("div", {className: "region", attrs: {id, hidden: !expanded}});
  if (expanded) region.append(...[content()].flat().filter(Boolean));
  return el("div", {className: "disclosure-group"}, toggle, region);
}

function scrollParent(node) {
  return node.closest(".pane") ?? document.scrollingElement;
}

/** Remember focus (by data-key) and scroll positions before a passive re-render. */
function capture(container) {
  const active = document.activeElement;
  const keyed = container.contains(active) ? active?.closest("[data-key]") : null;
  const keys = [...container.querySelectorAll("[data-key]")].map(node => node.dataset.key);
  return {
    key: keyed?.dataset.key ?? null,
    index: keyed ? keys.indexOf(keyed.dataset.key) : -1,
    pane: scrollParent(container).scrollTop,
    page: window.scrollY,
  };
}

/** Restore focus and scroll; announce when the focused row disappeared. */
function restore(container, saved, announce, scroll = false) {
  if (!scroll) {
    scrollParent(container).scrollTop = saved.pane;
    window.scrollTo({top: saved.page});
  }
  if (!saved.key) return;
  const rows = [...container.querySelectorAll("[data-key]")];
  const same = rows.find(node => node.dataset.key === saved.key);
  if (same) {
    same.focus({preventScroll: true});
    return;
  }
  if (scroll) return;
  const nearest = rows[Math.min(saved.index, rows.length - 1)] ?? container.querySelector("h2, h3");
  nearest?.focus({preventScroll: true});
  announce("The focused item is no longer listed. Focus moved to the nearest remaining item.");
}

/** Replace a container's content while keeping focus, scroll and selection by stable key. `placed()` runs in between. */
export function replace(container, nodes, {passive, announce, scroll = false, placed}) {
  const saved = passive ? capture(container) : null;
  container.replaceChildren(...nodes.filter(Boolean));
  placed?.();
  if (saved) restore(container, saved, announce, scroll);
}

export function released(node) {
  return node.dataset.released === "true";
}

/** Stop and blank one media element so no protected bytes stay painted or loading. */
export function blankMedia(node) {
  node.dataset.released = "true";
  if (typeof node.pause === "function") node.pause();
  node.removeAttribute("src");
  if (typeof node.load === "function") node.load();
}

/** Release every image, video and audio element under `root`. */
export function releaseMedia(root) {
  for (const node of root?.querySelectorAll?.("img, video, audio") ?? []) blankMedia(node);
}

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

/** Plays a clip at the rate that the item states. Without one, or without a way to look at pictures, it keeps its own. */
function keepRate(node, rate, changed) {
  if (!rate || typeof node.requestVideoFrameCallback !== "function") return;
  let seen = [], isSlow = false, hasJumped = false;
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
    const wanted = !(Math.abs(pace - 1) >= 0.02) ? 1 : Math.max(0.0625, Math.min(pace, 16));
    if (node.playbackRate === wanted) return;
    node.playbackRate = wanted;
    changed();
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
 */
export class TakeStage {
  visible = false;
  #plays = null;
  #refused = false;

  constructor(deck, key, pieces, {rate, name}) {
    Object.assign(this, {deck, rate, name});
    this.pieces = pieces.map((piece, place) => ({...piece, screen: el("div", {className: "take-screen", attrs: {tabindex: -1}, data: {key: `${key}:screen:${place}`}})}));
    this.toggle = button("Pause", () => {
      this.#plays = !this.wanted;
      this.#refused = false;
      this.resume();
    }, {className: "link", data: {key: `${key}:play`}});
    const moves = this.pieces.find(piece => piece.video && piece.src);
    const isStill = !this.pieces.some(piece => piece.video);
    this.element = el("div", {className: isStill ? "take-stage still" : "take-stage", data: {count: Math.min(pieces.length, 2)}},
      ...this.pieces.map(piece => el("figure", {}, piece.screen,
        el("figcaption", {}, el("span", {className: "take-label", text: piece.label, attrs: {title: piece.name}}), piece === moves ? this.toggle : null))));
    this.element.style.setProperty("--count", pieces.length);
    for (const piece of this.pieces) {
      if (piece.src) this.#fresh(piece);
      else this.#tell(piece, piece.reason, false);
    }
    this.update();
  }

  /** The owner's own play or pause of this card counts until the button of the page changes them all. */
  get wanted() { return this.#plays ?? !this.deck.paused; }
  get #runs() { return this.visible && this.wanted && !document.hidden; }
  /** How many long clips of this card still ask for more while they play. */
  get open() { return this.#runs ? this.pieces.filter(piece => piece.video && piece.state === "ready" && !whole(piece.node)).length : 0; }

  follow() {
    this.#plays = null;
    this.#refused = false;
    this.resume();
  }

  /** Two clips start again together. A single one goes on where it stopped. */
  resume() {
    this.update(this.#runs && this.pieces.filter(piece => piece.video).length > 1);
    this.deck.turn();
  }

  #fresh(piece) {
    clearTimeout(piece.timer);
    const name = `${piece.label}: ${piece.name}`;
    const node = el(piece.video ? "video" : "img", {className: "take-media", attrs: piece.video
      ? {loop: true, playsinline: true, preload: "auto", "aria-label": name} : {alt: name, decoding: "async"}});
    if (piece.video) node.muted = true;
    const on = (types, work) => types.forEach(type => node.addEventListener(type, () => { if (!released(node)) work(type); }));
    on(["progress", "suspend", "canplaythrough", "playing", "waiting", "load"], type => this.#hear(piece, type));
    on(["error"], () => this.#broken(piece));
    // A clip that starts again also waits for a moment.
    on(["waiting"], () => setTimeout(() => { if (node.isConnected && !node.paused && node.readyState < 3) this.say(piece, "Loading…"); }, 600));
    on(["playing"], () => this.say(piece, null));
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
    if (piece.video) keepRate(piece.node, this.rate, () => this.update(true));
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
    const {node} = piece, shape = piece.video ? node.videoWidth / node.videoHeight : node.naturalWidth / node.naturalHeight;
    piece.state = "ready";
    this.say(piece, piece.video && this.#refused ? refusedText : null);
    if (shape > 0) this.element.style.setProperty("--shape", this.shape = Math.max(0.5, Math.min(shape, this.shape ?? 2)));
    this.update(true);
  }

  /** `start` begins again at the first frame, so that all pictures of the card start together. */
  update(start = false) {
    const word = this.wanted ? "Pause" : "Play";
    this.toggle.textContent = word;
    this.toggle.setAttribute("aria-label", `${word} ${this.name}`);
    this.toggle.hidden = !this.pieces.some(piece => piece.video && piece.state !== "failed");
    for (const {video, node, state} of this.pieces) {
      if (!video || !["loading", "ready"].includes(state)) continue;
      if (start && state === "ready") node.currentTime = 0;
      if (this.#runs) node.play().catch(error => this.#refuse(error));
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
  #broken(piece) {
    const [text, canRetry, isBusy] = fault(piece), pause = isBusy ? patience.again[piece.tries ?? 0] : undefined;
    this.deck.onError();
    if (pause === undefined) return this.fail(piece, text, canRetry);
    piece.tries = (piece.tries ?? 0) + 1;
    blankMedia(piece.node);
    this.#fresh(piece);
    piece.state = "resting";
    this.say(piece, "Waiting for the server…");
    this.deck.later(this, piece, pause);
  }

  fail(piece, text, canRetry) {
    blankMedia(piece.node);
    this.#tell(piece, text, canRetry);
    this.update();
    this.deck.done(piece);
  }

  /** Says in the place of a picture why it is not there. */
  #tell(piece, text, canRetry) {
    clearTimeout(piece.timer);
    piece.state = "failed";
    const retry = button("Retry", () => {
      piece.tries = 0;
      if (document.activeElement === retry) piece.screen.focus({preventScroll: true});
      this.#fresh(piece);
      this.deck.load(this);
    }, {data: {key: `${this.toggle.dataset.key}:retry:${this.pieces.indexOf(piece)}`}, attrs: {"aria-label": `Retry ${piece.label}`}});
    piece.screen.replaceChildren(el("div", {className: "take-fault", attrs: {role: "status"}}, el("p", {text}), canRetry ? retry : null, piece.help?.()));
  }

  /** The card left the page for good. A timer that still runs would keep all of it in memory. */
  end() {
    this.visible = false;
    releaseMedia(this.element);
    for (const piece of this.pieces) clearTimeout(piece.timer);
  }

  /** Lets the bytes go. A picture that is seen again loads again. */
  unload(pieces = this.pieces) {
    for (const piece of pieces.filter(item => ["loading", "ready"].includes(item.state))) {
      blankMedia(piece.node);
      this.#fresh(piece);
      this.deck.done(piece);
    }
  }
}
