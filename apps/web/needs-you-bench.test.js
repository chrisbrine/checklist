/* Test-only: the Needs You page in a real browser, in the frame of the app, with its content policy and the real Wasm core. A small server speaks the paths of
 * docs/server/shared-needs-you.md with made-up requests. The files under test import it, and run on its own it checks itself. */
import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFileSync, readdirSync} from "node:fs";
import http from "node:http";
import {join} from "node:path";
import {after, before, test} from "node:test";
import {fileURLToPath} from "node:url";
import {deflateSync} from "node:zlib";
import {projectSelector} from "./routes.js";
import {Tab, findBrowser} from "./testing/browser.js";
import {packageDirectory} from "./testing/web-core.js";
import {Bench as FrameBench, minutesAgo} from "./workspace-agents-bench.test.js";

const app = fileURLToPath(new URL(".", import.meta.url)), browser = findBrowser(), packed = packageDirectory(), pageRows = 50;
const policy = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; connect-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'";
/** Why the tests cannot run here. */
export const skip = !browser ? "no Chromium: set CHECKLIST_BROWSER" : packed ? false : "run apps/web/build.sh first";
export const everyGrant = ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"];
export {minutesAgo};
export const digest = text => createHash("sha256").update(text).digest("hex");

export const field = (id, label, kind, more = {}) => ({id, label, kind, required: true, multiple: false, allow_custom: false, options: [], explains_file: false, ...more});
export const choice = (id, label, words, more = {}) => field(id, label, "choice", {options: words.map((word, at) => ({id: `opt-${id}-${at}`, label: word})), ...more});
export const file = (name, more = {}) => ({attachment_id: `att-${name}`, task_id: "tick-1", name, version: "8841", sha256: digest(name), size: "24300", media_type: name.endsWith(".png") ? "image/png" : "application/pdf", kept: true, form_revision: null, recorded_at: null, ...more});
export const receiver = (place, name, state) => ({place: String(place), name, state});
export const answer = (id, values, more = {}) => ({id, origin: "owner_verified", form_revision: "731", created_at: minutesAgo(1500), action: "answered", complete: true, explanation: null, form: "kept", recipients: [], recipient_total: "0",
  values: values.map(value => ({text: null, choice_ids: [], files: [], result: null, custom_text: null, ...value})), ...more});

/** One request as the server keeps it. `more` changes the detail, `summary` its row. */
export function request(id, title, fields, {summary = {}, ...more} = {}) {
  const row = {id: `req-${id}`, project_id: "alpha", task_id: "tick-1", revision: "907", form_revision: "731", kind: "request", target_id: null, round_id: null, title, status: "open", blocking: false,
    created_at: minutesAgo(10), purpose: "question", task_key: "EX-21", requester: "Painter", withheld: [], ...summary};
  const change = [row.status === "snoozed" ? "unsnooze" : "snooze", "cancel"], open = row.status === "open" || row.status === "snoozed";
  const actions = !open || more.protected ? [] : row.task_id ? ["answer", "partial", "clarification", "cannot_do", ...change] : change;
  return {summary: row, description: "", fields, answers: [], target: null, form_identity: digest(JSON.stringify(fields)), protected: false, actions, withheld: [], task_title: row.task_id ? "Release checklist" : null, command: null, files: [],
    file_totals: {submitted: "0", earlier_request: "0", earlier_review: "0"}, forms: [], answer_total: "0", every: [], lists: {}, receivers: {}, ...more};
}

