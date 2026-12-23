/* Test-only driver for a local Chromium over its debugging socket. It never opens a window and plays no sound. */
import {spawn} from "node:child_process";
import {existsSync, mkdtempSync, readdirSync, rmSync} from "node:fs";
import {homedir, tmpdir} from "node:os";
import {join} from "node:path";

/** CHECKLIST_BROWSER, or the newest full Chromium that Playwright keeps in the home folder. */
export function findBrowser() {
  if (process.env.CHECKLIST_BROWSER) return process.env.CHECKLIST_BROWSER;
  const root = join(homedir(), ".cache", "ms-playwright");
  if (!existsSync(root)) return null;
  const versions = readdirSync(root).filter(name => /^chromium-\d+$/.test(name)).sort((a, b) => Number(b.slice(9)) - Number(a.slice(9)));
  return versions.flatMap(name => ["chrome-linux64", "chrome-linux"].map(folder => join(root, name, folder, "chrome"))).find(existsSync) ?? null;
}

export const wait = milliseconds => new Promise(done => setTimeout(done, milliseconds));

/** One tab of a private browser. `run(function, ...args)` runs in the page and returns its JSON value. */
export class Tab {
  #replies = new Map();
  #next = 0;
  /** Exceptions and refusals of the content policy. */
  problems = [];

  static async open(browser, {width = 1280, height = 900} = {}) {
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
    await new Promise(done => { this.socket.onopen = done; });
    this.socket.onmessage = ({data}) => {
      const {id, result, error, method, params} = JSON.parse(data);
      if (id) this.#replies.get(id)?.({result, error});
      else if (method === "Runtime.exceptionThrown") this.problems.push(params.exceptionDetails.exception?.description ?? params.exceptionDetails.text);
      else if (method === "Log.entryAdded" && params.entry.source === "security") this.problems.push(params.entry.text);
    };
  }

  async send(method, params = {}) {
    const id = this.#next += 1, reply = new Promise(done => { this.#replies.set(id, done); });
    this.socket.send(JSON.stringify({id, method, params}));
    const {result, error} = await reply;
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
    const gone = new Promise(done => this.child.on("exit", done));
    this.child.removeAllListeners("exit").on("exit", () => {});
    this.child.kill();
    await Promise.race([gone, new Promise(done => this.child.once("exit", done)), wait(3_000)]);
    rmSync(this.folder, {recursive: true, force: true, maxRetries: 5});
  }
}
