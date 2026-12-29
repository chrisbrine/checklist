/* Test-only: the Agents and the Activity page in a real browser, in the real frame of the app and with its content policy. A small server has made-up projects.
 * It speaks the paths and replies of docs/server/shared-workspace-pages.md. The files under test import it, and run on its own it checks itself. */
import assert from "node:assert/strict";
import {readFileSync, readdirSync} from "node:fs";
import http from "node:http";
import {after, before, test} from "node:test";
import {fileURLToPath} from "node:url";
import {projectSelector} from "./routes.js";
import {Tab, findBrowser} from "./testing/browser.js";

const app = fileURLToPath(new URL(".", import.meta.url)), browser = findBrowser(), pageRows = 50;
const policy = "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'";
/** Why the tests cannot run here. */
export const skip = browser ? false : "no Chromium: set CHECKLIST_BROWSER";

export const minutesAgo = minutes => new Date(Date.now() - minutes * 60_000).toISOString();
export const projects = [["alpha", "Harbor lights"], ["beta", "Paper lanterns"], ["gamma", "Quiet orchard"]].map(([id, name]) => ({id, name, selector: projectSelector(id)}));
export const work = (key, title, more = {}) => ({kind: "ticket", project_id: "alpha", id: `ticket-${key}`, key, title, state: "active", role: "implementer", since: minutesAgo(42), ...more});
export const agent = (id, more = {}) => ({id, project_id: "alpha", machine_id: "mill", label: `Session ${id}`, provider: "claude", lifecycle: "current", role: "worker", observation: "observed", activity: "active",
  last_contact: minutesAgo(5), stated_role: null, work: [], ...more});
export const computer = (id, label, sessions, more = {}) => ({id, project_id: "alpha", label, name_source: "reported", session_count: String(sessions.length), sessions, ...more});
export const received = (id, more = {}) => ({id, project_id: "alpha", session_id: "one", task_id: null, message_id: `message-${id}`, sender: "Orchestrator", origin: "agent", kind: "note", created_at: minutesAgo(12),
  text_preview: `The text of note ${id}.`, truncated: false, delivery_state: "queued", acknowledged_at: null, ...more});
export const event = (id, kind, minutes, more = {}) => ({id, project_id: "alpha", kind, created_at: minutesAgo(minutes), data: {}, ...more});

/** What runs in the page: the frame of the app with one of the two pages, and ports that write down what they are asked. */
async function startPage() {
  const load = names => Promise.all(names.map(name => import(`/${name}.js`)));
  const [{AgentsPage}, {ActivityPage}, {ProjectionCache}, {Reader}, layout, {glyph}, {OwnerWrites, composer}, {AccessRequired}] = await load(["workspace-agents", "workspace-activity", "cache", "loader", "layout", "glyphs", "write-view", "read"]);
  // The app empties everything when a read says that the browser session ended.
  const run = (lane, read) => lane.run(read).catch(error => { if (error instanceof AccessRequired) window.signedOut += 1; throw error; });
  const {surface, place, hasWork, scale, projects} = JSON.parse(decodeURIComponent(location.hash.slice(1))), {ui} = layout;
  const core = new Proxy({}, {get: (_none, name) => (name.startsWith("decode") ? body => JSON.stringify(JSON.parse(body).data) : undefined)});
  const app = {state: {surface, project: null, projects}, reader: new Reader(new ProjectionCache("bench"), core), session: {csrfToken: null}, run, notify: text => { window.said.push(text); layout.announce(text); },
    projectName: id => app.state.projects.find(project => project.id === id)?.name ?? "", onFailed: error => window.failures.push(error.constructor.name)};
  Object.assign(window, {said: [], asked: [], failures: [], signedOut: 0, app});
  const port = name => (...args) => { window.asked.push([name, ...args]); }, writes = new OwnerWrites(app);
  const form = ({id}) => composer({key: `message:${id}`, label: "Message to this agent", action: "Send message", writes, render: () => window.page.panel.draw(), send: async text => { window.asked.push(["send", id, text]); writes.form(`message:${id}`).draft = {}; }});
  const links = {openTicket: port("ticket"), openTriage: port("triage"), openWork: port("work"), openProject: port("project")};
  const ports = {desktop: {...links, sendNote: port("note"), changeComputer: port("computer")}, browser: {...links, composer: form}, none: {}}[place];
  window.page = surface === "agents" ? new AgentsPage(app, ports, {hasWork}) : new ActivityPage(app, ports);
  document.documentElement.style.setProperty("--text-scale", String(scale));
  layout.renderRail(app.state, () => {});
  layout.renderTabs({surface, reviews: new Map()}, () => {});
  ui.navToggle.prepend(glyph("menu"));
  ui.refresh.prepend(glyph("refresh"));
  document.querySelector(".brand").prepend(glyph("check"));
  ui.refresh.disabled = false;
  ui.mainHeading.textContent = surface === "agents" ? "Agents" : "Ticket activity";
  layout.setStatus("");
  layout.setPager({});
  ui.back.addEventListener("click", () => window.page.close());
  window.live = () => window.page.load("passive").then(() => "current", error => error.constructor.name);
  await window.page.enter();
  window.isReady = true;
}