/** What runs in the page: the frame of the app with the page in it, and ports that write down what they are asked. */
async function startPage(bundled) {
  const modules = bundled ? (await import("/workspace-boot.js")).$m : {};
  const load = names => Promise.all(names.map(name => modules[name + ".js"] ?? import(`/${name}.js`)));
  const [{NeedsYouPage}, {ProjectionCache}, {Reader}, layout, {glyph}, {OwnerWrites}, core] = await load(["needs-you", "cache", "loader", "layout", "glyphs", "write-view", "checklist_web_core"]);
  const {scale, projects, start, hostCan, place, isSlow} = JSON.parse(decodeURIComponent(location.hash.slice(1))), {ui} = layout;
  await core.default({module_or_path: "/checklist_web_core_bg.wasm"});
  Object.assign(window, {said: [], asked: [], failures: [], replies: []});
  if (isSlow) { const later = window.setTimeout; window.setTimeout = (work, time) => later(work, time === 15_000 ? 400 : time); }
  if (hostCan) window.__checklistHost = {version: 1, capabilities: hostCan, place, request(kind, fields) {
    const id = window.asked.push([kind, fields]), message = new XMLHttpRequest();
    message.open("POST", "/host", false); // The app has the message before this returns, as a native message handler does.
    message.send(JSON.stringify({id, kind, fields}));
    return new Promise((done, fail) => { window.replies[id] = reply => (reply ? done(reply) : fail(new Error("refused"))); });
  }};
  const app = {core, state: {surface: "inbox", project: null, projects}, reader: new Reader(new ProjectionCache("bench"), core), session: {csrfToken: `${"D".repeat(42)}A`, active: true}, run: (lane, read) => lane.run(read),
    notify: text => { window.said.push(text); layout.announce(text); }, projectName: id => app.state.projects.find(project => project.id === id)?.name ?? "", media: id => ({selector: app.state.projects.find(project => project.id === id)?.selector ?? null}), onFailed: error => window.failures.push(error.constructor.name)};
  app.writes = new OwnerWrites(app);
  window.app = app;
  window.page = new NeedsYouPage(app, {openTicket: (...ticket) => window.asked.push(["ticket", ...ticket])});
  document.documentElement.style.setProperty("--text-scale", String(scale));
  layout.renderRail(app.state, () => {});
  layout.renderTabs({surface: "inbox", reviews: new Map()}, () => {});
  ui.navToggle.prepend(glyph("menu"));
  ui.refresh.prepend(glyph("refresh"));
  document.querySelector(".brand").prepend(glyph("check"));
  ui.refresh.disabled = false;
  ui.mainHeading.textContent = "Needs You";
  layout.setStatus("");
  ui.back.addEventListener("click", () => window.page.close());
  window.live = () => window.page.load("passive").then(() => "current", error => error.constructor.name);
  await window.page.enter(start);
  window.isReady = true;
}

export const projects = [["alpha", "Example"], ["beta", "Harbor"]].map(([id, name]) => ({id, name, selector: projectSelector(id), tickets_readable: true, writable_actions: everyGrant}));
export const ticket = (id, title, more = {}) => ({id: `tick-${id}`, project_id: "alpha", key: `EX-${id}`, title, status_id: "st", status_name: "In progress", status_category: "active", readiness: "ready", priority: null, kind: null,
  epic_id: null, triage_id: null, planned_assignee: "human", actual_assignee: null, tags: [], revision: "3", updated_at: null, archived: false, order: null, ...more});

/** The state of a server that answers at once. `refuse(path)` gives a status, and while `held` is a list each read waits in it as a function that answers.
 * `hear(message)` gets what the page hands to a desktop app. */
export const calm = () => ({requests: [], tickets: [], reads: [], commands: [], version: 1, held: null, refuse: () => null, isOld: false, answerCommand: () => null, hear: null});

function pageOf(rows, url, state, more = {}) {
  const [version, start = "0"] = (url.searchParams.get("cursor") ?? "").split("-"), from = Number(start), hasMore = from + pageRows < rows.length;
  if (version && version !== `v${state.version}`) return null;
  return {schema_version: 1, project_id: null, parent_id: null, rows: rows.slice(from, from + pageRows), has_more: hasMore, next_cursor: hasMore ? `v${state.version}-${from + pageRows}` : null, ...more};
}

const idOf = selector => projects.find(project => project.selector === selector)?.id ?? null;

function listOf(url, state) {
  const asked = url.searchParams, text = (asked.get("text") ?? "").toLowerCase(), status = asked.get("owner_inbox_status") ?? "open", project = idOf(asked.get("project_id"));
  const fits = ({summary, description}) => summary.status !== "canceled" && (!project || summary.project_id === project) && `${summary.title} ${description}`.toLowerCase().includes(text);
  const rows = state.requests.filter(fits).map(({summary}) => summary), count = name => String(rows.filter(row => row.status === name).length);
  return pageOf(rows.filter(row => status === "all" || row.status === status), url, state, {project_id: project, open_count: count("open"), snoozed_count: count("snoozed"), answered_count: count("answered")});
}

