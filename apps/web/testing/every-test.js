/* Test-only: runs the given web tests for a check that decides, such as the last one before a release. There a skipped test counts as failed.
 * `node --test` alone passes when tests are skipped. */
import {readdirSync} from "node:fs";
import {resolve} from "node:path";
import {fileURLToPath} from "node:url";
import {run} from "node:test";
import {spec} from "node:test/reporters";

function testFiles(args) {
  const root = fileURLToPath(new URL("../", import.meta.url));
  const files = args.map(name => resolve(name));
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

const skipped = [], tests = run({files: testFiles(process.argv.slice(2)), concurrency: true});
tests.on("test:fail", () => { process.exitCode = 1; });
tests.on("test:pass", ({name, skip}) => { if (skip !== undefined) skipped.push(`${name}: ${skip === true ? "no reason given" : skip}`); });
tests.compose(spec).on("end", () => {
  if (!skipped.length) return;
  process.exitCode = 1;
  console.error(`NOT TESTED, so this run does not pass:\n${skipped.map(line => `- ${line}`).join("\n")}`);
}).pipe(process.stdout);
