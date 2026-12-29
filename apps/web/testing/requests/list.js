/* Lists every request that the web app can send, and says when the list is not complete (CL-992).
 * node list.js APP_FOLDER   prints {requests, files, problems} as JSON. The edge answers `files` by itself, so a check that waits for the gateway must not play them with the rest.
 * APP_FOLDER is a private copy of the app's scripts: lines are added at the end of its files.
 *
 * The web edge answers an address that it does not know with 404 by itself, and no log shows that. So `requests.test.js` runs this before a push, and the deploy
 * of Fleet runs it again with the packed app and plays the list through the web edge of that release. questions.js calls the app's own address builders. This
 * file watches them, because a list that misses something would read as a pass. The list is complete when
 * - every address that stands in a script fits a listed request, and no page adds something to an address by itself,
 * - every place that builds an address ran, each query name was used, and every builder was asked,
 * - no page that the questions do not know calls a builder that takes any word, or sends with options of its own.
 * It looks at positions and numbers, not at the names of variables and inner functions. So it does not see every form: a word in a variable of a page that the
 * questions know, a builder under another name, or a kept address with something added. Of the browser tests only those with take-server.js or ticket-server.js
 * refuse what the edge refuses. Media review has them, and many ticket pages do not. So use the builders in the plain form, `paths.section(…)`. */
import {Console} from "node:console";
import {appendFileSync, readFileSync, readdirSync, writeFileSync} from "node:fs";
import {Session} from "node:inspector";
import {join, resolve} from "node:path";
import {pathToFileURL} from "node:url";

const folder = resolve(process.argv[2]), problems = [];
const files = new Map(readdirSync(folder).filter(name => name.endsWith(".js") && !name.endsWith(".test.js")).sort().map(name => [name, readFileSync(join(folder, name), "utf8")]));
const entries = new Map();
const chunkCache = new Map();
const short = text => text.trim().slice(0, 140);
const moduleBlockRe = /\/\* @module ([\w.-]+) \*\/\nconst (\$m_\d+) = \(\(\) => \{\n([\s\S]*?)\nreturn Object\.freeze\(\{([^\n]*)\}\);\n\}\)\(\);\n\/\* @endmodule \1 \*\//g;
const shimRe = /^import \{\$m\} from "\.\/[\w.-]+";\nexport const \{[^}]+\} = \$m\["[\w.-]+"\];\s*$/;

/** A page that takes everything: a script may look for its places, listen or draw when it loads. It has no desktop app around it. */
const fixed = {then: undefined, webkit: undefined, __checklistHost: undefined, matches: false, getItem: () => null, [Symbol.toPrimitive]: () => "", [Symbol.iterator]: () => [].values()};
const page = new Proxy(function page() {}, {get: (_, key) => (Object.hasOwn(fixed, key) ? fixed[key] : page), set: () => true, apply: () => page, construct: () => page});
const browser = ["document", "window", "localStorage", "sessionStorage", "location", "history", "customElements", "matchMedia", "requestAnimationFrame", "HTMLElement", "Image",
  "IntersectionObserver", "ResizeObserver", "MutationObserver"];
/** What the app hands to the browser. Nothing leaves this process. */
const sent = [], stopped = () => new DOMException("listed", "AbortError");
function pretend() {
  for (const name of browser) Object.defineProperty(globalThis, name, {value: page, configurable: true, writable: true});
  globalThis.console = new Console(process.stderr); // The output of this program is the list alone.
  globalThis.fetch = (path, init = {}) => { sent.push({path, init}); return Promise.reject(stopped()); };
  process.on("unhandledRejection", error => console.error(error));
}

/** Each hit of a pattern in the scripts, without remarks. A remark that ends before the hit is none. */
function* places(pattern) {
  for (const [name, {source}] of entries) {
    for (const hit of source.matchAll(pattern)) {
      const start = source.lastIndexOf("\n", hit.index) + 1, before = source.slice(start, hit.index), end = source.indexOf("\n", hit.index);
      if (/^\s*(?:\/\/|\/?\*)/.test(before) && !before.includes("*/")) continue;
      yield {name, source, hit, index: hit.index, text: short(source.slice(start, end < 0 ? undefined : end)), at: `${name}:${source.slice(0, hit.index).split("\n").length}`};
    }
  }
}

