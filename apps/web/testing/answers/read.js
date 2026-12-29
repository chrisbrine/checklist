/* Which answers of a new server can the apps in use not read (CL-1028)? A deploy asks this before it closes anything.
 *
 *   node read.js FOLDER
 *
 * The last line is {"answers": 557, "apps": {"mac": {"read": 570, "refused": [...], "unjudged": [...]}, "web": {"error": "..."}}}. `refused`: the app cannot read this. `unjudged`:
 * nobody can say it, because no answer reached this read of the app, its page has no such decoder, or two lists of the app lead to different results. Before that line, each refusal has
 * its own line at once, so it counts also when the program does not come to its end.
 *
 * FOLDER/answers/*.jsonl   What the six browser suites read: {address, decoder, scope, answer} in each line (server/Dockerfile, target page-answers).
 * FOLDER/page-names.json   The one of this commit. It names the suites.
 * FOLDER/apps/NAME/page/   The two files of the page's decoder: checklist_web_core.js and checklist_web_core_bg.wasm.
 * FOLDER/apps/NAME/app/    Only for a Mac app: its lists, or its Sources (lists.js). Without it, NAME is a browser and gets every answer whole.
 *
 * A Mac app passes on the names that a page lists, and the decoder of the page reads the rest or refuses all of it. So both have to be those of the app in use. */
import {readFileSync, readdirSync, existsSync} from "node:fs";
import {join} from "node:path";
import {pathToFileURL} from "node:url";
import {lists} from "./lists.js";

const text = (...path) => readFileSync(join(...path), "utf8");
/** Words of an address that ask for another record. An answer counts for a page only when the page asks with the same ones. */
const words = ["facets", "more", "owner_inbox_kind", "view"];

/** Whether the page sends this address: only names that it knows, and the same words as its example. */
export function asks(read, address) {
  const [path, search = ""] = address.split("?"), own = read.path.split("/"), parts = path.split("/"), query = new URLSearchParams(search);
  const example = new URLSearchParams(read.example.split("?")[1] ?? "");
  return !read.text && own.length === parts.length && own.every((name, i) => name === parts[i] || name.startsWith("{"))
    && [...query.keys()].every(name => read.query.includes(name)) && words.every(name => query.get(name) === example.get(name))
    && (!read.surface || read.surface.includes(query.get("surface")));
}

/** The reads of these pages that none of the addresses is one of, as the page asks. */
export function unreached(pages, addresses) {
  const missed = ([page, {reads}]) => reads.filter(read => !read.text && !addresses.some(address => asks(read, address))).map(({example}) => ({page, read: example.replace(/=([^&]{24})[^&]+/g, "=$1…")}));
  return Object.entries(pages).flatMap(missed);
}

/** A name is listed alone, with the record that holds it, or with the one above that too. `leftOut` gets the others, each with its place. */
export function passedOn(fields, value, leftOut, place = []) {
  if (Array.isArray(value)) return value.map(one => passedOn(fields, one, leftOut, place));
  if (value === null || typeof value !== "object") return value;
  const [above = "", parent = ""] = [place.at(-2), place.at(-1)], kept = [];
  for (const [name, child] of Object.entries(value)) {
    const own = [...place, name];
    if ([name, `${parent}.${name}`, `${above}.${parent}.${name}`].some(one => fields.has(one))) kept.push([name, passedOn(fields, child, leftOut, own)]);
    else leftOut.add(own.join("."));
  }
  return Object.fromEntries(kept);
}

/** Each place of a value, without the numbers of the rows, and the texts and numbers that stand there. */
function places(value, place = [], found = new Map()) {
  if (Array.isArray(value)) value.forEach(one => places(one, place, found));
  else if (value !== null && typeof value === "object") for (const [name, child] of Object.entries(value)) places(child, [...place, name], found);
  if (place.length) { const own = place.join("."), seen = found.get(own) ?? found.set(own, new Set()).get(own); if (value === null || typeof value !== "object") seen.add(value); }
  return found;
}
/** The value with some places changed. `change` gives `undefined` to take a place out. */
function changed(value, change, place = []) {
  if (Array.isArray(value)) return value.map(one => changed(one, change, place));
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(Object.entries(value).map(([name, child]) => { const own = [...place, name]; return [name, change(own.join("."), changed(child, change, own))]; }).filter(([, child]) => child !== undefined));
}
const without = (value, gone) => changed(value, (place, child) => gone.has(place) ? undefined : child);

/**
 * The fields at fault. `missing`: the app left them out, and the page needs them. `unreadable`: the page can read the answer without one of them, or with a value that it
 * did read there in another answer (`good`). An empty list: only the answer as a whole.
 */
function atFault(reads, answer, sent, leftOut, good) {
  if (leftOut.size && reads(answer)) {
    const needed = new Set(leftOut);
    for (const one of leftOut) { needed.delete(one); if (!reads(without(answer, new Set([...leftOut].filter(name => !needed.has(name)))))) needed.add(one); }
    return {missing: [...needed].sort()};
  }
  const isWord = child => child === null || typeof child !== "object";
  const cures = (one, value) => reads(changed(sent, (place, child) => place === one && isWord(child) ? value : child));
  const found = [...places(sent).keys()].filter(one => reads(without(sent, new Set([one]))) || [...good.get(one) ?? []].some(value => cures(one, value)));
  return {unreadable: found.filter(one => !found.some(other => other.startsWith(`${one}.`))).sort()};
}