/** Without `more=1` the reply has only the names of before, and a protected request without a proven target is not there. */
function oldDetail({summary: {purpose: _p, task_key: _k, requester: _r, withheld: _w, ...summary}, description, fields, answers, target, protected: isProtected, every}) {
  if (summary.status === "canceled" || (isProtected && !target)) return null;
  const plain = ({id, origin, form_revision, created_at, values}) => ({id, origin, form_revision, created_at, values: values.map(({field_id, text, choice_ids, files}) => ({field_id, text, choice_ids, files}))});
  return {summary, description, target, fields: fields.map(({explains_file: _e, command: _c, ...one}) => one), answers: (every.length ? every : answers).map(plain)};
}

const formsOf = (rows, one) => [...new Set(rows.filter(row => row.form === "kept").map(row => row.form_revision))].map(revision => ({revision, fields: one.formsBefore?.[revision] ?? one.fields}));

function partOf(url, state, one, part) {
  const page = rows => pageOf(rows, url, state, {project_id: one.summary.project_id, parent_id: one.summary.id}), asked = url.searchParams;
  if (part === "files") return {...page(one.lists[asked.get("kind")] ?? []), kind: asked.get("kind")};
  if (part === "recipients") return {...page(one.receivers[asked.get("answer")] ?? []), request_id: one.summary.id, answer_id: asked.get("answer"), withheld: one.withheld.filter(name => name === "recipients")};
  const rows = page(one.every);
  return {...rows, forms: formsOf(rows.rows, one), withheld: one.withheld.filter(name => name === "recipients")};
}

function requestOf(url, state) {
  const [, , , selector, , id, part] = url.pathname.split("/"), one = state.requests.find(({summary}) => summary.id === decodeURIComponent(id) && projectSelector(summary.project_id) === selector), asksMore = url.searchParams.has("more");
  if (!one || (state.isOld && (part || asksMore))) return undefined;
  if (part) return partOf(url, state, one, part);
  const {every: _every, lists: _lists, receivers: _receivers, formsBefore: _forms, ...detail} = one, item = asksMore ? {...detail, forms: formsOf(one.answers, one)} : oldDetail(one);
  return item ? {schema_version: 1, item} : undefined;
}

function ticketsOf(url, state) {
  const {project_id: project, rows, has_more, next_cursor} = pageOf(state.tickets, url, state);
  return {schema_version: 1, tickets_page: {project_id: project, units: rows.map(row => ({kind: "ticket", ticket: row})), counts: {scoped: String(state.tickets.length), matched: String(state.tickets.length), categories: []},
    facets: {statuses: [], tags: [], epics: [], triages: []}, has_more, next_cursor}};
}

const commandResults = {human_request_snooze: args => ({state: "pending", owner_snoozed: args.snoozed}), human_request_cancel: () => ({state: "canceled", owner_snoozed: false}),
  human_request_answer: args => ({state: args.partial || args.response !== "answered" ? "pending" : "answered", owner_snoozed: false})};

/** Records a command once, changes the request, and gives the receipt. A command that comes again gets the receipt of before. */
export function commit(state, method, {project_id: project, args, command_id: id}) {
  const known = state.commands.find(command => command.id === id), one = state.requests.find(({summary}) => summary.id === args.request_id), result = known?.result ?? commandResults[method](args);
  if (!known) {
    const {summary} = one, status = result.state === "pending" ? (result.owner_snoozed ? "snoozed" : "open") : result.state;
    Object.assign(summary, {status, revision: String(Number(summary.revision) + 1)});
    if (status === "answered" || status === "canceled") one.actions = [];
    else one.actions = one.actions.map(name => (/snooze/.test(name) ? (status === "snoozed" ? "unsnooze" : "snooze") : name));
  }
  state.commands.push({id, method, args, result, isRepeat: Boolean(known)});
  return {command_id: id, status: "succeeded", proof_kind: "browser_authelia_session", result: {project_id: project, request_id: args.request_id, revision: one?.summary.revision ?? "908", ...result}};
}

/** A small drawing with see-through parts, so that the page has a real picture to judge. */
function drawing(size = 160) {
  const crcOf = bytes => { let crc = ~0; for (const byte of bytes) { crc ^= byte; for (let bit = 0; bit < 8; bit += 1) crc = crc & 1 ? (crc >>> 1) ^ 0xedb88320 : crc >>> 1; } return ~crc >>> 0; };
  const chunk = (name, data) => { const body = Buffer.concat([Buffer.from(name), data]), out = Buffer.alloc(body.length + 8); out.writeUInt32BE(data.length); body.copy(out, 4); out.writeUInt32BE(crcOf(body), body.length + 4); return out; };
  const rows = Array.from({length: size}, (_row, y) => Buffer.from([0, ...Array.from({length: size}, (_cell, x) => (Math.hypot(x - size / 2, y - size / 2) < size / 2.4 ? [32 + x, 120, 90 + (y >> 1), 255] : [0, 0, 0, 0])).flat()]));
  const head = Buffer.from([0, 0, 0, size, 0, 0, 0, size, 8, 6, 0, 0, 0]);
  return Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), chunk("IHDR", head), chunk("IDAT", deflateSync(Buffer.concat(rows))), chunk("IEND", Buffer.alloc(0))]);
}
const picture = drawing();