/** The end of the bracket that opens at `from`, over nested ones, strings and templates. */
function endOfPart(source, from) {
  for (let at = from + 1, depth = 1; at < source.length; at += 1) {
    const sign = source[at];
    if ("`\"'".includes(sign)) at = readText(source, at).end;
    else if ("({[".includes(sign)) depth += 1;
    else if (")}]".includes(sign) && (depth -= 1) === 0) return at;
  }
  return source.length;
}

/** The text that starts with the quote at `from`, as a pattern in which each `${…}` can be anything, and these parts. */
function readText(source, from) {
  const quote = source[from], parts = [], escaped = sign => sign.replace(/[\\^$.*+?()[\]{}|]/g, "\\$&");
  let pattern = "", at = from + 1;
  for (; at < source.length && source[at] !== quote; at += 1) {
    if (source[at] === "\\") pattern += escaped(source[at += 1]);
    else if (quote === "`" && source.startsWith("${", at)) {
      const end = endOfPart(source, at + 1);
      parts.push(source.slice(at + 2, end));
      pattern += "[^]*";
      at = end;
    } else pattern += escaped(source[at]);
  }
  return {pattern: new RegExp(`^${pattern}$`), parts, end: at};
}

function resolveStackPlace(raw) {
  const hit = raw?.match(/([\w.-]+\.js):(\d+):\d+\)?$/);
  if (!hit) return "an unknown place";
  const file = hit[1], line = Number(hit[2]);
  for (const [name, info] of entries) {
    if (info.chunk === file && line >= info.lineOffset && line <= info.lineEnd) return `${name}:${line - info.lineOffset + 1}`;
  }
  return `${file}:${line}`;
}

/** Which names each place gives to the query, and whether the list used them with a value. */
const names = new Map();
globalThis.__asked = values => {
  const place = resolveStackPlace(new Error().stack.split("\n")[3]), known = names.get(place) ?? new Map();
  names.set(place, known);
  for (const [name, value] of Object.entries(values)) known.set(name, known.get(name) || (value !== undefined && value !== null && value !== ""));
};

const ownNames = source => new Set([...source.matchAll(/^(?:export )?(?:async )?(?:function\*?|const|let|class) ([\w$]+)/gm)].map(([, one]) => one));
const queryHook = "{ const real = query; query = values => { globalThis.__asked(values); return real(values); }; }\n";

function rewriteChunk(chunkName, source, queryIn) {
  const rewritten = source.replace(moduleBlockRe, (_full, name, varName, body, ret) => {
    const own = ownNames(body), inner = own.size ? `$inner: () => ({${[...own].join(", ")}})` : "";
    const wrapped = name === queryIn ? `${body}\n${queryHook}` : body;
    const joined = [ret.trim(), inner].filter(Boolean).join(", ");
    return `/* @module ${name} */\nconst ${varName} = (() => {\n${wrapped}\nreturn Object.freeze({${joined}});\n})();\n/* @endmodule ${name} */`;
  });
  writeFileSync(join(folder, chunkName), rewritten);
  for (const match of rewritten.matchAll(moduleBlockRe)) {
    const [, name, , body] = match, offset = match.index + match[0].indexOf(body);
    const lineOffset = rewritten.slice(0, offset).split("\n").length;
    entries.set(name, {chunk: chunkName, source: body, offset, lineOffset, lineEnd: lineOffset + body.split("\n").length - 1});
  }
}

/** Opens what the scripts keep to themselves, and lets `query` tell what it is given. */
function open(queryIn) {
  writeFileSync(join(folder, "package.json"), '{"type":"module"}');
  const bundled = [...files.values()].some(text => text.includes("/* @module "));
  if (bundled) {
    for (const [name, source] of files) if (source.includes("/* @module ")) rewriteChunk(name, source, queryIn);
    for (const [name, source] of files) {
      if (source.includes("/* @module ") || shimRe.test(source.trim()) || entries.has(name)) continue;
      const own = ownNames(source);
      if (own.size) appendFileSync(join(folder, name), `\nexport const $inner = () => ({${[...own].join(", ")}});\n`);
      entries.set(name, {chunk: name, source, offset: 0, lineOffset: 1, lineEnd: Infinity});
    }
    return;
  }
  for (const [name, source] of files) {
    const own = ownNames(source);
    if (own.size) appendFileSync(join(folder, name), `\nexport const $inner = () => ({${[...own].join(", ")}});\n`);
    entries.set(name, {chunk: name, source, offset: 0, lineOffset: 1, lineEnd: Infinity});
  }
  appendFileSync(join(folder, queryIn), queryHook);
}

