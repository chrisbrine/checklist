/* Test-only: a small Checklist server and a page of three lists for the tests of the live updates. The server keeps what changed, takes the answer of a read at the moment
 * the read arrives, and can hold it back. So a test can let a change and its event come before, during and after a read. `requests`, `reader` and the session are the app's own. */
import {setImmediate} from "node:timers/promises";
import {ProjectionCache} from "../cache.js";
import {Workspace} from "../live.js";
import {failureOfAll} from "../live-unread.js";
import {Lane, Reader, failureText, interrupted} from "../loader.js";
import {BrowserSession} from "../read.js";
import {defaultFilters, paths} from "../routes.js";

const project = "project", encoder = new TextEncoder();
/** Two lists of one page, and one in the detail beside it. */
export const lists = {
  rules: {path: paths.policy(project), projection: "policy"},
  words: {path: paths.taxonomy(project), projection: "taxonomy"},
  detail: {path: paths.received(project, "session", null), projection: "received"},
};
/** A list that also takes the update of single rows. A test puts it on the page. */
const rows = {path: paths.tickets(project, defaultFilters(), null), projection: "tickets"};
const names = Object.keys(lists), known = {...lists, rows}, nameOf = path => Object.keys(known).find(name => known[name].path === path);
const json = (body, status = 200, headers = {}) => new Response(JSON.stringify(body), {status, headers: {"Content-Type": "application/json", ...headers}});

export class ModelServer {
  versions = Object.fromEntries(names.map(name => [name, 1]));
  projects = [{id: project, name: "Project"}];
  /** For each list what is wrong with it: "unreadable", "broken", "hangs" or "refused". */
  faults = {};
  /** For each list how long an answer is under way. */
  delays = {};
  isDown = false;
  hasEvents = true;
  refusesAccess = false;
  asked = [];
  tags = [];
  #events = [];
  #streams = new Set();

