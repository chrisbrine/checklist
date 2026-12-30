/* Test-only driver for a local Chromium over its debugging socket. It never opens a window and plays no sound. */
import {spawn} from "node:child_process";
import {existsSync, mkdtempSync, readdirSync, rmSync} from "node:fs";
import {homedir, tmpdir} from "node:os";
import {join} from "node:path";
import {acquireBrowser} from "./browser-pool.js";

/** CHECKLIST_BROWSER, or the newest full Chromium that Playwright keeps in the home folder. */
export function findBrowser() {
  if (process.env.CHECKLIST_BROWSER) return process.env.CHECKLIST_BROWSER;
  const root = join(homedir(), ".cache", "ms-playwright");
  if (!existsSync(root)) return null;
  const versions = readdirSync(root).filter(name => /^chromium-\d+$/.test(name)).sort((a, b) => Number(b.slice(9)) - Number(a.slice(9)));
  return versions.flatMap(name => ["chrome-linux64", "chrome-linux"].map(folder => join(root, name, folder, "chrome"))).find(existsSync) ?? null;
}

export const wait = milliseconds => new Promise(done => setTimeout(done, milliseconds));

class BrowserControl {
  #replies = new Map();
  #next = 0;

  static async connect(wsUrl) {
    const control = new BrowserControl();
    control.socket = new WebSocket(wsUrl);
    await new Promise((done, fail) => {
      control.socket.onopen = done;
      control.socket.onerror = () => fail(new Error("Could not connect to shared browser"));
    });
    control.socket.onmessage = ({data}) => {
      const {id, result, error} = JSON.parse(data);
      if (id) control.#replies.get(id)?.({result, error});
    };
    return control;
  }