async function loaded(name) {
  const entry = entries.get(name);
  const file = entry ? entry.chunk : name;
  try {
    let mod = chunkCache.get(file);
    if (!mod) { mod = await import(pathToFileURL(join(folder, file)).href); chunkCache.set(file, mod); }
    return mod.$m?.[name] ?? mod;
  } catch (error) {
    throw new Error(`${name} cannot be loaded, or a script that it needs: ${error.name}: ${error.message}`, {cause: error});
  }
}

/** Watches the builders, and tells which ones nobody asked and which ones are not there. */
function watched(app, builders) {
  const called = new Set(), gone = new Set(), real = new Map(), found = {};
  for (const [name, objects] of Object.entries(builders)) {
    for (const object of objects) {
      const all = app[name][object] ?? {};
      if (!app[name][object]) gone.add(object);
      for (const [key, build] of Object.entries(all)) {
        real.set(`${object}.${key}`, build);
        all[key] = (...given) => { called.add(`${object}.${key}`); return build(...given); };
      }
      found[object] = new Proxy(all, {get: (target, key) => target[key] ?? (() => { gone.add(`${object}.${String(key)}`); return []; })});
    }
  }
  return {found, gone, unasked: () => [...real].filter(([name]) => !called.has(name)).map(([name, build]) => ({name, build}))};
}

const session = new Session();
const profiler = (method, options) => { let reply; session.post(`Profiler.${method}`, options, (error, result) => { if (error) throw new Error(error.message); reply = result; }); return reply; };

/** Whether the code at a position ran: the innermost range that V8 counted there decides. */
function ranAt(coverage, name, index) {
  const info = entries.get(name) ?? {chunk: name, offset: 0}, at = info.offset + index;
  const ranges = coverage.filter(({url}) => url.endsWith(`/${info.chunk}`)).flatMap(script => script.functions).flatMap(one => one.ranges).filter(one => one.startOffset <= at && at < one.endOffset);
  return Boolean(ranges.sort((a, b) => (a.endOffset - a.startOffset) - (b.endOffset - b.startOffset))[0]?.count);
}

/** `counted` has how often each script may do something. More than that is a place that nobody looked at. */
function checkCounts(found, counted, words) {
  const now = Map.groupBy(found, ({name}) => name);
  for (const [name, hits] of now) if (hits.length > (counted[name] ?? 0)) problems.push(`${hits.at(-1).at} ${words(hits.length, counted[name] ?? 0)}: ${hits.at(-1).text}`);
}