function dataOf(url, state) {
  if (url.pathname === "/v1/workspace") return listOf(url, state);
  if (url.pathname === "/v1/tickets") return ticketsOf(url, state);
  return /^\/v1\/projects\/[^/]+\/requests\//.test(url.pathname) ? requestOf(url, state) : undefined;
}

function reply(asked, response, state, body) {
  const url = new URL(asked.url, "http://bench"), send = (status, text, type = "application/json") => response.writeHead(status, {"content-type": type, "cache-control": "no-store"}).end(text), status = state.refuse(asked.url);
  if (status === "drop") return response.destroy();
  if (status) return send(status, status === 403 ? '{"error":{"code":"CAPABILITY_FORBIDDEN"}}' : '{"error":{"code":"NOT_FOUND"}}');
  if (body) {
    const method = url.pathname.split("/").at(-1), own = state.answerCommand(method, JSON.parse(body));
    if (own === "lost") return commit(state, method, JSON.parse(body)) && response.destroy();
    return own ? send(own.status, JSON.stringify({error: {code: own.code}})) : send(200, JSON.stringify(commit(state, method, JSON.parse(body))));
  }
  if (url.pathname.startsWith("/v1/web/")) return send(200, picture, "image/png");
  const data = dataOf(url, state);
  if (data === undefined) return send(404, '{"error":{"code":"NOT_FOUND"}}');
  return data ? send(200, JSON.stringify({data})) : send(409, '{"error":{"code":"CURSOR_RESET"}}');
}

/** Use source with packaged Wasm by default, or serve only verified release assets. */
export function serve(state, release = null) {
  const types = {js: "text/javascript", css: "text/css", wasm: "application/wasm"}, names = readdirSync(app).filter(name => /^[a-z0-9_-]+\.(js|css)$/.test(name));
  const files = new Map([...names.map(name => [`/${name}`, join(app, name)]), ...["checklist_web_core.js", "checklist_web_core_bg.wasm"].map(name => [`/${name}`, join(packed, name)])]);
  const lookup = release ? url => release.get(url.slice(1)) : url => files.has(url)
    ? {type: types[url.split(".").at(-1)], bytes: readFileSync(files.get(url))} : null;
  const html = release ? release.get("index.html").bytes.toString() : readFileSync(join(app, "index.html"), "utf8");
  const styles = release ? "" : '<link rel="stylesheet" href="workspace-agents.css"><link rel="stylesheet" href="workspace-activity.css"><link rel="stylesheet" href="needs-you.css">';
  const index = html.replace('<script type="module" src="main.js"></script>', styles + '<script type="module" src="bench.js"></script>');
  const server = http.createServer(async (asked, response) => {
    const {url, method} = asked, start = (type, body) => response.writeHead(200, {"content-type": type, "content-security-policy": policy, "cache-control": "no-store"}).end(body);
    if (url === "/") return start("text/html", index);
    if (url === "/bench.js") return start("text/javascript", `(${startPage})(${Boolean(release)});`);
    const asset = lookup(url);
    if (asset) return start(asset.type, asset.bytes);
    if (!url.startsWith("/v1/") && url !== "/host") return response.writeHead(404).end();
    const parts = [];
    for await (const part of asked) parts.push(part);
    const body = method === "POST" ? Buffer.concat(parts).toString() : null;
    if (url === "/host") return state.hear?.(JSON.parse(body)), response.writeHead(204).end();
    if (!url.startsWith("/v1/web/")) state.reads.push(url);
    return state.held ? state.held.push(Object.assign(() => reply(asked, response, state, body), {url})) : reply(asked, response, state, body);
  });
  return new Promise(done => { server.listen(0, "127.0.0.1", () => done(server)); });
}

const usual = {width: 1280, height: 860, isDark: false, isPhone: false, scale: 1, start: null, hostCan: null, place: null, isSlow: false, grants: everyGrant};

