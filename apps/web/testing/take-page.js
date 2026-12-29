/* Test-only: the Media review page in a real browser. A white bar in the clips names the frame that is drawn. */
import {Tab, findBrowser} from "./browser.js";
import {calm, encoder, makeClips, servePage} from "./take-server.js";
import {packageDirectory} from "./web-core.js";

const browser = findBrowser(), folder = packageDirectory();
/** Why the tests cannot run here. */
export const skip = !browser ? "no Chromium: set CHECKLIST_BROWSER" : !encoder() ? "no ffmpeg with libx264" : !folder ? "run apps/web/build.sh first" : false;
export const earlier = {name: "earlier.mp4", reference: {place: 3, label: "Earlier take"}};
export const review = {frame_rate: 8, suggestion: null};

export class TakePage {
  /** `more` are further clips by name. */
  static async start(more = {}) {
    const page = new this();
    page.clips = makeClips();
    for (const [name, bytes] of Object.entries(more)) page.clips.set(name, bytes);
    page.server = await servePage(folder, page.clips);
    page.state = page.server.state;
    page.tab = await Tab.open(browser);
    return page;
  }

  async stop() {
    await this.beside?.close();
    await this.tab.close();
    this.server.close();
  }

  calm() { Object.assign(this.state, calm()); }