function checkAddresses(requests, {notAddresses, escapes, openParts, builds}) {
  const listed = requests.flatMap(({path}) => [path, path.split("?")[0]]), open = [];
  for (const place of places(/\/v1(?=[/"'`])/g)) {
    const {source, index, text, at} = place;
    if (notAddresses.some(part => text.includes(part)) || /\s/.test(source[index - 1])) continue;
    if (!"`\"'".includes(source[index - 1])) { problems.push(`${at} builds an address in a way that this list cannot read: ${text}`); continue; }
    const {pattern, parts} = readText(source, index - 1);
    if (!listed.some(path => pattern.test(path))) problems.push(`${at} has an address that the list does not know: ${text}`);
    open.push(...parts.filter(part => !escapes.test(part)).map(() => place));
  }
  checkCounts(open, openParts, () => "puts a part into an address that can be anything. Use a builder of routes.js, or segment()");
  for (const {source, index, hit, text, at} of places(builds)) {
    const end = endOfPart(source, index + hit[0].length - 1);
    if (/^\s*(?:\+|\.concat\()/.test(source.slice(end + 1, end + 40)) || /\+\s*$/.test(source.slice(0, index))) problems.push(`${at} adds something to an address, and the list cannot know it: ${text}`);
  }
}

function checkPlaces(coverage, {joins, unusedNames, words}) {
  for (const {name, index, text, at} of places(joins)) if (!ranAt(coverage, name, index)) problems.push(`${at} builds an address that no question asks for: ${text}`);
  for (const [place, known] of names) {
    for (const [name, isUsed] of known) if (!isUsed && !unusedNames.includes(`${place.split(":")[0]} ${name}`)) problems.push(`${place} knows the query name "${name}", and no question uses it`);
  }
  for (const {call, takes, files: known} of words) {
    checkCounts(places(new RegExp(`(?<![\\w$]|function )${call.replace(/[.[]/g, "\\$&")}${call.endsWith("[") ? "" : "\\("}`, "g")), known,
      (now, before) => `calls ${call} with ${takes} of its own, and ${before ? `the questions know only ${before} of its ${now} calls` : "no question knows this script"}`);
  }
}

function checkSenders({senders}) {
  for (const {name, source, index, hit, text, at} of places(/(?<![#.\w])fetch\(|(?:globalThis|\bhost\(\))\.fetch\(|new (?:EventSource|WebSocket|XMLHttpRequest)\b|\.sendBeacon\(/g)) {
    const isPlain = hit[0].endsWith("fetch(") && !/\b(?:method|mode|headers|body)\b/.test(source.slice(index, endOfPart(source, index + hit[0].length - 1)));
    if (!isPlain && !senders.includes(name)) problems.push(`${at} sends with options of its own, and no question knows this script: ${text}`);
  }
}

/** A builder that no question knows is asked with made-up values. When these are more than a project, the edge may refuse the values and not the builder. */
function askTheRest(unasked, {project, id}) {
  return unasked.flatMap(({name, build}) => {
    let path = null;
    try { path = build(project, id, id, id); } catch { /* It takes something else. */ }
    if (typeof path === "string" && path.startsWith("/v1/")) return [{page: name, path, isGuess: !/^\(?project(?:, cursor)?\)? =>/.test(String(build))}];
    problems.push(`${name} builds addresses, and no question asks it`);
    return [];
  });
}

/** Runs one question. One that does not fit the app any more is a gap, and the others still count. */
async function attempt(name, question) {
  try { return await question(); } catch (error) { problems.push(`The question "${name}" does not fit the app any more: ${error.message}`); return undefined; }
}

/** An address as the browser sends it, percent-encoded. */
function encoded(path) {
  const {pathname, search} = new URL(path, "https://checklist.invalid");
  return pathname + search;
}

/** What a question gets to ask with. */
function tools(app, found) {
  const inner = (name, what, fits) => {
    const one = Object.values(app[name].$inner?.() ?? {}).find(value => { try { return fits(value); } catch { return false; } });
    if (one === undefined) throw new Error(`${name} has no ${what}`);
    return one;
  };
  const howSent = async send => {
    const before = sent.length;
    await Promise.resolve().then(send).catch(error => { if (error?.name !== "AbortError" && sent.length === before) throw error; });
    const {path, init} = sent[before], {signal: _, ...options} = init, request = new Request(new URL(path, "https://checklist.invalid"), options);
    return {method: request.method, mode: request.mode, dest: "empty", headers: Object.fromEntries(request.headers), ...(typeof init.body === "string" ? {body: init.body} : {})};
  };
  return {app, ...found, inner, howSent, stopped, read: pattern => [...places(pattern)]};
}

async function list() {
  const questions = await import("./questions.js"), {about} = questions, app = {}, requests = new Map();
  open(about.queryIn);
  profiler("startPreciseCoverage", {callCount: true, detailed: true});
  for (const name of about.modules) app[name] = await loaded(name);
  const {found, gone, unasked} = watched(app, about.builders), ask = tools(app, found);
  const add = row => requests.set(`${row.way ?? "read"} ${row.path}`, {...row, plain: questions.plain(row.path)});
  for (const [name, question] of Object.entries(questions.questions)) {
    for (const row of await attempt(name, () => question(ask)) ?? []) add(row);
  }
  // Of two rows with one address the certain one stays, in any order: what the edge says about a question's address is no guess.
  for (const row of askTheRest(unasked(), questions.values)) {
    const known = requests.get(`read ${row.path}`);
    if (!known || known.isGuess) add(row);
  }
  const ways = await attempt("how the app sends", () => questions.ways(ask)) ?? {}, rows = [...requests.values()];
  checkPlaces(profiler("takePreciseCoverage").result, about);
  checkAddresses(rows, about);
  checkSenders(about);
  for (const name of gone) problems.push(`${name} is not in the app any more, and a question asks for it. Give the question its new name, or take the question out`);
  return {requests: rows.map(({way = "read", path, ...row}) => ({...ways[way], ...row, path: encoded(path)})), files: await attempt("the files of the page", () => questions.ownFiles(ask)) ?? []};
}

pretend();
session.connect();
profiler("enable");
const found = await list().catch(error => { problems.unshift(error.message); return {requests: [], files: []}; });
process.stdout.write(JSON.stringify({...found, problems}), () => process.exit(0));
