/* Test-only: Media review with whole rounds in a real browser. */
import {after, before, beforeEach} from "node:test";
import {TakePage, skip} from "./take-page.js";

// Set only the test page's local calendar. Explicit receipt dates still parse normally.
export const receiptClock = nextYear => `window.Date = class extends Date {
  constructor(...args) { super(...(args.length ? args : [${nextYear ? "2027, 0, 1" : "2026, 11, 31"}, 12])); }
};`;

const usual = {hash: "", width: 1280, height: 860, isPhone: false, state: {}, ready: ".card, .compass, .table-frame, .empty, #list .warning"};

/** The desktop app around the page. It writes down what the page asks. `place` is what a page before this one told it. */
const hostScript = ({version = 1, modifier = "⌘", capabilities, answer = "", place = null}) => `window.asked = []; window.__checklistHost = Object.freeze({version: ${version}, modifier: "${modifier}",
  place: ${JSON.stringify(place)}, capabilities: ${JSON.stringify(capabilities)}, request: async (kind, args) => { window.asked.push([kind, args]); ${answer} }});`;

/** What runs before the page: the saved lists, the app, and shorter waiting times. */
function startScript({saved, host, patience, script = ""}) {
  const parts = [saved ? `localStorage.setItem("checklist.media.lists.v1", ${JSON.stringify(JSON.stringify(saved))});` : "", host ? hostScript(host) : "", script];
  if (patience) parts.push(`document.addEventListener("DOMContentLoaded", () => import("/media-chunk.js").then(({patience}) => Object.assign(patience, ${JSON.stringify(patience)})), {once: true});`);
  return parts.join("\n");
}

/** Functions of the page that look at its canvases. */
function addProbes() {
  const canvas = Object.assign(document.createElement("canvas"), {width: 64, height: 1}), pen = canvas.getContext("2d", {willReadFrequently: true});
  /** The frame that a canvas shows now, by the column of its white bar, and the shade around it. */
  globalThis.frameOf = clip => {
    pen.imageSmoothingEnabled = false;
    pen.clearRect(0, 0, 64, 1);
    pen.drawImage(clip, 0, Math.floor(clip.height / 2), clip.width, 1, 0, 0, 64, 1);
    const shades = Array.from({length: 8}, (_, column) => pen.getImageData(column * 8 + 4, 0, 1, 1).data[0]), bright = Math.max(...shades);
    return {frame: shades.indexOf(bright), isBar: bright > 200, shade: Math.min(...shades)};
  };
  globalThis.clips = (selector = ".card canvas") => [...document.querySelectorAll(selector)];
  globalThis.drawn = selector => globalThis.clips(selector).filter(clip => clip.width > 1 && globalThis.frameOf(clip).isBar);
}

/** One page for all tests of a file, calm again before each of them. `ready` gets it, and `more()` makes further files for its server. */
export function useRounds(ready, more = () => ({})) {
  before(async () => {
    if (skip) return;
    const page = kept.page = await RoundPage.start(more());
    ready({page, tab: page.tab, state: page.state, bytes: name => page.clips.get(name)});
  });
  after(() => kept.page?.stop());
  beforeEach(() => kept.page?.calm());
}
const kept = {page: null};

export class RoundPage extends TakePage {
  /** Opens the tab as a new visit. `hash` names a round, an item or a view, `saved` are the owner's saved lists, and `host` puts a desktop app around the page. */
  async openRounds(rounds, options = {}) {
    const {hash, width, height, isPhone, state, ready, ...more} = {...usual, ...options}, {tab, server} = this;
    await tab.send("Page.navigate", {url: "about:blank"});
    await tab.until("an empty page", () => location.href === "about:blank" && document.readyState === "complete");
    Object.assign(server.state, {rounds, media: [], refused: [], reads: [], views: [], ...state});
    tab.problems.length = 0;
    await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-reduced-motion", value: more.reducedMotion ? "reduce" : ""}, {name: "prefers-color-scheme", value: more.dark ? "dark" : "light"}]});
    await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: isPhone ? 3 : 1, mobile: isPhone});
    await tab.send("Storage.clearDataForOrigin", {origin: server.origin, storageTypes: "local_storage"});
    const {identifier} = await tab.send("Page.addScriptToEvaluateOnNewDocument", {source: `if (location.protocol === "http:") { ${startScript(more)} }`});
    await tab.send("Page.navigate", {url: `${server.origin}/#project=project-one&tab=media${hash}`});
    await tab.until("the page", wanted => document.querySelector(wanted), ready);
    await tab.send("Page.removeScriptToEvaluateOnNewDocument", {identifier});
    await tab.run(addProbes);
  }

  /** Takes that draw a picture of their file. */
  drawing(count, selector = ".card canvas") { return this.tab.until(`${count} drawn takes`, (wanted, where) => globalThis.drawn(where).length >= wanted, count, selector); }

  /** What some canvases show over a time. Each entry is a changed picture: [milliseconds, frame of each one]. */
  watchClips(milliseconds, places, selector = ".card canvas") {
    return this.tab.run(async (time, wanted, where) => {
      const seen = [], start = performance.now();
      while (performance.now() - start < time) {
        const frames = wanted.map(place => globalThis.frameOf(globalThis.clips(where)[place]).frame);
        if (JSON.stringify(frames) !== JSON.stringify(seen.at(-1)?.[1])) seen.push([performance.now() - start, frames]);
        await new Promise(done => requestAnimationFrame(done));
      }
      return seen;
    }, milliseconds, places, selector);
  }

  /** Presses the first shown part that `selector` finds. */
  tap(selector) {
    return this.tab.until(`the part ${selector}`, wanted => {
      const found = [...document.querySelectorAll(wanted)].find(node => node.checkVisibility());
      found?.click();
      return Boolean(found);
    }, selector);
  }

  /** A press of the mouse in the middle of a part. Only a real one may start sound. */
  async hit(selector) {
    const at = await this.tab.until(`the part ${selector}`, wanted => {
      const node = document.querySelector(wanted);
      node?.scrollIntoView({block: "nearest"});
      const {left, top, width, height} = node?.getBoundingClientRect() ?? {};
      return width ? {x: left + width / 2, y: top + height / 2} : null;
    }, selector);
    for (const type of ["mousePressed", "mouseReleased"]) await this.tab.send("Input.dispatchMouseEvent", {type, ...at, button: "left", clickCount: 1});
  }

  async key(key, {code = key, text = key.length === 1 ? key : undefined} = {}) {
    const codes = {Enter: 13, Escape: 27, " ": 32, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40};
    for (const type of ["keyDown", "keyUp"]) await this.tab.send("Input.dispatchKeyEvent", {type, key, code, windowsVirtualKeyCode: codes[key] ?? key.toUpperCase().charCodeAt(0), text: type === "keyDown" ? text : undefined});
  }

  current() { return this.tab.run(() => document.querySelector(".card[aria-current=true], tr[aria-selected=true]")?.dataset.item ?? document.querySelector(".cell-press[aria-pressed=true]")?.dataset.item ?? null); }

  /** The live stream says that something of this class changed. */
  change(projection = "media") {
    this.state.version += 1;
    this.state.change(projection);
  }
}

export {skip};
export {wait} from "./browser.js";
export * as R from "./round-server.js";
