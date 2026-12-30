/* Test-only: runs the given web tests for a check that decides, such as the last one before a release. There a skipped test counts as failed.
 * `node --test` alone passes when tests are skipped. Supports `--subset` for affected-graph routing and shares one Chromium pool (CL-1017). */
import {existsSync, readFileSync, readdirSync} from "node:fs";
import {dirname, resolve} from "node:path";
import {fileURLToPath} from "node:url";
import {run} from "node:test";
import {spec} from "node:test/reporters";
import {findBrowser} from "./browser.js";
import {startManagedPool} from "./browser-pool.js";

function parseArgs(argv) {
  let subset = false;
  const raw = [];
  for (const arg of argv) {
    if (arg === "--subset") subset = true;
    else raw.push(arg);
  }
  return {subset, raw};
}

function testFiles(argv) {
  const {subset, raw} = parseArgs(argv);
  const root = fileURLToPath(new URL("../", import.meta.url));
  const files = raw.map(name => resolve(name));
  if (subset) {
    if (!files.length) throw new Error("--subset requires at least one web test file");
    const bad = files.filter(path => !path.endsWith(".test.js") || !existsSync(path));
    if (bad.length) throw new Error(`Invalid web test subset: ${bad.join(", ")}`);
    return files;
  }
  // Standalone fixtures exercise the runner itself outside the app.
  if (files.length && files.every(path => !path.startsWith(root))) return files;
  const discovered = readdirSync(root, {recursive: true, withFileTypes: true})
    .filter(entry => entry.isFile() && entry.name.includes(".test."))
    .map(entry => resolve(entry.parentPath, entry.name)).sort();
  if (!discovered.length) throw new Error("No web tests found");
  const missing = discovered.filter(path => !path.endsWith(".test.js") || (files.length && !files.includes(path)));
  if (missing.length) throw new Error(`Unlisted web tests: ${missing.join(", ")}`);
  return files.length ? files : discovered;
}

const BROWSER_HELPER = fileURLToPath(new URL("./browser.js", import.meta.url));
const RELATIVE_IMPORT_RE = /\bfrom\s*["'](\.[^"']+)["']|\bimport\s*(?:\(\s*)?["'](\.[^"']+)["']/g;

function usesBrowser(file, memo = new Map(), visiting = new Set()) {
  if (memo.has(file)) return memo.get(file);
  if (file === BROWSER_HELPER) return true;
  if (visiting.has(file) || !existsSync(file)) return false;
  visiting.add(file);
  const dir = dirname(file);
  let found = false;
  for (const [, fromSpec, directSpec] of readFileSync(file, "utf8").matchAll(RELATIVE_IMPORT_RE)) {
    if (usesBrowser(resolve(dir, fromSpec || directSpec), memo, visiting)) {
      found = true;
      break;
    }
  }
  memo.set(file, found);
  return found;
}

const files = testFiles(process.argv.slice(2));
const browserMemo = new Map();
const browserFiles = files.filter(path => path.endsWith("-browser.test.js") || usesBrowser(path, browserMemo));
const browser = browserFiles.length ? findBrowser() : null;
const pool = browser ? await startManagedPool(browser, Math.min(4, browserFiles.length)) : null;
if (pool) {
  process.env.CHECKLIST_BROWSER_POOL_WS = pool.wsUrls.join(",");
  process.env.CHECKLIST_BROWSER_POOL_BIN = pool.browser;
}

let poolClosed = false;
async function closePool() {
  if (!pool || poolClosed) return;
  poolClosed = true;
  await pool.close();
}

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.once(signal, () => {
    void closePool().finally(() => process.exit(128 + (signal === "SIGINT" ? 2 : 15)));
  });
}

const skipped = [];
const tests = run({files, concurrency: true});
tests.on("test:fail", () => { process.exitCode = 1; });
tests.on("test:pass", ({name, skip}) => { if (skip !== undefined) skipped.push(`${name}: ${skip === true ? "no reason given" : skip}`); });

const reported = tests.compose(spec);
reported.pipe(process.stdout);
await new Promise(done => reported.once("end", done));
await closePool();

if (skipped.length) {
  process.exitCode = 1;
  console.error(`NOT TESTED, so this run does not pass:\n${skipped.map(line => `- ${line}`).join("\n")}`);
}