  async send(method, params = {}) {
    const id = this.#next += 1;
    const reply = new Promise(done => { this.#replies.set(id, done); });
    this.socket.send(JSON.stringify({id, method, params}));
    const {result, error} = await reply;
    this.#replies.delete(id);
    if (error) throw new Error(`${method}: ${error.message}`);
    return result;
  }

  async close() {
    if (!this.socket || this.socket.readyState >= WebSocket.CLOSING) return;
    const closed = new Promise(done => { this.socket.addEventListener("close", done, {once: true}); });
    this.socket.close();
    await Promise.race([closed, wait(1_000)]);
  }
}

/** One tab of a private browser context. `run(function, ...args)` runs in the page and returns its JSON value. */
export class Tab {
  #replies = new Map();
  #next = 0;
  #control = null;
  #browserContextId = null;
  #targetId = null;
  #releaseLease = null;
  /** Exceptions and refusals of the content policy. */
  problems = [];

  static async open(browser, {width = 1280, height = 900} = {}) {
    const lease = await acquireBrowser(browser);
    if (lease) {
      try {
        return await Tab.#openPooled(lease, {width, height});
      } catch {
        lease.release();
        // Fall back to a standalone browser if the pooled Chromium died mid-request.
      }
    }
    return Tab.#openStandalone(browser, {width, height});
  }

  static async #openPooled({wsUrl, release}, {width, height}) {
    const tab = new Tab();
    tab.#releaseLease = release;
    const control = await BrowserControl.connect(wsUrl);
    try {
      const {browserContextId} = await control.send("Target.createBrowserContext", {disposeOnDetach: true});
      tab.#control = control;
      tab.#browserContextId = browserContextId;
      const {targetId} = await control.send("Target.createTarget", {
        url: "about:blank",
        browserContextId,
        width,
        height,
        newWindow: true,
        background: true,
      });
      tab.#targetId = targetId;
      const host = new URL(wsUrl).host;
      await tab.#connect(`ws://${host}/devtools/page/${targetId}`);
      for (const area of ["Runtime", "Log", "Page"]) await tab.send(`${area}.enable`);
      await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: false});
      return tab;
    } catch (error) {
      await tab.close();
      throw error;
    }
  }

  static async #openStandalone(browser, {width, height}) {
    const tab = new Tab();
    tab.folder = mkdtempSync(join(tmpdir(), "checklist-browser-"));
    tab.child = spawn(browser, ["--headless", "--no-sandbox", "--mute-audio", "--remote-debugging-port=0", `--user-data-dir=${tab.folder}`,
      `--window-size=${width},${height}`, "about:blank"], {stdio: ["ignore", "ignore", "pipe"]});
    const address = await new Promise((done, fail) => {
      tab.child.on("exit", () => fail(new Error("The browser did not start")));
      tab.child.stderr.on("data", text => { const found = /ws:\S+/.exec(text); if (found) done(new URL(found[0]).host); });
    });
    const pages = await (await fetch(`http://${address}/json`)).json();
    await tab.#connect(pages.find(page => page.type === "page").webSocketDebuggerUrl);
    for (const area of ["Runtime", "Log", "Page"]) await tab.send(`${area}.enable`);
    await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: false});
    return tab;
  }

  async #connect(url) {
    this.socket = new WebSocket(url);
    await new Promise((done, fail) => {
      this.socket.onopen = done;
      this.socket.onerror = () => fail(new Error("The tab socket did not open"));
    });
    this.socket.onmessage = ({data}) => {
      const {id, result, error, method, params} = JSON.parse(data);
      if (id) this.#replies.get(id)?.({result, error});
      else if (method === "Runtime.exceptionThrown") this.problems.push(params.exceptionDetails.exception?.description ?? params.exceptionDetails.text);
      else if (method === "Log.entryAdded" && params.entry.source === "security") this.problems.push(params.entry.text);
    };
  }

  async send(method, params = {}) {
    let payload = params;
    if (method === "Target.createTarget" && this.#browserContextId && payload.browserContextId === undefined) {
      payload = {...payload, browserContextId: this.#browserContextId};
    }
    const id = this.#next += 1, reply = new Promise(done => { this.#replies.set(id, done); });
    this.socket.send(JSON.stringify({id, method, params: payload}));
    const {result, error} = await reply;
    this.#replies.delete(id);
    if (error) throw new Error(`${method}: ${error.message}`);
    return result;
  }

  async run(work, ...args) {
    const {result, exceptionDetails} = await this.send("Runtime.evaluate", {expression: `(${work})(...${JSON.stringify(args)})`, awaitPromise: true, returnByValue: true});
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    return result.value;
  }

  async until(what, work, ...args) {
    for (let tries = 0; tries < 400; tries += 1) {
      const value = await this.run(work, ...args);
      if (value) return value;
      await wait(20);
    }
    throw new Error(`Timed out waiting for ${what}. The page says: ${await this.run(() => document.body.innerText)}`);
  }

  /** The painted pixels of the page as PNG. */
  async picture(clip) { return Buffer.from((await this.send("Page.captureScreenshot", {format: "png", ...(clip ? {clip: {...clip, scale: 1}} : {})})).data, "base64"); }

  async close() {
    if (this.socket && this.socket.readyState < WebSocket.CLOSING) {
      const closed = new Promise(done => { this.socket.addEventListener("close", done, {once: true}); });
      try { this.socket.close(); } catch {}
      await Promise.race([closed, wait(1_000)]);
    }
    if (this.#control) {
      const control = this.#control;
      const targetId = this.#targetId;
      const browserContextId = this.#browserContextId;
      this.#control = null;
      this.#targetId = null;
      this.#browserContextId = null;
      try {
        if (targetId) await Promise.race([control.send("Target.closeTarget", {targetId}), wait(1_000)]);
      } catch {}
      try {
        if (browserContextId) await Promise.race([control.send("Target.disposeBrowserContext", {browserContextId}), wait(1_000)]);
      } catch {}
      await control.close();
      if (this.#releaseLease) { const rel = this.#releaseLease; this.#releaseLease = null; rel(); }
      return;
    }
    if (this.#releaseLease) { const rel = this.#releaseLease; this.#releaseLease = null; rel(); }
    if (!this.child) return;
    const gone = new Promise(done => this.child.on("exit", done));
    this.child.removeAllListeners("exit").on("exit", () => {});
    this.child.kill();
    await Promise.race([gone, new Promise(done => this.child.once("exit", done)), wait(3_000)]);
    rmSync(this.folder, {recursive: true, force: true, maxRetries: 5});
  }
}