/** The decoders of one app, by the name that the server's suites give them. */
async function decoders(folder) {
  const core = await import(pathToFileURL(join(folder, "checklist_web_core.js")).href);
  core.initSync({module: readFileSync(join(folder, "checklist_web_core_bg.wasm"))});
  return name => core[name.replace(/_(\w)/g, (_, letter) => letter.toUpperCase())];
}

const entry = (map, key, make) => map.get(key) ?? map.set(key, make()).get(key);

/** Keeps a few values of each place of an answer that the page read. */
function learn(good, sent) {
  for (const [place, values] of places(sent)) {
    const own = entry(good, place, () => new Set());
    for (const value of values) if (own.size < 6 && value !== null) own.add(value);
  }
}

/** What one app cannot read with these pages, and what nobody can say. No pages: a browser. `tell` hears each refusal before the search for its field. */
function judged(answers, decoder, {pages, closes}, tell) {
  const known = new Map(), failed = new Map(), refused = new Map(), unjudged = new Map();
  let count = 0;
  const say = (page, read, address, fault) => { entry(refused, JSON.stringify([page, read, fault]), () => ({page, read, ...fault, address, times: 0})).times += 1; };
  const judge = (page, read, {address, decoder: name, scope, answer}, sent, leftOut) => {
    const decode = decoder(name), reads = data => { try { decode(JSON.stringify({...answer, data}), JSON.stringify(scope)); return true; } catch { return false; } };
    if (!decode) return unjudged.set(`${page} ${read} ${name}`, {page, read, why: `the page has no ${name}`});
    count += 1;
    if (closes && leftOut.size) {
      const unlisted = {unlisted: [...leftOut].sort()};
      tell({page, read, address, ...unlisted});
      return say(page, read, address, unlisted);
    }
    if (reads(sent)) return learn(entry(known, name, () => new Map()), sent);
    tell({page, read, address, early: true});
    entry(failed, name, () => []).push({page, read, address, reads, answer: answer.data, sent, leftOut});
  };
  for (const one of answers) {
    if (!pages) { judge("the web page", one.address.split("?")[0], one, one.answer.data, new Set()); continue; }
    for (const [page, {fields, reads}] of Object.entries(pages)) {
      for (const read of reads.filter(read => asks(read, one.address))) {
        const leftOut = new Set();
        judge(page, read.path, one, passedOn(new Set(read.fields ?? fields), one.answer.data, leftOut), leftOut);
      }
    }
  }
  // The search for the field takes many tries. A few answers of each decoder are enough to name it.
  for (const [name, all] of failed) {
    all.forEach(({page, read, address, reads, answer, sent, leftOut}, at) => say(page, read, address, at < 3 ? atFault(reads, answer, sent, leftOut, entry(known, name, () => new Map())) : {more: true}));
  }
  const missed = unreached(pages ?? {}, answers.map(({address}) => address)).map(one => ({...one, why: "no recorded answer reached it"}));
  return {read: count, refused: [...refused.values()], unjudged: [...unjudged.values(), ...missed]};
}

/** Only one of several lists is that of the app. So a refusal counts when all of them lead to it, and anything else that one of them brings is a question. */
function agreed(all) {
  const has = ({refused}, row) => refused.some(({page, read}) => page === row.page && read === row.read), every = row => all.every(one => has(one, row));
  const apart = all.flatMap(({refused}) => refused).filter(row => !every(row)).map(({page, read}) => ({page, read, why: "two commits have this app and different lists, and only one of them can read it"}));
  const unjudged = new Map([...all.flatMap(one => one.unjudged), ...apart].map(one => [JSON.stringify(one), one]));
  return {read: Math.min(...all.map(({read}) => read)), refused: all[0].refused.filter(every), unjudged: [...unjudged.values()]};
}

/** What one app in its folder cannot read. */
export async function look(answers, folder, tell = () => {}) {
  const decoder = await decoders(join(folder, "page")), app = existsSync(join(folder, "app")) ? lists(join(folder, "app")) : {all: [null]};
  return agreed(app.all.map(pages => judged(answers, decoder, {pages, closes: app.closes}, app.all.length > 1 ? () => {} : tell)));
}

if (import.meta.filename === process.argv[1]) {
  const [, , root] = process.argv, files = readdirSync(join(root, "answers")).filter(name => name.endsWith(".jsonl")), apps = {};
  const answers = files.flatMap(name => text(root, "answers", name).split("\n").filter(Boolean).map(line => JSON.parse(line)));
  const suites = new Set(Object.values(JSON.parse(text(root, "page-names.json")).pages).flatMap(({reads}) => reads.map(({suite}) => suite)));
  const without = [...suites].filter(name => !files.includes(`${name}.jsonl`));
  if (without.length) throw new Error(`no answers of ${without.join(", ")}: server/Dockerfile has to run each suite that page-names.json names`);
  for (const name of readdirSync(join(root, "apps"))) {
    const tell = row => console.log(JSON.stringify({app: name, ...row}));
    try { apps[name] = await look(answers, join(root, "apps", name), tell); } catch (error) { apps[name] = {error: String(error)}; }
  }
  console.log(JSON.stringify({answers: answers.length, apps}));
}