/**
 * The state of a server that answers at once. `refuse(path)` gives a status, and while `held` is a list each read waits in it as a function that answers. Its `decide()` fixes
 * the answer before it is sent. `countsEnded` counts ended sessions with the quiet ones, as the server without the work view does.
 */
export const calm = () => ({computers: [], sessions: [], received: [], texts: {}, events: [], reads: [], version: 1, held: null, refuse: () => null, countsEnded: false, snapshots: new Map(), names: 0});

function pageOf(rows, url, state, size = pageRows) {
  const [version, start = "0"] = (url.searchParams.get("cursor") ?? "").split("-"), from = Number(start), more = from + size < rows.length;
  if (version && version !== `v${state.version}`) return null;
  return {schema_version: 1, project_id: null, parent_id: null, rows: rows.slice(from, from + size), has_more: more, next_cursor: more ? `v${state.version}-${from + size}` : null};
}

/** A timeline keeps the events that it began with, and no name is used twice: an old cursor never fits a newer one. */
function activityOf(url, state) {
  const [known, start = "0"] = (url.searchParams.get("cursor") ?? "").split("-"), from = Number(start), text = (url.searchParams.get("text") ?? "").toLowerCase();
  const matches = ({kind, data}) => [kind, kind.replaceAll("_", " "), data.reason ?? ""].some(part => part.toLowerCase().includes(text));
  const name = known || `s${state.names += 1}`, rows = known ? state.snapshots.get(name) : state.events.filter(row => isIn(url, row) && matches(row));
  if (!rows) return null;
  state.snapshots.set(name, rows);
  const at = offset => (offset >= 0 && offset < rows.length ? `${name}-${offset}` : null), next = at(from + pageRows);
  return {workspace_version: 1, surface: "activity", rows: rows.slice(from, from + pageRows), total: String(rows.length), has_more: next !== null, next_cursor: next, previous_cursor: from ? at(from - pageRows) : null};
}

const isIn = (url, row) => (url.searchParams.has("project_id") ? projectSelector(row.project_id) === url.searchParams.get("project_id") : true);
const seen = (agents, isQuiet) => agents?.filter(one => isQuiet || one.activity !== "quiet");

function answer(url, state) {
  const {pathname, searchParams: asked} = url, isQuiet = asked.get("include_quiet") === "true", isWork = asked.get("view") === "work";
  if (pathname === "/v1/workspace/activity") return activityOf(url, state);
  if (pathname === "/v1/agents/roster") {
    const endedOf = ({id, project_id: project}) => (state.countsEnded && isQuiet && !isWork ? state.sessions.filter(row => row.machine_id === id && row.project_id === project && row.lifecycle !== "current").length : 0);
    const rows = state.computers.filter(row => isIn(url, row)).map(row => ({...row, sessions: seen(row.sessions, isQuiet), session_count: String(Number(row.session_count) - row.sessions.length + seen(row.sessions, isQuiet).length + endedOf(row))}));
    return pageOf(rows.filter(row => Number(row.session_count)).map(({sessions, name_source, ...row}) => (isWork ? {...row, sessions, name_source} : row)), url, state, state.pageRows);
  }
  if (pathname === "/v1/agents") return pageOf(state.sessions.filter(row => isIn(url, row) && (row.machine_id ?? "unknown") === asked.get("machine_id") && (asked.get("include_ended") || row.lifecycle === "current")), url, state);
  const session = decodeURIComponent(pathname.split("/")[3]);
  return pageOf(state.received.filter(row => isIn(url, row) && row.session_id === session), url, state);
}

/** What the server says now, as a function that sends it. */
function decided(request, response, state) {
  const url = new URL(request.url, "http://bench"), send = (status, body, type = "application/json") => () => response.writeHead(status, {"content-type": type, "cache-control": "no-store"}).end(body);
  const status = state.refuse(request.url), message = url.searchParams.get("message_id");
  if (status === 403) return send(403, '{"error":{"code":"CAPABILITY_FORBIDDEN"}}');
  if (status) return send(status, '{"error":{"code":"NOT_FOUND"}}');
  if (message) return send(200, state.texts[message] ?? "", "text/plain; charset=utf-8");
  const data = answer(url, state);
  return data ? send(200, JSON.stringify({data})) : send(409, '{"error":{"code":"CURSOR_RESET"}}');
}

function serve(state) {
  const files = new Map(readdirSync(app).filter(name => /^[a-z0-9_-]+\.(js|css)$/.test(name)).map(name => [`/${name}`, name.endsWith(".js") ? "text/javascript" : "text/css"]));
  const links = '<link rel="stylesheet" href="workspace-agents.css"><link rel="stylesheet" href="workspace-activity.css"><script type="module" src="bench.js"></script>';
  const index = readFileSync(`${app}index.html`, "utf8").replace('<script type="module" src="main.js"></script>', links);
  const server = http.createServer((request, response) => {
    const {url} = request, start = (type, body) => response.writeHead(200, {"content-type": type, "content-security-policy": policy, "cache-control": "no-store"}).end(body);
    if (url === "/") return start("text/html", index);
    if (url === "/bench.js") return start("text/javascript", `(${startPage})();`);
    if (files.has(url)) return start(files.get(url), readFileSync(app + url.slice(1)));
    if (!url.startsWith("/v1/")) return response.writeHead(404).end();
    state.reads.push(url);
    if (!state.held) return decided(request, response, state)();
    let sent = null;
    const decide = () => { sent ??= decided(request, response, state); };
    return state.held.push(Object.assign(() => { decide(); sent(); }, {url, decide}));
  });
  return new Promise(done => { server.listen(0, "127.0.0.1", () => done(server)); });
}

