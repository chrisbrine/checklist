/* The list of every request that this app can send is complete, and the web edge takes each of them (CL-992). A deploy asks the same list again and stops when it
 * is not. What to do when this fails: testing/requests/questions.js, or the rules in testing/edge.js and in Fleet. */
import assert from "node:assert/strict";
import {execFile} from "node:child_process";
import {cpSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {dirname, join} from "node:path";
import {after, describe, test} from "node:test";
import {fileURLToPath} from "node:url";
import {promisify} from "node:util";
import {passesEdge} from "./testing/edge.js";

const here = dirname(fileURLToPath(import.meta.url)), program = join(here, "testing/requests/list.js"), run = promisify(execFile);
const scripts = readdirSync(here).filter(name => name.endsWith(".js") && !name.endsWith(".test.js")), root = mkdtempSync(join(tmpdir(), "requests-"));
after(() => rmSync(root, {recursive: true, force: true}));
const source = name => readFileSync(join(here, name), "utf8");

/** Lists the requests of the app with some of its scripts changed. */
async function list(changes = {}) {
  const folder = mkdtempSync(join(root, "app-"));
  for (const name of scripts) cpSync(join(here, name), join(folder, name));
  for (const [name, text] of Object.entries(changes)) writeFileSync(join(folder, name), text);
  return JSON.parse((await run(process.execPath, [program, folder], {maxBuffer: 1 << 26})).stdout);
}

/** Whether the edge takes a request as the app sends it. The rules for files stand only in Fleet. */
function isTaken({path, method, mode, headers, body}) {
  if (path.startsWith("/v1/web/projects/")) return method === "GET" && ["cors", "no-cors", "navigate"].includes(mode);
  if (path.startsWith("/v1/commands/")) {
    return ["human_request_answer", "human_request_snooze", "human_request_cancel", "message_send"].includes(path.slice("/v1/commands/".length)) && method === "POST" && mode === "cors"
      && headers["content-type"] === "application/json" && /^[\w-]{43}$/.test(headers["x-checklist-csrf"] ?? "");
  }
  return method === "GET" && mode === "cors" && body === undefined && passesEdge(path);
}
/** The rule `@wasm` of the edge: the decoder is a file that a script may ask for, whole or only its headers. */
const isFileTaken = ({path, method, mode, dest, body}) => path === "/checklist_web_core_bg.wasm" && ["GET", "HEAD"].includes(method) && ["cors", "same-origin"].includes(mode) && dest === "empty" && body === undefined;
/** What is wrong with a list, in words. */
const faults = ({requests, problems}) => [...problems, ...requests.filter(row => !isTaken(row)).map(row => `the edge refuses ${row.method} ${row.plain} (${row.page})`)];

test("every request of this app is known, and the web edge takes it", async () => {
  const found = await list();
  assert.deepEqual(faults(found), [], "see testing/requests/questions.js for a gap in the list, and testing/edge.js for a missing rule");
  assert.ok(found.requests.length > 250, `only ${found.requests.length} requests`);
  assert.deepEqual(found.files.map(row => [row.method, row.path, isFileTaken(row)]), [["HEAD", "/checklist_web_core_bg.wasm", true]], "the page asks for its own release");
});

test("the bundled web package passes the exact same request check as deploy", async () => {
  const staging = mkdtempSync(join(root, "stage-")), packages = mkdtempSync(join(root, "pkgs-"));
  for (const file of ["checklist_web_core.js", "checklist_web_core_bg.wasm"]) writeFileSync(join(staging, file), "");
  const pkg = (await run("python3", ["-B", join(here, "asset_manifest.py"), "--package", here, staging, packages])).stdout.trim();
  const folder = mkdtempSync(join(root, "bundled-"));
  for (const name of readdirSync(pkg).filter(file => file.endsWith(".js"))) cpSync(join(pkg, name), join(folder, name));
  const found = JSON.parse((await run(process.execPath, [program, folder], {maxBuffer: 1 << 26})).stdout);
  assert.deepEqual(faults(found), [], "bundled package must pass web_app_check.py request listing");
  assert.ok(found.requests.length > 250, `only ${found.requests.length} requests`);
});

/** One script with a text replaced. The text is only an example: take another place when it is gone. */
function changed(name, old, next) {
  const text = source(name);
  assert.ok(text.includes(old), `${name} has no "${old}" any more. Choose another place for this case`);
  return {[name]: text.replace(old, () => next)};
}
const added = (name, text) => ({[name]: `${source(name)}\n${text}\n`});
const builders = 'import {paths, projectPath, projectSelector} from "./routes.js";\nimport {ticketReads} from "./ticket-routes.js";\nimport {mediaReads} from "./media-routes.js";\n';
const newPage = text => ({"handoffs-view.js": `${builders}${text}\n`});
const everywhere = (old, next) => Object.fromEntries(scripts.filter(name => source(name).includes(old)).map(name => [name, source(name).replaceAll(old, next)]));

const harmless = {
  "an inner function gets a new name": () => ({"workspace-pages.js": source("workspace-pages.js").replaceAll("overviewPath", "overviewAddress")}),
  "a helper gets a new name everywhere": () => everywhere("totalsPath", "openCountPath"),
  "a variable gets a new name in a call": () => changed("round-details.js", "cursor: before.next}, signal)", "cursor: last.next}, signal)"),
  "a script writes to the console when it loads": () => added("detail-view.js", 'console.log("ready");'),
  "a script reads localStorage when it loads": () => added("detail-view.js", 'const saved = localStorage.getItem("x");'),
  "a script draws when it loads": () => added("detail-view.js", 'document.body.append(document.createElement("i"));'),
  "a second builder for a known address": () => changed("routes.js", "  policy: project =>", '  rules: project => projectPath(project, "/policy"),\n  policy: project =>'),
  "a script that sends is split": () => ({"events.js": `${source("events.js").replace("host().fetch(", "send(")}\nimport {send} from "./send.js";\n`,
    "send.js": 'import {host} from "./host.js";\nexport const send = (...given) => host().fetch(...given);\n'}),
  "a new page that asks known addresses": () => newPage("export const load = (read, p) => read(paths.policy(p));"),
  "a remark names an address": () => added("app.js", "// /v1/workspace/handoffs comes later"),
};
describe("a harmless change of the app stops nothing", {concurrency: 4}, () => {
  for (const [name, change] of Object.entries(harmless)) test(name, async () => assert.deepEqual(faults(await list(change())), []));
});

const risky = {
  "a section after a call among the arguments": [() => newPage('export const load = (read, p, t) => read(paths.section(p, String(t), "handoffs", null));'), /calls paths\.section/],
  "a section in a constant": [() => newPage('const part = "handoffs";\nexport const load = (read, p, t) => read(paths.section(p, t, part, null));'), /calls paths\.section/],
  "a new group of Overview": [() => newPage('export const load = read => read(paths.overview({surface: "needs_handoff", limit: 5}));'), /calls paths\.overview/],
  "a group of Overview with a time": [() => newPage('export const load = (read, since) => read(paths.overview({surface: "needs_pickup", since, limit: 5}));'), /calls paths\.overview/],
  "Activity with more rows": [() => newPage("export const load = read => read(paths.activity({limit: 100}));"), /calls paths\.activity/],
  "a state of rounds in a constant": [() => newPage('const state = "closed";\nexport const load = (read, p) => read(mediaReads.rounds(p, {state}, null));'), /calls mediaReads\.rounds/],
  "a query behind an address with +": [() => newPage('export const load = (read, p) => read(paths.project(p) + "?view=board");'), /adds something to an address/],
  "a part behind an address with +": [() => newPage('export const load = (read, p, t) => read(paths.ticket(p, t) + "/handoffs");'), /adds something to an address/],
  "a part of an address in a variable": [() => newPage("export const load = (read, p, part) => read(`/v1/projects/${projectSelector(p)}/${part}`);"), /can be anything/],
  "the start of an address in a constant": [() => newPage('const api = "/v1";\nexport const load = read => read(api + "/workspace/handoffs");'), /does not know: const api/],
  "an address behind a remark": [() => newPage('export const load = read => read(\n/** @type {string} */ ("/v1/workspace/handoffs"));'), /handoffs-view\.js:5 has an address that the list does not know/],
  "a new builder": [() => changed("routes.js", "  policy: project =>", '  handoffs: project => projectPath(project, "/handoffs"),\n  policy: project =>'), /refuses GET \/v1\/projects\/PROJECT\/handoffs/],
  "a new builder that takes a word": [() => changed("routes.js", "  policy: project =>", "  board: (project, kind) => projectPath(project, `/board/${kind}`),\n  policy: project =>"), /refuses GET \/v1\/projects\/PROJECT\/board/],
  "a new query name": [() => changed("routes.js", "machine_id: machine, limit", 'machine_id: machine, provider: "codex", limit'), /refuses GET \/v1\/agents\?.*provider=codex/],
  "a new part of the project information": [() => changed("workspace-info.js", 'policy: "decodePolicy",', 'policy: "decodePolicy", board: "decodeBoard",'), /the part "board" asks for nothing/],
  "a new part of the project information without a rule": [() => ({...changed("workspace-info.js", 'policy: "decodePolicy",', 'policy: "decodePolicy", board: "decodeBoard",'),
    ...changed("routes.js", "  policy: project =>", "  board: (project, kind = \"all\") => projectPath(project, `/board/${kind}`),\n  policy: project =>")}), /refuses GET \/v1\/projects\/PROJECT\/board\/all \(Info\)/],
  "a builder by a name from elsewhere": [() => newPage("export const load = (read, name, p) => read(paths[name](p));"), /calls paths\[ with the name of a builder of its own/],
  "a new owner write": [() => changed("host.js", '"message_send"]', '"message_send", "task_edit"]'), /refuses POST \/v1\/commands\/task_edit/],
  "a write with PUT": [() => changed("host.js", 'method: "POST"', 'method: "PUT"'), /refuses PUT/],
  "a write with another Content-Type": [() => changed("host.js", '"application/json"', '"application/json; charset=utf-8"'), /refuses POST/],
  "a new name for the CSRF header": [() => changed("host.js", '"X-Checklist-CSRF": csrf', '"X-Checklist-Token": csrf'), /refuses POST/],
  "reads with another mode": [() => changed("host.js", 'mode: "cors"', 'mode: "same-origin"'), /refuses GET \/v1\/projects/],
  "a page that sends by itself": [() => newPage('export const send = (p, body) => fetch(paths.policy(p), {method: "DELETE", body});'), /sends with options of its own/],
  "a script that cannot be loaded": [() => changed("routes.js", "export const paths = {", "export const paths = {{"), /routes\.js cannot be loaded, or a script that it needs: SyntaxError/],
};
/* Two new builders give one address. The plain one takes only a project, so what the edge says about its address is certain. The one with options is asked with
 * made-up values, so that is a guess, and a deploy can accept it by name. */
const plainOne = '  board: project => projectPath(project, "/board"),\n';
const withOptions = (name, address) => `  ${name}: (project, {archived} = {}) => projectPath(project, archived ? "${address}?archived=1" : "${address}"),\n`;
test("a guess never takes the place of what is certain, in any order", async () => {
  for (const [builders, address, page] of [
    [plainOne + withOptions("boardOf", "/board"), "/board", "paths.board"],
    [withOptions("boardOf", "/board") + plainOne, "/board", "paths.board"],
    [withOptions("rules", "/policy"), "/policy", "Info"], // A question asks for this one.
  ]) {
    const {requests} = await list(changed("routes.js", "  policy: project =>", `${builders}  policy: project =>`));
    const rows = requests.filter(({plain}) => plain.endsWith(`/PROJECT${address}`));
    assert.deepEqual(rows.map(row => [row.page, Boolean(row.isGuess)]), [[page, false]], builders);
  }
});

describe("a request that nobody looked at is noticed", {concurrency: 4}, () => {
  for (const [name, [change, words]] of Object.entries(risky)) {
    test(name, async () => {
      const said = faults(await list(change()));
      assert.ok(said.some(line => words.test(line)), `expected ${words}, got ${JSON.stringify(said.slice(0, 5), null, 1)}`);
    });
  }
});