  /** Opens Media review as a new visit. `patience` replaces waiting times of the page, and `script` runs before it. */
  async open(rows, {width = 1280, height = 900, isPhone = false, reducedMotion = false, patience = null, script = ""} = {}) {
    const {tab, state, server} = this;
    // The old page goes first. It would load what a larger window shows of it.
    await tab.send("Page.navigate", {url: "about:blank"});
    await tab.until("an empty page", () => location.href === "about:blank" && document.readyState === "complete");
    Object.assign(state, {rows, media: [], refused: []});
    tab.problems.length = 0;
    await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-reduced-motion", value: reducedMotion ? "reduce" : ""}]});
    await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: isPhone ? 3 : 1, mobile: isPhone});
    const source = `if (location.protocol === "http:") { ${script}; document.addEventListener("DOMContentLoaded", () => import("/media-chunk.js").then(({patience}) => Object.assign(patience, ${JSON.stringify(patience ?? {})})), {once: true}); }`;
    const {identifier} = await tab.send("Page.addScriptToEvaluateOnNewDocument", {source});
    await tab.send("Page.navigate", {url: `${server.origin}/#project=project-one&tab=media`});
    await tab.until("the page", () => document.querySelector(".take-card, #list .note, #list .warning"));
    await tab.send("Page.removeScriptToEvaluateOnNewDocument", {identifier});
    await tab.run(() => {
      const canvas = Object.assign(document.createElement("canvas"), {width: 64, height: 1}), pen = canvas.getContext("2d", {willReadFrequently: true});
      /** The frame that a clip shows now, by the column of its white bar, and the shade around it. */
      globalThis.frameOf = video => {
        pen.drawImage(video, 0, 256, 512, 1, 0, 0, 64, 1);
        const shades = Array.from({length: 8}, (_, column) => pen.getImageData(column * 8 + 4, 0, 1, 1).data[0]), bright = Math.max(...shades);
        return {frame: shades.indexOf(bright), isBar: bright > 200, shade: Math.min(...shades)};
      };
      globalThis.videos = () => [...document.querySelectorAll(".take-card video")];
    });
  }

  /** What some clips of the page show over a time. Each entry is a changed picture: [milliseconds, frame of each clip]. */
  watch(milliseconds, places) {
    return this.tab.run(async (time, wanted) => {
      const clips = wanted.map(place => globalThis.videos()[place]), seen = [], start = performance.now();
      while (performance.now() - start < time) {
        const frames = clips.map(clip => globalThis.frameOf(clip).frame);
        if (JSON.stringify(frames) !== JSON.stringify(seen.at(-1)?.[1])) seen.push([Math.round(performance.now() - start), frames]);
        await new Promise(done => requestAnimationFrame(done));
      }
      return seen;
    }, milliseconds, places);
  }

  /** A second browser beside the page, with two plain clips of the same kind and nothing of the page. */
  async #plain() {
    const tab = await Tab.open(browser);
    await tab.run(async source => {
      const clips = [0, 1].map(() => Object.assign(document.createElement("video"), {src: source, muted: true, loop: true, width: 512}));
      document.body.append(...clips);
      await Promise.all(clips.map(clip => clip.play()));
    }, `data:video/mp4;base64,${this.clips.get("take.mp4").toString("base64")}`);
    return tab;
  }

  /**
   * A look against the clock. Meanwhile the second browser measures how well the host keeps up: the longest pause of its timer, dropped pictures,
   * and how far a clip falls behind in one round. A hiccup of the host passes, but a fault of the page stays. So a failed look is repeated, and
   * the test fails when three looks failed while the second browser lost less than one picture of 125 ms. Otherwise a look says nothing. After
   * eight looks the test is skipped with the numbers, and `every-test.js` fails.
   */
  async judged(t, look) {
    this.beside ??= await this.#plain();
    const strains = [];
    for (let tries = 0, faults = 0; tries < 8; tries += 1) {
      await this.beside.run(() => {
        const strain = globalThis.strain = {pause: 0, dropped: 0, behind: 0, isOver: false}, dropped = clip => clip.getVideoPlaybackQuality().droppedVideoFrames;
        const start = () => [...document.querySelectorAll("video")].map(clip => ({clip, at: clip.currentTime, last: clip.currentTime, time: performance.now(), before: dropped(clip)}));
        let last = performance.now(), rounds = start();
        const step = () => {
          if (strain.isOver) return;
          const now = performance.now();
          strain.pause = Math.max(strain.pause, now - last);
          last = now;
          rounds = rounds.map((round, place) => {
            const {clip, at, time, before} = round, last = clip.currentTime;
            strain.dropped = Math.max(strain.dropped, dropped(clip) - before);
            if (last < round.last) return start()[place]; // Its next round.
            strain.behind = Math.max(strain.behind, (now - time) / 1000 - (last - at));
            return {...round, last};
          });
          setTimeout(step, 10);
        };
        step();
      });
      let fault = null;
      try { await look(); } catch (error) { fault = error; }
      const {pause, dropped, behind} = await this.beside.run(() => { globalThis.strain.isOver = true; return globalThis.strain; });
      if (!fault) return true;
      const numbers = `${Math.round(pause)} ms without a look, ${dropped} pictures dropped, ${behind.toFixed(2)} s behind`;
      if (pause < 125 && dropped < 2 && behind < 0.125 && (faults += 1) === 3) {
        throw new Error(`${fault.message}\nThe third look that failed while the host kept up: ${numbers} in a second browser.`, {cause: fault});
      }
      strains.push(`${numbers}: ${fault.message.split("\n")[0]}`);
    }
    t.skip(`The host was too busy to judge this against the clock. ${strains.join(" | ")}`);
    return false;
  }

  playing(count) {
    return this.tab.until(`${count} playing takes`, wanted => globalThis.videos().filter(video => !video.paused && video.currentTime > 0).length === wanted, count);
  }

  texts(selector) { return this.tab.run(wanted => [...document.querySelectorAll(wanted)].map(node => node.textContent), selector); }

  press(selector, text) {
    return this.tab.until(`the button “${text}”`, (wanted, words) => {
      const found = [...document.querySelectorAll(wanted)].find(node => node.textContent === words && !node.hidden);
      found?.click();
      return Boolean(found);
    }, selector, text);
  }

  scroll(part) {
    return this.tab.run(share => { const pane = document.getElementById("main"); pane.scrollTop = pane.scrollHeight * share; }, part);
  }
}
