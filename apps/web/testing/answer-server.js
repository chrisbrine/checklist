/* Test-only: the page on the stored real answers of the server (apps/macos/Tests/Shared/page-answers.json), for each of the seven shared pages. One read at a time can get an
 * answer that its decoder refuses, and the event stream is open for changes. */
import {existsSync, readFileSync} from "node:fs";
import {createServer} from "node:http";
import {join} from "node:path";
import {fileURLToPath} from "node:url";
import {projectSelector} from "../routes.js";
import {findBrowser} from "./browser.js";
import {loadWebCore, packageDirectory} from "./web-core.js";

export const browser = findBrowser();
/** Why these tests cannot run here, or false. */
export const skip = (await loadWebCore()).skip || !browser;

const web = fileURLToPath(new URL("../", import.meta.url)), shared = join(web, "../macos/Tests/Shared");
const {pages} = JSON.parse(readFileSync(join(shared, "page-names.json"), "utf8")), {answers} = JSON.parse(readFileSync(join(shared, "page-answers.json"), "utf8"));
const types = {js: "text/javascript", css: "text/css", html: "text/html", wasm: "application/wasm", webmanifest: "application/manifest+json"};
const me = "project-identity";

/** Where each page is, and a list of it with the kind of change that touches this list. */
export const places = {
  media: `project=${me}&tab=media`, needs_you: "surface=inbox", tickets: `project=${me}&tab=tickets`, overview: "surface=overview", agents: "surface=agents", activity: "surface=activity",
  project_info: "project=proj-alpha&tab=info",
};

/** Each project that an answer names. The reader may see all of them. */
function projectsIn(value, found = new Set()) {
  if (Array.isArray(value)) for (const one of value) projectsIn(one, found);
  else if (value && typeof value === "object") {
    if (typeof value.project_id === "string") found.add(value.project_id);
    for (const one of Object.values(value)) projectsIn(one, found);
  }
  return found;
}

const rows = Object.fromEntries(Object.entries(pages).map(([name, page]) => [name, page.reads.filter(read => !read.text).map(read => {
  const {project, data} = answers[`${read.suite} ${read.example}`];
  return {read, project, data, url: new URL(`/v1/${read.example.replace("{project}", projectSelector(project))}`, "http://x")};
})]));
const found = Object.values(rows).flat().flatMap(({project, data}) => [project, ...projectsIn(data)]);
export const projects = [...new Set(found)].sort().map(id => ({id, selector: projectSelector(id), name: `Project ${id}`, tickets_readable: true, writable_actions: []}));

/** A read without its values: the path and the names in its query. The choices of a filter are left out of a list that is read again. */
function kindOf({pathname, searchParams}) {
  const names = [...searchParams.keys()].filter(name => name !== "facets").sort().join("&"), group = searchParams.get("surface");
  return `${pathname.replace(/p1_[0-9a-f]+/, "{project}")}${names ? "?" : ""}${names}${pathname.endsWith("/overview") ? ` ${group}` : ""}`;
}

export class AnswerServer {
  /** The kind of read that something is wrong with. "*" stands for all of them. */
  bad = null;
  /** An answer that cannot be read, none at all ("hangs"), or the status of a refusal. */
  fault = "unreadable";
  /** Kinds of reads that are refused as well, each with its status. */
  refused = {};
  /** What the reader may see. */
  projects = projects;
  /** What the page gets instead of main.js, when a stand-in for the Mac app starts it. */
  entry = null;
  /** Each web package has a tag of its own for its files, as at the web edge. */
  release = "release-1";
  /** The gateway makes another token for each session, and forgets all of them when it starts again. */
  session = "A";
  refusesAccess = false;
  /** The files that were asked for, with the method. */
  files = [];
  asked = [];
  streams = new Set();
  #changes = 0;

  constructor(name) {
    this.name = name;
    this.server = createServer((request, reply) => this.#answer(new URL(request.url, "http://x"), request, reply));
  }

  async open() {
    await new Promise(done => this.server.listen(0, "127.0.0.1", done));
    this.address = `http://127.0.0.1:${this.server.address().port}/`;
    return this;
  }

  close() { this.server.closeAllConnections(); this.server.close(); }

  /** Everything can be read again, and each stream ends in good order, as the gateway does it every minute. */
  mend() {
    this.bad = null;
    for (const stream of this.streams) stream.end();
  }

  /** Each open page hears that something of this kind changed in a project. */
  change(projection, project) {
    this.#changes += 1;
    for (const stream of this.streams) stream.write(`event: change\nid: c${this.#changes + 1}\ndata: ${JSON.stringify({project_id: project, projection})}\n\n`);
  }

  #answer(url, request, reply) {
    const send = (status, body, type = "application/json", headers = {}) => { reply.writeHead(status, {"Content-Type": type, ...headers}); reply.end(request.method === "HEAD" ? undefined : body); };
    if (this.refusesAccess && url.pathname.startsWith("/v1/")) return send(401, "");
    if (url.pathname === "/v1/web/session") return send(200, JSON.stringify({data: {csrf_token: this.session.repeat(43)}}));
    if (url.pathname === "/v1/projects") return send(200, JSON.stringify({data: {projects: this.projects}}));
    if (url.pathname === "/v1/workspace/bootstrap") return send(200, JSON.stringify({data: {projects: this.projects}, events_covered: true, event_cursor: "c1", has_integrations: false}));
    if (url.pathname === "/v1/events") return this.#stream(reply);
    if (url.pathname.startsWith("/v1/")) return this.#read(url, send);
    this.files.push(`${request.method} ${url.pathname}`);
    return this.#file(url, send);
  }

  #file(url, send) {
    if (this.entry && url.pathname === "/main.js" && !url.search) return send(200, this.entry, types.js);
    const file = join(packageDirectory(), url.pathname === "/" ? "index.html" : url.pathname);
    return existsSync(file) ? send(200, readFileSync(file), types[file.split(".").at(-1)] ?? "text/plain", this.release ? {ETag: `"${this.release}"`} : {}) : send(404, "");
  }

  #stream(reply) {
    reply.writeHead(200, {"Content-Type": "text/event-stream"});
    reply.write(`event: ready\nid: c${this.#changes + 1}\ndata: {}\n\n`);
    this.streams.add(reply);
    reply.on("close", () => this.streams.delete(reply));
  }

  #read(url, send) {
    const kind = kindOf(url), names = [...url.searchParams.keys()];
    this.asked.push(kind);
    const row = rows[this.name].find(({read, url: own}) => own.pathname === url.pathname && names.every(name => read.query.includes(name)) && (!read.surface || own.searchParams.get("surface") === url.searchParams.get("surface")));
    if (this.refused[kind]) return send(this.refused[kind], '{"error":{"code":"INVALID_INPUT"}}');
    const isBad = this.bad === "*" || kind === this.bad;
    if (isBad && this.fault === "hangs") return undefined;
    if (isBad && this.fault !== "unreadable") return send(this.fault, "");
    if (isBad) return send(200, JSON.stringify({data: {schema_version: 1, surprise: true}}));
    return row ? send(200, JSON.stringify({data: row.data})) : send(404, '{"error":{"code":"NOT_FOUND"}}');
  }
}