const usual = {width: 1440, height: 900, isDark: false, isPhone: false, place: "desktop", hasWork: true, scale: 1};

/** One browser for all tests of a file. `ready` gets it with its tab and the state of its server. */
export function useBench(ready) {
  let bench;
  before(async () => {
    if (skip) return;
    bench = await Bench.start();
    ready({bench, tab: bench.tab, state: bench.state});
  });
  after(() => bench?.stop());
}

export class Bench {
  static async start() {
    const bench = new Bench();
    bench.state = calm();
    bench.server = await serve(bench.state);
    bench.tab = await Tab.open(browser);
    return bench;
  }

  async stop() {
    await this.tab.close();
    this.server.closeAllConnections();
    this.server.close();
  }

  /** Opens one of the pages as a new visit. `scale` is the text size of the desktop app. */
  async open(surface, given = {}, how = {}) {
    const {width, height, isDark, isPhone, place, hasWork, scale} = {...usual, ...how}, {tab, state} = this, config = encodeURIComponent(JSON.stringify({surface, place, hasWork, scale, projects}));
    await tab.send("Page.navigate", {url: "about:blank"});
    await tab.until("an empty page", () => location.href === "about:blank" && document.readyState === "complete");
    Object.assign(state, calm(), given);
    tab.problems.length = 0;
    await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: isDark ? "dark" : "light"}]});
    await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: isPhone ? 2 : 1, mobile: isPhone});
    await tab.send("Emulation.setTouchEmulationEnabled", {enabled: isPhone, maxTouchPoints: isPhone ? 5 : 1});
    await tab.send("Page.navigate", {url: `http://127.0.0.1:${this.server.address().port}/#${config}`});
    await tab.until("the page", () => window.isReady);
  }

  /** Presses the shown part with this key, as a mouse does. */
  press(key) {
    return this.tab.until(`the part ${key}`, wanted => {
      const node = [...document.querySelectorAll("[data-key]")].find(one => one.dataset.key === wanted && one.checkVisibility());
      node?.focus({preventScroll: true});
      node?.click();
      return Boolean(node);
    }, key);
  }

  /** Presses the shown button with these words, whatever its key is. */
  pressWords(words, within = "body") {
    return this.tab.until(`the button “${words}”`, (wanted, place) => {
      const node = [...document.querySelectorAll(`${place} button`)].find(one => one.checkVisibility() && one.innerText.trim() === wanted);
      node?.click();
      return Boolean(node);
    }, words, within);
  }

  /** Waits until so many reads are held. */
  async holds(count) { while (this.state.held.length < count) await new Promise(done => setTimeout(done, 5)); }

  /** The server decides the held reads whose path has `part` now, and sends them later. */
  decide(part) { for (const read of this.state.held) if (read.url.includes(part)) read.decide(); }

  /** Answers the held reads whose path has `part`, and those that come later no more wait after `isLast`. */
  release(part = "", isLast = false) {
    const {held} = this.state, chosen = held.filter(({url}) => url.includes(part));
    this.state.held = isLast ? null : held.filter(read => !chosen.includes(read));
    for (const answer of chosen) answer();
  }

  async key(key) {
    const codes = {Enter: 13, Escape: 27, " ": 32, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Tab: 9}, text = {Enter: "\r", " ": " "}[key] ?? (key.length === 1 ? key : undefined);
    for (const type of ["keyDown", "keyUp"]) await this.tab.send("Input.dispatchKeyEvent", {type, key, code: key, windowsVirtualKeyCode: codes[key] ?? key.toUpperCase().charCodeAt(0), text: type === "keyDown" ? text : undefined});
  }

  /** A live change arrived, and the page read what it shows. */
  live() { return this.tab.run(() => window.live()); }
  text(selector) { return this.tab.run(wanted => [...document.querySelectorAll(wanted)].filter(node => node.checkVisibility()).map(node => node.innerText.replace(/\s+/g, " ").trim()), selector); }
  focused() { return this.tab.run(() => document.activeElement.closest("[data-key]")?.dataset.key ?? document.activeElement.id); }
  asked() { return this.tab.run(() => window.asked); }
}

if (import.meta.main) {
  let bench;
  useBench(given => { bench = given.bench; });
  for (const surface of ["agents", "activity"]) {
    test(`the ${surface} page starts under the content policy of the site and says that it is empty`, {skip}, async () => {
      await bench.open(surface);
      assert.equal((await bench.text("#list .empty")).length, 1);
      assert.deepEqual(bench.tab.problems, []);
    });
  }
}