  constructor(t) { t.mock.method(globalThis, "fetch", (path, init) => this.#answer(path, init)); }

  get cursor() { return `c${this.#events.length}`; }
  get streams() { return this.#streams.size; }
  count(name) { return this.asked.filter(one => one === name).length; }

  /** Something changed, and each open stream hears of it. `ids` are its rows, when the server names them. "projects" is the list of projects. */
  change(name, ids = null) {
    this.versions[name] = (this.versions[name] ?? 1) + 1;
    this.#events.push({project_id: project, projection: known[name]?.projection ?? name, ...(ids ? {tickets: ids.map(id => ({id}))} : {})});
    for (const stream of this.#streams) stream.send(this.#events.length);
  }

  /** The end of all streams. Every minute the gateway ends them in good order. */
  endStreams() { for (const stream of [...this.#streams]) stream.end(); }

  async #answer(path, {headers = {}, signal} = {}) {
    signal?.throwIfAborted();
    if (path === "/v1/events") return this.#open(headers["Last-Event-ID"], signal);
    const name = nameOf(path);
    this.asked.push(name ?? path);
    if (this.refusesAccess || this.isDown) return new Response(null, {status: this.isDown ? 503 : 401});
    if (!name) return json(this.#session(path));
    this.tags.push([name, headers["If-None-Match"] ?? null]);
    const reply = this.#read(name, headers["If-None-Match"]), delay = this.faults[name] === "hangs" ? 1e9 : this.delays[name];
    if (delay) await this.#late(delay, signal);
    return reply;
  }

  #session(path) {
    const {projects} = this;
    return {
      "/v1/web/session": {data: {csrf_token: "A".repeat(43)}}, "/v1/projects": {projects, has_more: false},
      "/v1/workspace/bootstrap": {data: {projects}, events_covered: true, event_cursor: this.cursor},
    }[path];
  }

  /** The tag names the version alone, as the server can make it before it builds the answer. */
  #read(name, tag) {
    const version = this.versions[name] ?? 1, fault = this.faults[name], ETag = `"${name}-${version}"`;
    if (fault === "broken") return new Response(null, {status: 503});
    if (fault === "refused") return json({error: {code: "INVALID_INPUT"}}, 400);
    if (tag === ETag) return new Response(null, {status: 304, headers: {ETag}});
    return json(fault === "unreadable" ? {surprise: version} : {version}, 200, {ETag});
  }

  #late(delay, signal) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(resolve, delay);
      signal?.addEventListener("abort", () => { clearTimeout(timer); reject(signal.reason); }, {once: true});
    });
  }

  #open(after, signal) {
    this.asked.push("events");
    if (this.isDown) return new Response(null, {status: 503});
    if (!this.hasEvents) throw new TypeError("Failed to fetch");
    const stream = {timer: null};
    const body = new ReadableStream({start: controller => {
      const write = text => controller.enqueue(encoder.encode(text));
      const beat = () => { write(": heartbeat\n\n"); stream.timer = setTimeout(beat, 12000); };
      const leave = finish => { if (this.#streams.delete(stream)) { clearTimeout(stream.timer); finish(); } };
      stream.send = at => write(`event: change\nid: c${at}\ndata: ${JSON.stringify(this.#events[at - 1])}\n\n`);
      stream.end = () => leave(() => controller.close());
      signal.addEventListener("abort", () => leave(() => controller.error(signal.reason)));
      this.#streams.add(stream);
      write(`event: ready\nid: ${after}\ndata: {}\n\n`);
      for (let at = Number(after.slice(1)) + 1; at <= this.#events.length; at += 1) stream.send(at);
      stream.timer = setTimeout(beat, 12000);
    }});
    return new Response(body, {headers: {"Content-Type": "text/event-stream"}});
  }
}

/** Lists that stand beside each other. Each one keeps its rows after a failure and says so itself, as on the shared pages. */
class Lists {
  shown = {};
  said = {};
  #lanes = {};
  tells = true;
  constructor(app, own) { Object.assign(this, {app, own, view: {}}); }
  paths() { return this.own.map(name => known[name].path); }
  clear() {}
  abort() { for (const lane of Object.values(this.#lanes)) lane.abort(); }

  async load(mode) {
    const reads = await Promise.allSettled(this.own.map(name => this.#read(name))), failure = failureOfAll(reads.filter(({status}) => status === "rejected").map(({reason}) => reason));
    if (failure && (interrupted(failure) || mode === "passive")) throw failure;
    return failure ?? true;
  }

  async #read(name) {
    const lane = this.#lanes[name] ??= new Lane();
    try {
      const {data} = await this.app.run(lane, signal => this.app.reader.json(known[name].path, "decode", {}, signal));
      Object.assign(this, {shown: {...this.shown, [name]: data.version}, said: {...this.said, [name]: null}});
    } catch (error) {
      if (!interrupted(error)) this.said = {...this.said, [name]: failureText(error)};
      throw error;
    }
  }
}

function modelApp() {
  const app = {
    core: {
      decodeBootstrap: text => JSON.stringify({...JSON.parse(text), projects: JSON.parse(text).data.projects}), decodeChange: text => text, decodeProjects: text => text,
      decode: text => { if (!Object.hasOwn(JSON.parse(text), "version")) throw new Error("Invalid projection"); return text; },
    },
    cache: new ProjectionCache("model"), state: {projects: []}, text: "", isStale: false,
    abort() {}, adopt(projects) { app.state.projects = projects; }, applyProjects: () => app.main.load("passive"), // As Needs You does.
    notify() {}, wipe: text => { app.wiped = text; },
    status(text, isStale = false) { Object.assign(app, {text, isStale}); }, unsay(text) { if (app.text === text) app.status(""); }, markStale: isStale => { app.isStale = isStale; },
    run: (lane, read) => lane.run(signal => app.session.protect(signal, () => read(signal))),
  };
  app.reader = new Reader(app.cache, app.core);
  app.main = new Lists(app, ["rules", "words"]);
  app.detail = new Lists(app, ["detail"]);
  return app;
}

/** The page on its server. `later(milliseconds)` lets time go by, with everything that happens in it. */
export function model(t) {
  t.mock.timers.enable({apis: ["setTimeout", "Date"]});
  const server = new ModelServer(t), app = modelApp(), workspace = new Workspace(app);
  app.session = new BrowserSession(() => workspace.revoke("Checklist access is required."));
  t.after(() => workspace.stop());
  const calm = async () => { for (let round = 0; round < 12; round += 1) await setImmediate(); };
  const later = async milliseconds => {
    await calm();
    for (let left = milliseconds; left > 0; left -= 50) { t.mock.timers.tick(Math.min(50, left)); await calm(); }
  };
  const shown = () => ({...app.main.shown, ...app.detail.shown}), said = () => ({...app.main.said, ...app.detail.said});
  /** The lists that are older than the server and say nothing about it. */
  const hidden = () => names.filter(name => shown()[name] !== server.versions[name] && !said()[name]);
  return {server, app, workspace, later, shown, said, hidden, names, start: async () => { void workspace.bootstrap(false); await later(50); }};
}