/** One browser for all tests of a file. `ready` gets it with its tab and the state of its server. */
export function useBench(ready) {
  const running = [];
  before(async () => {
    if (!skip) running.push(await Bench.start());
    for (const bench of running) ready({bench, tab: bench.tab, state: bench.state});
  });
  after(() => Promise.all(running.map(bench => bench.stop())));
}

/** Presses, reads and asks as the bench of the Agents page does. */
export class Bench extends FrameBench {
  constructor(state, server, tab) { super(); Object.assign(this, {state, server, tab}); }

  /** `open` starts a browser and gives a tab that can do what `Tab` can. */
  static async start(open = () => Tab.open(browser), release = null) {
    const state = calm();
    return new Bench(state, await serve(state, release), await open());
  }

  async stop() {
    this.server.close();
    await this.tab.close();
    this.server.closeAllConnections();
  }

  address({scale, start, hostCan, place, isSlow, grants}) {
    const config = {scale, start, hostCan, place, isSlow, projects: projects.map(project => ({...project, writable_actions: grants}))};
    return `http://127.0.0.1:${this.server.address().port}/#${encodeURIComponent(JSON.stringify(config))}`;
  }

  /** Opens the page as a new visit. `scale` is the text size of the desktop app. */
  async open(given = {}, how = {}) {
    const all = {...usual, ...how}, {width, height, isDark, isPhone} = all, {tab, state} = this;
    await tab.send("Page.navigate", {url: "about:blank"});
    await tab.until("an empty page", () => location.href === "about:blank" && document.readyState === "complete");
    Object.assign(state, calm(), given);
    tab.problems.length = 0;
    const steps = {"Emulation.setTouchEmulationEnabled": {enabled: isPhone, maxTouchPoints: isPhone ? 5 : 1}, "Emulation.setDeviceMetricsOverride": {width, height, deviceScaleFactor: isPhone ? 2 : 1, mobile: isPhone},
      "Emulation.setEmulatedMedia": {features: [{name: "prefers-color-scheme", value: isDark ? "dark" : "light"}]}, "Page.navigate": {url: this.address(all)}};
    for (const [name, values] of Object.entries(steps)) await tab.send(name, values);
    await tab.until("the page", () => window.isReady);
    await this.#requestIsRead();
  }

  /** A press on a row also waits for its request, unless the test holds the reads. */
  async press(key) {
    await super.press(key);
    if (key.startsWith("request:[") && !this.state.held) await this.#requestIsRead();
  }

  /** Waits until so many requests are held whose path has `part`, and not for ever. The page can say what it does before the server knows of it, and a picture is held too. */
  async holds(count, part = "") {
    const come = () => this.state.held.filter(({url}) => url.includes(part)).length;
    for (let tries = 0; come() < count; tries += 1) {
      if (tries > 1_000) throw new Error(`Only ${come()} of ${count} reads came`);
      await new Promise(done => setTimeout(done, 5));
    }
  }

  /** The page opens a single request by itself, and that is one more read. */
  #requestIsRead() { return this.tab.until("the open request", ({pane} = window.page) => !pane.row || Boolean(pane.detail || pane.error || pane.isGone)); }

  async write(key, text) {
    await this.tab.until(`the field ${key}`, wanted => {
      const node = [...document.querySelectorAll("[data-key]")].find(one => one.dataset.key === wanted);
      node?.focus();
      return Boolean(node) && !node.readOnly;
    }, key);
    await this.tab.send("Input.insertText", {text});
  }

  async key(key, modifiers = 0) {
    const codes = {Enter: 13, Escape: 27, ArrowUp: 38, ArrowDown: 40}, text = {Enter: "\r"}[key] ?? (key.length === 1 ? key : undefined);
    for (const type of ["keyDown", "keyUp"]) await this.tab.send("Input.dispatchKeyEvent", {type, key, modifiers, windowsVirtualKeyCode: codes[key] ?? key.toUpperCase().charCodeAt(0), text: type === "keyDown" && !modifiers ? text : undefined});
  }
}

if (import.meta.main) {
  let bench;
  useBench(given => { ({bench} = given); });
  test("the page starts under the content policy of the site and says that nothing waits", {skip}, async () => {
    await bench.open();
    assert.deepEqual(await bench.text(".ask-empty"), ["Nothing needs you."]);
    assert.deepEqual(bench.tab.problems, []);
  });
}
