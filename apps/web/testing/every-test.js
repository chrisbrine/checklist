/* Test-only: runs the given web tests for a check that decides, such as the last one before a release. There a skipped test counts as failed.
 * `node --test` alone passes when tests are skipped. */
import {resolve} from "node:path";
import {run} from "node:test";
import {spec} from "node:test/reporters";

const skipped = [], tests = run({files: process.argv.slice(2).map(name => resolve(name)), concurrency: true});
tests.on("test:fail", () => { process.exitCode = 1; });
tests.on("test:pass", ({name, skip}) => { if (skip !== undefined) skipped.push(`${name}: ${skip === true ? "no reason given" : skip}`); });
tests.compose(spec).on("end", () => {
  if (!skipped.length) return;
  process.exitCode = 1;
  console.error(`NOT TESTED, so this run does not pass:\n${skipped.map(line => `- ${line}`).join("\n")}`);
}).pipe(process.stdout);
